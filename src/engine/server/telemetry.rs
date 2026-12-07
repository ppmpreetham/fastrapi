//! FastAPI's OpenTelemetry instrumentation, built on the Python OpenTelemetry API so that
//! spans join the providers, exporters and traces the application already uses.
//! The layer is only added when telemetry is enabled and a provider is configured,
//! so other apps pay nothing per request.

use super::dispatch::{dispatch_path, request_host, slash_toggled};
use super::state::AppState;
use axum::Router;
use axum::extract::{Request, State};
use axum::http::header::UPGRADE;
use axum::middleware::{Next, from_fn_with_state};
use axum::response::Response;
use fastrapi_core::method::{HttpMethod, methods_in};
use fastrapi_core::path::strip_path_convertors;
use fastrapi_core::router::{FrozenRouter, RouteMatch, RouteTarget};
use fastrapi_http::background::{AfterResponse, run_after_body};
use fastrapi_http::exceptions::UnhandledError;
use fastrapi_http::request::input::RequestInput;
use fastrapi_http::request::scope::asgi_scope;
use fastrapi_routing::route::RouteHandler;
use fastrapi_runtime::py_bridge::RequestContext;
use pyo3::intern;
use pyo3::prelude::*;
use std::sync::Arc;

/// FastAPI's `NativeTelemetry` for the telemetry `config` of an app.
pub(crate) fn native_telemetry<'py>(config: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let py = config.py();
    py.import(intern!(py, "fastrapi.telemetry._asgi"))?
        .getattr(intern!(py, "NativeTelemetry"))?
        .call1((config,))
}

/// FastAPI's `NativeTelemetry` for one app, created at startup when OpenTelemetry is installed.
pub(crate) struct Telemetry {
    native: Py<PyAny>,
    state: &'static AppState,
}

impl Telemetry {
    /// The telemetry of `app`, which shares its `_native_telemetry`. Returns `None` when
    /// telemetry is switched off or OpenTelemetry is not installed.
    pub(crate) fn new(
        py: Python<'_>,
        app: &Bound<'_, PyAny>,
        config: &Bound<'_, PyAny>,
        state: &'static AppState,
    ) -> Option<&'static Self> {
        let wanted = ["tracing", "metrics", "logs"].into_iter().any(|signal| {
            config
                .get_item(signal)
                .and_then(|value| value.is_truthy())
                .unwrap_or(false)
        });
        if !wanted {
            return None;
        }
        // without OpenTelemetry there is nothing to report to. the constructor warns about it.
        py.import(intern!(py, "opentelemetry")).ok()?;
        let native = app
            .getattr(intern!(py, "_native_telemetry"))
            .inspect_err(|err| err.print(py))
            .ok()?;
        Some(Box::leak(Box::new(Self {
            native: native.unbind(),
            state,
        })))
    }

    /// Adds OTLP exporters from the environment when `auto_configure` is set, before the lifespan starts.
    pub(crate) fn configure(&self, py: Python<'_>) {
        if let Err(err) = self.native.call_method0(py, intern!(py, "configure")) {
            err.print(py);
        }
    }

    /// Whether routes record operation spans, decided once from the providers configured at startup.
    pub(crate) fn operation_spans(&self, py: Python<'_>) -> bool {
        let enabled = |name: &Bound<'_, pyo3::types::PyString>| {
            self.native
                .call_method0(py, name)
                .and_then(|value| value.is_truthy(py))
                .unwrap_or(false)
        };
        let config = self.native.getattr(py, intern!(py, "config")).ok();
        let wanted = config
            .and_then(|config| {
                config
                    .bind(py)
                    .get_item(intern!(py, "operation_spans"))
                    .ok()
            })
            .and_then(|value| value.is_truthy().ok())
            .unwrap_or(false);
        wanted && enabled(intern!(py, "enabled"))
    }

    /// Wraps the router when a provider is configured, after the lifespan has started.
    pub(crate) fn instrument(&'static self, py: Python<'_>, router: Router) -> Router {
        let enabled = self
            .native
            .call_method0(py, intern!(py, "enabled"))
            .and_then(|enabled| enabled.is_truthy(py))
            .unwrap_or(false);
        if enabled {
            router.layer(from_fn_with_state(self, observe))
        } else {
            router
        }
    }

    /// Flushes the exporters `auto_configure` added, after the lifespan shuts down.
    pub(crate) fn flush(py: Python<'_>) {
        if let Err(err) = py
            .import(intern!(py, "fastrapi.telemetry._runtime"))
            .and_then(|module| module.call_method0(intern!(py, "_flush")))
        {
            err.print(py);
        }
    }

    fn start(
        &self,
        py: Python<'_>,
        request: &Request,
        route: Option<String>,
    ) -> PyResult<Option<Exchange>> {
        let input = RequestInput::new(
            request.method(),
            request.uri(),
            request.headers(),
            request.extensions(),
            Some(self.state.event_loop),
        );
        let scope = asgi_scope(py, &input)?;
        if request.headers().contains_key(UPGRADE) {
            scope.set_item(intern!(py, "type"), intern!(py, "websocket"))?;
            scope.set_item(intern!(py, "scheme"), intern!(py, "ws"))?;
        }
        let exchange = self
            .native
            .call_method1(py, intern!(py, "start"), (scope, route))?;
        if exchange.is_none(py) {
            return Ok(None);
        }
        let context = exchange.getattr(py, intern!(py, "context"))?;
        Ok(Some(Exchange {
            exchange,
            context: RequestContext::from_context(context),
        }))
    }

    fn route(&self, request: &Request) -> Option<String> {
        let router = self.state.router.get()?;
        let host = request_host(router, request);
        let path = dispatch_path(self.state, request.uri().path());
        let target = HttpMethod::try_from(request.method())
            .ok()
            .and_then(|method| route_target(router, method, path, host))
            .or_else(|| self.unmatched_route(router, request, path, host))?;
        Some(strip_path_convertors(&target.pattern))
    }

    /// Like FastAPI, a request that no route fully matches takes the route that matches its
    /// path with another method (a 405), else the route that `redirect_slashes` sends it to.
    fn unmatched_route<'r>(
        &self,
        router: &'r FrozenRouter<RouteHandler>,
        request: &Request,
        path: &str,
        host: Option<&str>,
    ) -> Option<&'r RouteTarget<RouteHandler>> {
        if request.headers().contains_key(UPGRADE) {
            return None;
        }
        partial_match(router, path, host).or_else(|| {
            let toggled = slash_toggled(self.state, request.uri().path())?;
            partial_match(router, dispatch_path(self.state, &toggled), host)
        })
    }
}

/// The first registered route that matches `path` with any method, like Starlette's partial
/// match: the route whose methods make the `Allow` header of a 405.
fn partial_match<'r>(
    router: &'r FrozenRouter<RouteHandler>,
    path: &str,
    host: Option<&str>,
) -> Option<&'r RouteTarget<RouteHandler>> {
    let method = methods_in(router.allowed_methods(path, host)).next()?;
    route_target(router, method, path, host)
}

/// The route that answers `method` at `path`.
fn route_target<'r>(
    router: &'r FrozenRouter<RouteHandler>,
    method: HttpMethod,
    path: &str,
    host: Option<&str>,
) -> Option<&'r RouteTarget<RouteHandler>> {
    match router.resolve(method, path, host)? {
        RouteMatch::Static(target) | RouteMatch::Params(target, _) => Some(target),
    }
}

struct Exchange {
    exchange: Py<PyAny>,
    context: RequestContext,
}

struct Finished {
    exchange: Py<PyAny>,
    status: u16,
    error: Option<Arc<PyErr>>,
}

impl Finished {
    /// Ends the server span and records the request metrics.
    fn report(self, py: Python<'_>) -> PyResult<()> {
        let error = self.error.as_deref().map(|err| err.value(py).clone());
        self.exchange
            .call_method1(py, intern!(py, "finish"), (self.status, error))
            .map(drop)
    }
}

impl AfterResponse for Finished {
    fn run(self) -> impl Future<Output = PyResult<()>> + Send {
        std::future::ready(Python::attach(|py| self.report(py)))
    }

    /// Like FastAPI, which finishes in its `send` of the last body message, the span and the
    /// metrics are recorded as the body ends, not later on another task.
    fn start(self) {
        // after the interpreter has stopped there is nothing to report to.
        _ = Python::try_attach(|py| {
            if let Err(err) = self.report(py) {
                err.print(py);
            }
        });
    }
}

async fn observe(
    State(telemetry): State<&'static Telemetry>,
    mut request: Request,
    next: Next,
) -> Response {
    let route = telemetry.route(&request);
    let started = Python::attach(|py| {
        telemetry.start(py, &request, route).unwrap_or_else(|err| {
            err.print(py);
            None
        })
    });
    let Some(Exchange { exchange, context }) = started else {
        return next.run(request).await;
    };
    request.extensions_mut().insert(context);
    let response = next.run(request).await;
    let finished = Finished {
        exchange,
        status: response.status().as_u16(),
        error: response
            .extensions()
            .get::<UnhandledError>()
            .map(|UnhandledError(err)| Arc::clone(err)),
    };
    run_after_body(response, finished)
}
