//! The construction of the middleware stack of the server.
//! It adds the built-in middleware layers, such as CORS, GZip, session, trusted host and HTTPS redirect.
//! It also adds the Python, ASGI and decorator middleware.

use fastrapi_runtime::server_state::EventLoop;
use std::sync::Arc;

use axum::Router;
use axum::extract::Request;
use axum::http::uri::{Authority, PathAndQuery, Scheme, Uri};
use axum::http::{HeaderName, HeaderValue, Method, StatusCode, header};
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

use crate::engine::config::FastrAPI;
use crate::engine::server::websocket::{WebSocketOutcome, with_outcome};
use fastrapi_core::router::RoutePattern;
use fastrapi_http::middleware::PyMiddlewareKind;
use fastrapi_http::middleware::{
    CorsPolicy, DeclaredLayer, GZipMiddleware, MiddlewareContainer, PreparedMiddlewares,
    PyMiddleware, SessionMiddleware, SessionPolicy, TrustedHostMiddleware, asgi, compress, cors,
    execute_py_middlewares, session,
};
use metrics::SharedString;
use std::time;
use std::time::Instant;
use tower_http::catch_panic::CatchPanicLayer;

pub(crate) fn build_stack(
    app: Router,
    app_config: &FastrAPI,
    container: &MiddlewareContainer,
    event_loop: EventLoop,
) -> PyResult<Router> {
    let max_body_size = app_config.max_body_size.unwrap_or(usize::MAX);
    let threadpool = app_config.sync_to_threadpool;
    let app = apply_declared(app, container, event_loop, max_body_size, threadpool)?;

    Ok(apply_config_layers(app, app_config))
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

fn apply_config_layers(mut app: Router, app_config: &FastrAPI) -> Router {
    if app_config.prometheus_config.is_some() {
        app = app.layer(axum_middleware::from_fn(record_prometheus_metrics));
    }

    if app_config.trace_requests {
        app = app.layer(TraceLayer::new_for_http());
    }

    if let Some(header_name) = app_config
        .request_id_header
        .as_deref()
        .and_then(parse_header_name)
    {
        app = app
            .layer(SetRequestIdLayer::new(header_name.clone(), MakeRequestUuid))
            .layer(PropagateRequestIdLayer::new(header_name));
    }

    if let Some(value) = app_config
        .powered_by_header
        .as_deref()
        .and_then(parse_header_value)
    {
        app = app.layer(SetResponseHeaderLayer::if_not_present(
            HeaderName::from_static("x-powered-by"),
            value,
        ));
    }

    if let Some(seconds) = app_config.request_timeout {
        app = app.layer(TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            time::Duration::from_secs(seconds),
        ));
    }

    if app_config.catch_panics {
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

fn redirect_to(req: &Request, scheme: Scheme, netloc: &str) -> Response {
    let uri = req.uri();
    let target = Uri::builder()
        .scheme(scheme)
        .authority(netloc)
        .path_and_query(uri.path_and_query().map_or("/", PathAndQuery::as_str))
        .build();

    match target {
        Ok(target) => (
            StatusCode::TEMPORARY_REDIRECT,
            [(header::LOCATION, target.to_string())],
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
            let host = fastrapi_core::path::host_without_port(authority);

            // Starlette rejects a host with a colon but no port.
            let well_formed = !authority.ends_with(':');
            if well_formed && host_matches(&allowed, host) {
                return next.run(req).await;
            }

            if well_formed
                && redirect
                && allowed
                    .iter()
                    .any(|pattern| pattern.strip_prefix("www.") == Some(host))
            {
                let scheme = req.uri().scheme().cloned().unwrap_or(Scheme::HTTP);
                return redirect_to(&req, scheme, &format!("www.{authority}"));
            }

            // A WebSocket handshake is denied with the same 400 response, as Starlette does.
            with_outcome(invalid_host_header(), WebSocketOutcome::Denied)
        }
    }))
}

fn invalid_host_header() -> Response {
    (StatusCode::BAD_REQUEST, "Invalid host header").into_response()
}

fn drop_default_port(authority: &Authority) -> String {
    match authority.port_u16() {
        Some(80 | 443) => authority.host().to_owned(),
        _ => authority.to_string(),
    }
}

fn https_redirect_layer(app: Router) -> Router {
    app.layer(axum_middleware::from_fn(
        move |req: Request, next: Next| async move {
            if req.uri().scheme() == Some(&Scheme::HTTPS) {
                return next.run(req).await;
            }

            let Some(authority) = req
                .headers()
                .get(header::HOST)
                .and_then(|host| host.to_str().ok())
                .and_then(|host| host.parse::<Authority>().ok())
            else {
                return invalid_host_header();
            };

            redirect_to(&req, Scheme::HTTPS, &drop_default_port(&authority))
        },
    ))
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

pub(crate) fn parse_header_name(value: &str) -> Option<HeaderName> {
    HeaderName::from_bytes(value.as_bytes()).ok()
}

pub(crate) fn parse_header_value(value: &str) -> Option<HeaderValue> {
    HeaderValue::from_str(value).ok()
}

pub(crate) async fn record_prometheus_metrics(req: Request, next: Next) -> Response {
    let method = match *req.method() {
        Method::GET => "GET",
        Method::POST => "POST",
        Method::PUT => "PUT",
        Method::DELETE => "DELETE",
        Method::PATCH => "PATCH",
        Method::OPTIONS => "OPTIONS",
        Method::HEAD => "HEAD",
        _ => "OTHER",
    };
    let start = Instant::now();
    let response = next.run(req).await;
    let status: metrics::SharedString = match response.status().as_u16() {
        200 => "200".into(),
        201 => "201".into(),
        204 => "204".into(),
        301 => "301".into(),
        302 => "302".into(),
        304 => "304".into(),
        307 => "307".into(),
        308 => "308".into(),
        400 => "400".into(),
        401 => "401".into(),
        403 => "403".into(),
        404 => "404".into(),
        405 => "405".into(),
        409 => "409".into(),
        413 => "413".into(),
        422 => "422".into(),
        429 => "429".into(),
        500 => "500".into(),
        502 => "502".into(),
        503 => "503".into(),
        504 => "504".into(),
        other => SharedString::from(other.to_string()),
    };

    let path = SharedString::from(
        response
            .extensions()
            .get::<RoutePattern>()
            .map_or("unmatched", |pattern| pattern.0),
    );

    let elapsed = start.elapsed().as_secs_f64();

    metrics::counter!(
        "fastrapi_requests_total",
        "method" => method,
        "path" => path.clone(),
        "status" => status.clone(),
    )
    .increment(1);
    metrics::histogram!(
        "fastrapi_request_duration_seconds",
        "method" => method,
        "path" => path,
        "status" => status,
    )
    .record(elapsed);

    response
}
