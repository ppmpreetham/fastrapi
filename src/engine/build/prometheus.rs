//! The Prometheus metrics of the server: the global recorder and the layer that records
//! each request.

use axum::extract::Request;
use axum::http::Method;
use axum::middleware::Next;
use axum::response::Response;
use fastrapi_core::router::RoutePattern;
use metrics::SharedString;
use metrics_exporter_prometheus::{PrometheusBuilder, PrometheusHandle};
use parking_lot::Mutex;
use pyo3::exceptions::PyRuntimeError;
use pyo3::prelude::*;
use std::sync::Arc;
use std::time::Instant;

static PROMETHEUS_HANDLE: Mutex<Option<Arc<PrometheusHandle>>> = Mutex::new(None);

/// Returns the handle of the global Prometheus recorder, installing it on the
/// first call. It is called once per app at startup, never per request.
pub(super) fn prometheus_handle() -> PyResult<Arc<PrometheusHandle>> {
    let mut handle = PROMETHEUS_HANDLE.lock();
    if let Some(handle) = handle.as_ref() {
        return Ok(Arc::clone(handle));
    }
    let installed = Arc::new(PrometheusBuilder::new().install_recorder().map_err(|err| {
        PyRuntimeError::new_err(format!("failed to install the Prometheus recorder: {err}"))
    })?);
    *handle = Some(Arc::clone(&installed));
    drop(handle);
    Ok(installed)
}

pub(super) async fn record_prometheus_metrics(req: Request, next: Next) -> Response {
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
    let status: SharedString = match response.status().as_u16() {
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
