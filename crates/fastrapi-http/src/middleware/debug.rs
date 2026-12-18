//! The debug page of an unhandled error, as Starlette's outermost `ServerErrorMiddleware`
//! gives it with `debug=True`. The server adds this layer only to a debug app.

use crate::exceptions::UnhandledError;
use axum::extract::Request;
use axum::http::header::{ACCEPT, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use fastrapi_pyutil::cached_py_import;
use pyo3::intern;
use pyo3::prelude::*;

cached_py_import!(
    SERVER_ERROR_MIDDLEWARE,
    "starlette.middleware.errors",
    "ServerErrorMiddleware"
);

/// Changes the 500 response of an unhandled error to Starlette's HTML traceback page when the
/// request accepts `text/html`.
pub async fn debug_page(request: Request, next: Next) -> Response {
    let html = accepts_html(request.headers());
    let mut response = next.run(request).await;
    if !html {
        return response;
    }
    let Some(UnhandledError(err)) = response.extensions_mut().remove() else {
        return response;
    };
    Python::attach(|py| match traceback_page(py, &err) {
        Ok(page) => {
            let mut page = (
                StatusCode::INTERNAL_SERVER_ERROR,
                [(
                    CONTENT_TYPE,
                    HeaderValue::from_static("text/html; charset=utf-8"),
                )],
                page,
            )
                .into_response();
            page.extensions_mut().insert(UnhandledError(err));
            page
        }
        Err(page_err) => {
            page_err.print(py);
            response.extensions_mut().insert(UnhandledError(err));
            response
        }
    })
}

fn accepts_html(headers: &HeaderMap) -> bool {
    headers
        .get(ACCEPT)
        .and_then(|accept| accept.to_str().ok())
        .is_some_and(|accept| accept.contains("text/html"))
}

/// The HTML traceback page of Starlette's `ServerErrorMiddleware.generate_html`.
fn traceback_page(py: Python<'_>, err: &PyErr) -> PyResult<String> {
    SERVER_ERROR_MIDDLEWARE
        .get(py)?
        .call1((py.None(),))?
        .call_method1(intern!(py, "generate_html"), (err.value(py),))?
        .extract()
}
