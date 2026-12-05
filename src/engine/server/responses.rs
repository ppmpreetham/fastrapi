//! The plain responses of the server: the JSON bodies of the 404 and 405 responses, and the
//! scheme of a request.

use super::state::AppState;
use crate::engine::exception_dispatch::{dispatch_status_handler, resolve_pending_handler};
use axum::extract::{ConnectInfo, Request};
use axum::http::header::{ALLOW, CONTENT_TYPE};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use fastrapi_core::connection::PeerAddrs;
use fastrapi_core::method::allow_header;
use fastrapi_http::request::input::RequestInput;

pub(crate) fn request_scheme(request: &Request) -> &str {
    if let Some(scheme) = request.uri().scheme_str() {
        return scheme;
    }
    let trusted_proxy = request
        .extensions()
        .get::<ConnectInfo<PeerAddrs>>()
        .is_some_and(|ConnectInfo(peer)| peer.remote.ip().is_loopback());
    request
        .headers()
        .get("x-forwarded-proto")
        .and_then(|value| value.to_str().ok())
        .filter(|scheme| trusted_proxy && matches!(*scheme, "http" | "https"))
        .unwrap_or("http")
}

/// Returns the 404 Not Found response.
pub(crate) fn json_body(status: StatusCode, body: Bytes) -> Response {
    (
        status,
        [(CONTENT_TYPE, HeaderValue::from_static("application/json"))],
        body,
    )
        .into_response()
}

pub(crate) fn not_found_response() -> Response {
    json_body(
        StatusCode::NOT_FOUND,
        Bytes::from_static(br#"{"detail":"Not Found"}"#),
    )
}

/// The 404 of the app: the answer of its handler for 404 if it has one, else Starlette's.
pub(crate) fn app_not_found(
    state: &AppState,
    request: &Request,
) -> impl Future<Output = Response> + Send + 'static {
    let handled = status_handler(state, StatusCode::NOT_FOUND, None, request);
    async move {
        match handled {
            Some(response) => resolve_pending_handler(response).await,
            None => not_found_response(),
        }
    }
}

/// Runs the exception handler that the app resolved for its router's 404 or 405, if any.
pub(crate) fn status_handler(
    state: &AppState,
    status: StatusCode,
    allow: Option<&HeaderValue>,
    request: &Request,
) -> Option<Response> {
    let handler = state.routing_handlers.get()?.for_status(status)?;
    let input = RequestInput::new(
        request.method(),
        request.uri(),
        request.headers(),
        request.extensions(),
        Some(state.event_loop),
    );
    dispatch_status_handler(state.event_loop, handler, status, allow, &input)
}

/// Returns the 405 response for a path whose first matching route has the methods in `allow`.
/// Like Starlette, a custom handler gets the `Allow` header on its `HTTPException`
/// and answers in place of the default response, which has the `Allow` header.
pub(crate) fn method_not_allowed_response(
    state: &AppState,
    request: &Request,
    allow: u8,
) -> Response {
    let allow = allow_header(allow);
    status_handler(state, StatusCode::METHOD_NOT_ALLOWED, Some(&allow), request).unwrap_or_else(
        || {
            (
                StatusCode::METHOD_NOT_ALLOWED,
                [
                    (CONTENT_TYPE, HeaderValue::from_static("application/json")),
                    (ALLOW, allow),
                ],
                Bytes::from_static(br#"{"detail":"Method Not Allowed"}"#),
            )
                .into_response()
        },
    )
}
