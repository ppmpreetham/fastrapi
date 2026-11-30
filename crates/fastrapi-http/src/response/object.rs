//! This module reads a Python response object: its kind, status code, headers, and rendered body.
//! It also puts the headers of a response class on an axum response.

use crate::exceptions::server_error_response;
use crate::render::render;
use axum::body::Body;
use axum::http::header::CONTENT_TYPE;
use axum::http::{HeaderName, HeaderValue, StatusCode};
use axum::response::Response;
use bytes::Bytes;
use fastrapi_pyutil::body::bytes_body;
use fastrapi_pyutil::type_cache::TypeCache;
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict, PyList, PyTuple, PyType};
use pyo3::{Bound, Py, PyAny, intern};
use std::collections::HashSet;
use std::sync::LazyLock;
use tracing::error;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResponseKind {
    Unknown,
    Base,
    Json,
    Text,
    Html,
    Redirect,
    Streaming,
    Sse,
    File,
}

static RESPONSE_KIND_CACHE: LazyLock<TypeCache<ResponseKind>> =
    LazyLock::new(|| TypeCache::new(32, 1024));

#[inline]
pub(crate) fn response_kind(result: &Bound<'_, PyAny>) -> ResponseKind {
    RESPONSE_KIND_CACHE.get_or_probe(result.get_type(), probe_response_kind)
}

fn probe_response_kind(ty: &Bound<'_, PyType>) -> ResponseKind {
    let own = kind_from_name(ty);
    if own != ResponseKind::Unknown {
        return own;
    }
    ty.mro()
        .iter()
        .skip(1)
        .filter_map(|base| base.cast_into::<PyType>().ok())
        .filter(|base| {
            base.module().is_ok_and(|module| {
                module.to_str().is_ok_and(|module| {
                    ["starlette", "fastapi", "fastrapi"].iter().any(|root| {
                        module
                            .strip_prefix(root)
                            .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
                    })
                })
            })
        })
        .map(|base| kind_from_name(&base))
        .find(|kind| *kind != ResponseKind::Unknown)
        .unwrap_or(ResponseKind::Unknown)
}

fn kind_from_name(ty: &Bound<'_, PyType>) -> ResponseKind {
    let Ok(name) = ty.name() else {
        return ResponseKind::Unknown;
    };
    let Ok(name) = name.to_str() else {
        return ResponseKind::Unknown;
    };
    match name.rsplit('.').next().unwrap_or(name) {
        "Response" => ResponseKind::Base,
        "JSONResponse" | "ORJSONResponse" | "UJSONResponse" => ResponseKind::Json,
        "PlainTextResponse" => ResponseKind::Text,
        "HTMLResponse" => ResponseKind::Html,
        "RedirectResponse" => ResponseKind::Redirect,
        "StreamingResponse" => ResponseKind::Streaming,
        "EventSourceResponse" => ResponseKind::Sse,
        "FileResponse" => ResponseKind::File,
        _ => ResponseKind::Unknown,
    }
}

pub(crate) fn response_status(result: &Bound<'_, PyAny>, default: StatusCode) -> StatusCode {
    result
        .getattr(intern!(result.py(), "status_code"))
        .ok()
        .and_then(|status| status.extract::<u16>().ok())
        .and_then(|status| StatusCode::from_u16(status).ok())
        .unwrap_or(default)
}

pub struct BaseResponseData<'py> {
    pub status_code: StatusCode,
    pub content: Option<Bound<'py, PyAny>>,
    pub headers: Option<Py<PyDict>>,
    pub media_type: Option<String>,
}

pub fn extract_base_response_data<'py>(
    result: &Bound<'py, PyAny>,
    default_status: StatusCode,
) -> BaseResponseData<'py> {
    let status_code = response_status(result, default_status);
    let content = result.getattr(intern!(result.py(), "content")).ok();
    let headers = result
        .getattr(intern!(result.py(), "headers"))
        .ok()
        .and_then(|h| h.extract::<Py<PyDict>>().ok());
    let media_type = result
        .getattr(intern!(result.py(), "media_type"))
        .ok()
        .and_then(|m| m.extract::<String>().ok());
    BaseResponseData {
        status_code,
        content,
        headers,
        media_type,
    }
}

pub fn apply_response_metadata(
    py: Python<'_>,
    mut res: Response,
    headers: Option<&Py<PyDict>>,
    media_type: Option<&str>,
) -> Response {
    // Like Starlette's `init_headers`: supplied headers replace the defaults,
    // and a supplied `content-type` wins over `media_type`.
    let mut supplied: Vec<HeaderName> = Vec::new();
    if let Some(headers) = headers {
        for (key, value) in headers.bind(py).iter() {
            let parsed = key
                .extract::<&str>()
                .ok()
                .zip(value.extract::<&str>().ok())
                .and_then(|(key, value)| {
                    Some((
                        HeaderName::try_from(key).ok()?,
                        HeaderValue::try_from(value).ok()?,
                    ))
                });
            let Some((name, value)) = parsed else {
                error!("the response has an invalid header");
                return render_failed(py, &PyValueError::new_err("Invalid HTTP header value."));
            };
            if supplied.contains(&name) {
                res.headers_mut().append(name, value);
            } else {
                res.headers_mut().insert(name.clone(), value);
                supplied.push(name);
            }
        }
    }

    if let Some(media_type) = media_type
        && !supplied.contains(&CONTENT_TYPE)
        && let Ok(hval) = HeaderValue::try_from(media_type)
    {
        res.headers_mut().insert(CONTENT_TYPE, hval);
    }

    res
}

/// A response that could not be rendered fails like an exception raised in the endpoint.
pub(crate) fn render_failed(py: Python<'_>, err: &PyErr) -> Response {
    error!("failed to render the response: {err}");
    server_error_response(py, err, None)
}

/// Encodes response content the way Starlette's `Response.render` does.
pub(crate) fn render_body(
    py: Python<'_>,
    content: &Bound<'_, PyAny>,
    charset: &str,
) -> PyResult<Bytes> {
    let rendered = render(py, content, "Response", charset)?;
    if let Ok(bytes) = rendered.cast::<PyBytes>() {
        return Ok(bytes_body(bytes));
    }
    let bytes = py.get_type::<PyBytes>().call1((rendered,))?;
    Ok(bytes_body(bytes.cast::<PyBytes>()?))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RawHeaders {
    All,
    CookiesOnly,
}

pub(crate) fn apply_raw_headers(
    mut res: Response,
    result: &Bound<'_, PyAny>,
    which: RawHeaders,
) -> Response {
    let Ok(raw) = result.getattr(intern!(result.py(), "raw_headers")) else {
        return res;
    };
    let Ok(raw) = raw.cast::<PyList>() else {
        return res;
    };
    let mut replaced = HashSet::new();
    for item in raw.iter() {
        let Ok(item) = item.cast::<PyTuple>() else {
            continue;
        };
        let Ok(name_item) = item.get_item(0) else {
            continue;
        };
        let Ok(value_item) = item.get_item(1) else {
            continue;
        };
        let Ok(name) = name_item.extract::<&[u8]>() else {
            continue;
        };
        let Ok(value) = value_item.extract::<&[u8]>() else {
            continue;
        };
        if which == RawHeaders::CookiesOnly && !name.eq_ignore_ascii_case(b"set-cookie") {
            continue;
        }
        if let (Ok(name), Ok(value)) =
            (HeaderName::from_bytes(name), HeaderValue::from_bytes(value))
        {
            if replaced.insert(name.clone()) {
                res.headers_mut().remove(&name);
            }
            res.headers_mut().append(name, value);
        }
    }
    res
}

pub(crate) fn rendered_response(result: &Bound<'_, PyAny>) -> Option<Response> {
    let py = result.py();
    let body = result
        .getattr_opt(intern!(py, "body"))
        .ok()
        .flatten()
        .filter(|body| !body.is_none())?;
    let body = if let Ok(bytes) = body.cast::<PyBytes>() {
        bytes_body(bytes)
    } else if let Ok(bytes) = body.extract::<&[u8]>() {
        Bytes::copy_from_slice(bytes)
    } else {
        let bytes = body.call_method0(intern!(py, "tobytes")).ok()?;
        Bytes::copy_from_slice(bytes.extract::<&[u8]>().ok()?)
    };
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = response_status(result, StatusCode::OK);
    Some(apply_raw_headers(response, result, RawHeaders::All))
}
