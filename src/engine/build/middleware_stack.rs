//! The construction of the middleware stack of the server.
//! It adds the built-in middleware layers, such as CORS, GZip, session, trusted host and HTTPS redirect.
//! It also adds the Python, ASGI and decorator middleware.

use fastrapi_runtime::server_state::EventLoop;
use std::sync::Arc;

use axum::Router;
use axum::extract::Request;
use axum::http::uri::PathAndQuery;
use axum::http::{HeaderName, HeaderValue, StatusCode, header};
use axum::middleware::{self as axum_middleware, Next};
use axum::response::{IntoResponse, Response};
use pyo3::prelude::PyResult;
use pyo3::types::{PyAnyMethods as _, PyTuple, PyTupleMethods as _};
use pyo3::{Bound, Py, PyAny, Python};
use tower_http::request_id::{MakeRequestUuid, PropagateRequestIdLayer, SetRequestIdLayer};
use tower_http::set_header::SetResponseHeaderLayer;
use tower_http::timeout::TimeoutLayer;
use tower_http::trace::TraceLayer;
use tracing::info;

use super::blueprint::AppBlueprint;
use super::prometheus::record_prometheus_metrics;
use crate::engine::exception_dispatch::{handle_server_error, has_server_error_handler};
use crate::engine::server::websocket::{WebSocketOutcome, is_websocket_request, with_outcome};
use fastrapi_core::path::{is_url_host, parse_host_header};
use fastrapi_http::middleware::PyMiddlewareKind;
use fastrapi_http::middleware::debug::debug_page;
use fastrapi_http::middleware::{
    CorsPolicy, DeclaredLayer, GZipMiddleware, MiddlewareContainer, PreparedMiddlewares,
    PyMiddleware, SessionMiddleware, SessionPolicy, TrustedHostMiddleware, asgi, compress, cors,
    execute_py_middlewares, session,
};
use fastrapi_http::request::input::{AsgiCaller, CallerScheme};
use std::borrow::Cow;
use std::time;
use tower_http::catch_panic::CatchPanicLayer;

pub(super) fn build_stack(
    app: Router,
    blueprint: &AppBlueprint,
    container: &MiddlewareContainer,
    event_loop: EventLoop,
) -> PyResult<Router> {
    let settings = &blueprint.settings;
    let max_body_size = settings.max_body_size.unwrap_or(usize::MAX);
    let threadpool = settings.sync_to_threadpool;
    let mut app = apply_declared(app, container, event_loop, max_body_size, threadpool)?;
    if blueprint.debug {
        app = app.layer(axum_middleware::from_fn(debug_page));
    } else if has_python_middleware(container)
        && Python::attach(|py| has_server_error_handler(py, event_loop))
    {
        app = app.layer(axum_middleware::from_fn_with_state(
            event_loop,
            handle_server_error,
        ));
    }
    Ok(apply_config_layers(app, blueprint))
}

/// Whether a declared middleware runs Python code, which can raise an error.
fn has_python_middleware(container: &MiddlewareContainer) -> bool {
    container.order.iter().any(|layer| {
        matches!(
            layer,
            DeclaredLayer::Custom(_) | DeclaredLayer::Decorator(_)
        )
    })
}

fn apply_declared(
    mut app: Router,
    container: &MiddlewareContainer,
    event_loop: EventLoop,
    max_body_size: usize,
    threadpool: bool,
) -> PyResult<Router> {
    for layer in &container.order {
        app = match layer {
            DeclaredLayer::Session(config) => session_layer(app, config),
            DeclaredLayer::GZip(config) => gzip_layer(app, config),
            DeclaredLayer::Cors(policy) => cors_layer(app, policy),
            DeclaredLayer::TrustedHost(config) => trusted_host_layer(app, config),
            DeclaredLayer::HttpsRedirect => https_redirect_layer(app),
            DeclaredLayer::Custom(mw) => {
                if mw.kind == PyMiddlewareKind::Asgi {
                    asgi_layer(app, mw, event_loop, max_body_size)?
                } else {
                    custom_layer(app, mw.clone(), event_loop, threadpool)
                }
            }
            DeclaredLayer::Decorator(mw) => decorator_layer(app, mw, event_loop, threadpool),
        };
    }
    Ok(app)
}

fn apply_config_layers(mut app: Router, blueprint: &AppBlueprint) -> Router {
    let layers = &blueprint.middleware;
    if blueprint.metrics_path.is_some() {
        app = app.layer(axum_middleware::from_fn(record_prometheus_metrics));
    }

    if layers.trace_requests {
        app = app.layer(TraceLayer::new_for_http());
    }

    if let Some(header_name) = layers
        .request_id_header
        .as_deref()
        .and_then(parse_header_name)
    {
        app = app
            .layer(SetRequestIdLayer::new(header_name.clone(), MakeRequestUuid))
            .layer(PropagateRequestIdLayer::new(header_name));
    }

    if let Some(value) = layers
        .powered_by_header
        .as_deref()
        .and_then(parse_header_value)
    {
        app = app.layer(SetResponseHeaderLayer::if_not_present(
            HeaderName::from_static("x-powered-by"),
            value,
        ));
    }

    if let Some(seconds) = layers.request_timeout {
        app = app.layer(TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            time::Duration::from_secs(seconds),
        ));
    }

    if layers.catch_panics {
        app = app.layer(CatchPanicLayer::new());
    }

    app
}

fn session_layer(app: Router, config: &SessionMiddleware) -> Router {
    app.layer(axum_middleware::from_fn_with_state(
        Arc::new(SessionPolicy::new(config)),
        session,
    ))
}

fn gzip_layer(app: Router, config: &GZipMiddleware) -> Router {
    app.layer(axum_middleware::from_fn_with_state(
        Arc::new(config.clone()),
        compress,
    ))
}

fn cors_layer(app: Router, policy: &Arc<CorsPolicy>) -> Router {
    Router::new()
        .fallback_service(app)
        .layer(axum_middleware::from_fn_with_state(
            Arc::clone(policy),
            cors,
        ))
}

fn host_matches(allowed: &[String], host: &str) -> bool {
    allowed
        .iter()
        .any(|pattern| match pattern.strip_prefix('*') {
            Some(suffix) => host.ends_with(suffix),
            None => pattern == host,
        })
}

fn redirect_to(req: &Request, scheme: &str, netloc: &str) -> Response {
    let path = req.uri().path_and_query().map_or("/", PathAndQuery::as_str);
    match HeaderValue::try_from(format!("{scheme}://{netloc}{path}")) {
        Ok(location) => (
            StatusCode::TEMPORARY_REDIRECT,
            [(header::LOCATION, location)],
        )
            .into_response(),
        Err(_) => StatusCode::BAD_REQUEST.into_response(),
    }
}

fn trusted_host_layer(app: Router, config: &TrustedHostMiddleware) -> Router {
    if config.allowed_hosts.iter().any(|host| host == "*") {
        return app;
    }

    let allowed: Arc<[String]> = Arc::from(config.allowed_hosts.as_slice());
    let redirect = config.www_redirect;

    app.layer(axum_middleware::from_fn(move |req: Request, next: Next| {
        let allowed = allowed.clone();
        async move {
            let authority = req
                .headers()
                .get(header::HOST)
                .and_then(|host| host.to_str().ok())
                .unwrap_or_default();
            // a WebSocket handshake is denied with the same 400 response, as Starlette does.
            let Some((host, _)) = parse_host_header(authority) else {
                return with_outcome(invalid_host_header(), WebSocketOutcome::Denied);
            };
            if host_matches(&allowed, host) {
                return next.run(req).await;
            }

            if redirect
                && allowed
                    .iter()
                    .any(|pattern| pattern.strip_prefix("www.") == Some(host))
            {
                let scheme = req.uri().scheme_str().unwrap_or("http");
                return redirect_to(&req, scheme, &format!("www.{authority}"));
            }
            with_outcome(invalid_host_header(), WebSocketOutcome::Denied)
        }
    }))
}

fn invalid_host_header() -> Response {
    (StatusCode::BAD_REQUEST, "Invalid host header").into_response()
}

fn https_redirect_layer(app: Router) -> Router {
    app.layer(axum_middleware::from_fn(
        move |req: Request, next: Next| async move {
            let caller = req.extensions().get::<AsgiCaller>();
            // like Starlette, only an `http` or `ws` scope is redirected.
            let plain = req.uri().scheme_str().map_or_else(
                || {
                    caller
                        .and_then(|caller| caller.scheme.as_ref())
                        .is_none_or(CallerScheme::is_plain)
                },
                |scheme| matches!(scheme, "http" | "ws"),
            );
            if !plain {
                return next.run(req).await;
            }
            secure_redirect(&req, caller)
        },
    ))
}

/// Starlette's `HTTPSRedirectMiddleware` answer: a 307 to the `https` url, or the `wss` url of
/// a WebSocket, which denies the handshake. Without a valid `Host` header the url has the ASGI
/// caller's `server`.
#[cold]
fn secure_redirect(req: &Request, caller: Option<&AsgiCaller>) -> Response {
    let netloc = req
        .headers()
        .get(header::HOST)
        .and_then(|host| host.to_str().ok())
        .filter(|host| is_url_host(host))
        .map(Cow::Borrowed)
        .or_else(|| {
            caller
                .and_then(|caller| caller.server.as_ref())
                .map(|(host, port)| Cow::Owned(server_netloc(host, *port)))
        });
    let Some(netloc) = netloc else {
        return invalid_host_header();
    };
    let scheme = if is_websocket_request(req) {
        "wss"
    } else {
        "https"
    };
    with_outcome(
        redirect_to(req, scheme, &secure_netloc(&netloc)),
        WebSocketOutcome::Denied,
    )
}

/// The netloc of Starlette's url for the ASGI `server` of a plain `http` or `ws` scope.
fn server_netloc(host: &str, port: u16) -> String {
    let host = if host.contains(':') && !host.starts_with('[') {
        Cow::Owned(format!("[{host}]"))
    } else {
        Cow::Borrowed(host)
    };
    if port == 80 {
        host.into_owned()
    } else {
        format!("{host}:{port}")
    }
}

/// Starlette drops a port of 80 or 443 from the redirect and then uses the url's `hostname`,
/// which is lowercase and has no ip literal brackets.
fn secure_netloc(netloc: &str) -> Cow<'_, str> {
    match parse_host_header(netloc) {
        Some((host, Some(digits))) if matches!(digits.trim_start_matches('0'), "80" | "443") => {
            Cow::Owned(host.trim_matches(['[', ']']).to_ascii_lowercase())
        }
        _ => Cow::Borrowed(netloc),
    }
}

fn decorator_layer(
    app: Router,
    middleware: &Arc<PyMiddleware>,
    event_loop: EventLoop,
    sync_to_threadpool: bool,
) -> Router {
    let prepared = Arc::new(PreparedMiddlewares::new(
        std::slice::from_ref(middleware),
        sync_to_threadpool,
    ));
    app.layer(axum_middleware::from_fn(move |req, next| {
        let prepared = prepared.clone();
        async move { execute_py_middlewares(prepared, req, next, event_loop).await }
    }))
}

fn asgi_layer(
    app: Router,
    mw: &PyMiddleware,
    event_loop: EventLoop,
    max_body_size: usize,
) -> PyResult<Router> {
    let instance = Python::attach(|py| -> PyResult<Py<PyAny>> {
        let downstream = Py::new(py, asgi::PyScopeDownstream)?.into_any();
        let cls = mw.func.bind(py);
        let mut args = vec![downstream.bind(py).clone()];
        args.extend(mw.init_args.bind(py).iter());
        let args = PyTuple::new(py, args)?;
        cls.call(args, mw.init_kwargs.as_ref().map(|kwargs| kwargs.bind(py)))
            .map(Bound::unbind)
    })?;

    info!("Applying raw ASGI middleware");
    let instance = Arc::new(instance);
    Ok(app.layer(axum_middleware::from_fn(move |req, next| {
        let instance = instance.clone();
        async move { asgi::run_asgi_request(instance, req, next, event_loop, max_body_size).await }
    })))
}

fn custom_layer(
    app: Router,
    mw: Arc<PyMiddleware>,
    event_loop: EventLoop,
    sync_to_threadpool: bool,
) -> Router {
    let prepared = Arc::new(PreparedMiddlewares::new(&[mw], sync_to_threadpool));
    app.layer(axum_middleware::from_fn(move |req, next| {
        let prepared = prepared.clone();
        let loop_ = event_loop;
        async move { execute_py_middlewares(prepared, req, next, loop_).await }
    }))
}

fn parse_header_name(value: &str) -> Option<HeaderName> {
    HeaderName::from_bytes(value.as_bytes()).ok()
}

fn parse_header_value(value: &str) -> Option<HeaderValue> {
    HeaderValue::from_str(value).ok()
}
