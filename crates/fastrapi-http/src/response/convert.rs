//! This module converts Python return values into axum responses.
//! It supports the fastrapi response classes, starlette responses, and plain Python values.

use super::classes::{
    PyFileResponse, PyHTMLResponse, PyJSONResponse, PyPlainTextResponse, PyRedirectResponse,
    PyStreamingResponse, quoted_location,
};
use super::file::{RangeRejected, convert_file_response};
use super::model::{
    ResponseFormatter, ResponseType, dump_response_model, response_adapter,
    serialize_response_model,
};
use super::object::{
    ResponseKind, apply_response_metadata, extract_base_response_data, render_body, render_failed,
    rendered_response, response_kind, response_status,
};
use super::sse::JSONABLE_ENCODER;
use super::stream::convert_streaming_response;
use crate::background::{BackgroundJob, BackgroundRun, OwnBackground, run_after_body};
use crate::status;
use axum::body::Body;
use axum::http::header::CONTENT_TYPE;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use bytes::Bytes;
use fastrapi_pyutil::body::{bytes_body, str_body};
use fastrapi_pyutil::json::{py_json_response_with_dump_options, py_json_response_with_status};
use fastrapi_runtime::py_bridge::current_server;
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyBytes, PyDict, PyFloat, PyInt, PyList, PySet, PyString};
use pyo3::{Bound, Py, PyAny, intern};
use std::str::from_utf8;
use tracing::error;

const fn body_allowed(status: StatusCode) -> bool {
    status::body_allowed(status.as_u16())
}

fn null_json_response(status: StatusCode) -> Response {
    (
        status,
        [(CONTENT_TYPE, HeaderValue::from_static("application/json"))],
        Bytes::from_static(b"null"),
    )
        .into_response()
}

/// The JSON response of a status without a body, such as 204: like FastAPI's `JSONResponse`,
/// it keeps its content type.
#[cold]
fn empty_json_response(status: StatusCode) -> Response {
    (
        status,
        [(CONTENT_TYPE, HeaderValue::from_static("application/json"))],
    )
        .into_response()
}

/// Whether the value is exactly a `dict`, `list`, `str`, `int`, `bool` or `float`. Such a
/// value is never a response object, so it can skip the response class checks.
#[must_use]
pub fn is_plain_value(value: &Bound<'_, PyAny>) -> bool {
    value.is_exact_instance_of::<PyDict>()
        || value.is_exact_instance_of::<PyList>()
        || value.is_exact_instance_of::<PyString>()
        || value.is_exact_instance_of::<PyInt>()
        || value.is_exact_instance_of::<PyBool>()
        || value.is_exact_instance_of::<PyFloat>()
}

/// Like [`is_plain_value`], but it also accepts subclasses of those types and `set`. The
/// handler path without a request uses it to write JSON without looking at response classes.
#[must_use]
pub fn is_plain_or_subclass_value(value: &Bound<'_, PyAny>) -> bool {
    value.is_instance_of::<PyDict>()
        || value.is_instance_of::<PyList>()
        || value.is_instance_of::<PySet>()
        || value.is_instance_of::<PyString>()
        || value.is_instance_of::<PyBool>()
        || value.is_instance_of::<PyInt>()
        || value.is_instance_of::<PyFloat>()
}

#[inline(always)]
pub fn convert_response_by_type(
    py: Python,
    result: &Bound<PyAny>,
    formatter: &ResponseFormatter,
    request_headers: Option<&HeaderMap>,
) -> PyResult<Response> {
    if result.is_none() || is_plain_value(result) {
        return convert_response_value(py, result, formatter, request_headers, true);
    }
    let kind = response_kind(result);
    if kind == ResponseKind::Unknown {
        return convert_response_value(py, result, formatter, request_headers, false);
    }
    let background = result
        .getattr_opt(intern!(py, "background"))
        .ok()
        .flatten()
        .filter(|background| !background.is_none());
    let mut response = if kind == ResponseKind::File {
        convert_file_response(py, result, request_headers)?
    } else {
        convert_response_object(py, result, kind)
    };
    if let Some(background) = background {
        if !matches!(kind, ResponseKind::Streaming | ResponseKind::Sse)
            && response.extensions().get::<RangeRejected>().is_none()
            && let Some(event_loop) = current_server()
        {
            response = run_after_body(
                response,
                BackgroundRun(BackgroundJob::Value(background.unbind()), event_loop),
            );
        }
        response.extensions_mut().insert(OwnBackground);
    }
    Ok(response)
}

fn convert_response_object(py: Python, result: &Bound<PyAny>, kind: ResponseKind) -> Response {
    match kind {
        ResponseKind::Streaming | ResponseKind::Sse => convert_streaming_response(py, result),
        ResponseKind::Json => convert_json_response(py, result),
        ResponseKind::Text => convert_text_response(py, result),
        ResponseKind::Html => convert_html_response(py, result),
        ResponseKind::Redirect => convert_redirect_response(py, result),
        ResponseKind::Base | ResponseKind::Unknown | ResponseKind::File => {
            convert_auto_response(py, result)
        }
    }
}

#[inline(always)]
fn convert_response_value(
    py: Python,
    result: &Bound<PyAny>,
    formatter: &ResponseFormatter,
    request_headers: Option<&HeaderMap>,
    plain: bool,
) -> PyResult<Response> {
    if !plain
        && let Some(factory) = &formatter.stream_factory
        && response_kind(result) == ResponseKind::Unknown
        && (result.hasattr(intern!(py, "__anext__"))? || result.hasattr(intern!(py, "__next__"))?)
    {
        let streamed = factory.bind(py).call1((result,))?;
        return convert_response_by_type(py, &streamed, formatter, request_headers);
    }
    let model = formatter
        .response_model
        .as_ref()
        .filter(|model| !model.bind(py).is_none());
    // With a response model, `None` is validated like any other value.
    if result.is_none() && model.is_none() {
        let status = formatter.default_status.unwrap_or(StatusCode::OK);
        match formatter.response_type {
            ResponseType::Json | ResponseType::Auto if body_allowed(status) => {
                return Ok(null_json_response(status));
            }
            ResponseType::Json | ResponseType::Auto => return Ok(empty_json_response(status)),
            ResponseType::Custom
            | ResponseType::PlainText
            | ResponseType::Html
            | ResponseType::Redirect => {}
            ResponseType::File => return Ok(status.into_response()),
        }
    }

    let default_status = formatter.default_status.unwrap_or(StatusCode::OK);
    let mut final_result = result;
    let dumped;
    // A dumped model is plain data, so only a value without a model can be a response object.
    let mut plain = plain;

    if let Some(model) = model {
        let codec = response_adapter(py, formatter, model)?;
        if matches!(
            formatter.response_type,
            ResponseType::Json | ResponseType::Auto
        ) {
            let body = serialize_response_model(py, codec, final_result)?;
            let response = if body_allowed(default_status) {
                (
                    default_status,
                    [(CONTENT_TYPE, HeaderValue::from_static("application/json"))],
                    body,
                )
                    .into_response()
            } else {
                empty_json_response(default_status)
            };
            return Ok(response);
        }
        dumped = dump_response_model(py, codec, final_result)?;
        final_result = &dumped;
        plain = true;
    }

    let response = match formatter.response_type {
        ResponseType::PlainText => (
            default_status,
            [(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/plain; charset=utf-8"),
            )],
            text_body(py, final_result)?,
        )
            .into_response(),

        ResponseType::Json => py_json_response_with_dump_options(
            py,
            default_status,
            final_result,
            formatter.serialization_hint,
            formatter.dump_options.as_ref().map(|d| d.bind(py)),
        )?,

        ResponseType::Html => (default_status, Html(text_body(py, final_result)?)).into_response(),

        // a value that is not a response is the url, like FastAPI's `RedirectResponse(content)`.
        ResponseType::Redirect
            if final_result.is_instance_of::<PyString>()
                || response_kind(final_result) == ResponseKind::Unknown =>
        {
            url_redirect(py, final_result, formatter.default_status)?
        }

        ResponseType::Redirect => convert_redirect_response(py, final_result),

        ResponseType::File
            if final_result.is_instance_of::<PyString>()
                || final_result.hasattr(intern!(py, "__fspath__"))? =>
        {
            let file = py.get_type::<PyFileResponse>().call1((final_result,))?;
            convert_file_response(py, &file, request_headers)?
        }

        ResponseType::File => convert_file_response(py, final_result, request_headers)?,

        ResponseType::Custom => match &formatter.response_class {
            Some(class) => {
                // FastAPI gives the class the `jsonable_encoder` form of a value without a model.
                let encoded = match model {
                    Some(_) => None,
                    None => Some(JSONABLE_ENCODER.get(py)?.call1((final_result,))?),
                };
                let content = encoded.as_ref().unwrap_or(final_result);
                custom_class_response(py, class, content, formatter.default_status)?
            }
            None => py_json_response_with_status(py, default_status, final_result)?,
        },

        ResponseType::Auto => {
            let object = if plain {
                None
            } else {
                convert_by_response_class(py, final_result, request_headers)
            };
            match object {
                Some(response) => response?,
                None => py_json_response_with_status(py, default_status, final_result)?,
            }
        }
    };

    if body_allowed(default_status) {
        return Ok(response);
    }
    let (mut parts, _) = response.into_parts();
    parts.headers.remove(header::CONTENT_LENGTH);
    Ok(Response::from_parts(parts, Body::empty()))
}

/// The body of a `PlainTextResponse` or `HTMLResponse` route for a return value that is not a
/// response. FastAPI gives the class `jsonable_encoder(value)`, and its `render` encodes a str
/// and fails for other values.
#[inline]
fn text_body(py: Python<'_>, content: &Bound<'_, PyAny>) -> PyResult<Bytes> {
    if let Ok(text) = content.cast::<PyString>() {
        return str_body(text);
    }
    if content.is_none() {
        return Ok(Bytes::new());
    }
    // `jsonable_encoder` decodes bytes as utf-8, so only valid utf-8 keeps its bytes as they are.
    if let Ok(bytes) = content.cast::<PyBytes>()
        && from_utf8(bytes.as_bytes()).is_ok()
    {
        return Ok(bytes_body(bytes));
    }
    render_body(py, &JSONABLE_ENCODER.get(py)?.call1((content,))?, "utf-8")
}

/// Builds the route's `response_class` from a plain return value, like FastAPI's
/// `response_class(content, status_code=...)`.
fn custom_class_response(
    py: Python<'_>,
    class: &Py<PyAny>,
    content: &Bound<'_, PyAny>,
    status: Option<StatusCode>,
) -> PyResult<Response> {
    let kwargs = PyDict::new(py);
    if let Some(status) = status {
        kwargs.set_item(intern!(py, "status_code"), status.as_u16())?;
    }
    let response = class.bind(py).call((content,), Some(&kwargs))?;
    Ok(convert_auto_response(py, &response))
}

#[inline(always)]
pub fn convert_html_response(py: Python, result: &Bound<PyAny>) -> Response {
    if let Some(response) = rendered_response(result) {
        return response;
    }
    if let Ok(resp_bound) = result.cast::<PyHTMLResponse>() {
        let resp = resp_bound.borrow();
        let status_code = StatusCode::from_u16(resp.status_code).unwrap_or(StatusCode::OK);
        let content = match render_body(py, resp.content.bind(py), &resp.charset) {
            Ok(content) => content,
            Err(err) => return render_failed(py, &err),
        };
        let res = (status_code, Html(content)).into_response();
        apply_response_metadata(py, res, resp.headers.as_ref(), resp.media_type.as_deref())
    } else if response_kind(result) == ResponseKind::Html {
        let data = extract_base_response_data(result, StatusCode::OK);
        let content = match data.content.map_or_else(
            || Ok(Bytes::new()),
            |content| render_body(py, &content, "utf-8"),
        ) {
            Ok(content) => content,
            Err(err) => return render_failed(py, &err),
        };
        let res = (data.status_code, Html(content)).into_response();
        apply_response_metadata(py, res, data.headers.as_ref(), data.media_type.as_deref())
    } else {
        error!("Expected HTMLResponse, but got another type.");
        StatusCode::INTERNAL_SERVER_ERROR.into_response()
    }
}

#[inline(always)]
pub fn convert_json_response(py: Python, result: &Bound<PyAny>) -> Response {
    if let Some(response) = rendered_response(result) {
        return response;
    }
    if let Ok(resp_bound) = result.cast::<PyJSONResponse>() {
        let resp = resp_bound.borrow();
        let status_code = StatusCode::from_u16(resp.status_code).unwrap_or(StatusCode::OK);
        let res = py_json_response_with_status(py, status_code, resp.content.bind(py))
            .unwrap_or_else(|err| render_failed(py, &err));
        apply_response_metadata(py, res, resp.headers.as_ref(), resp.media_type.as_deref())
    } else {
        if response_kind(result) != ResponseKind::Json {
            error!("Expected JSONResponse, but got another type.");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }

        let data = extract_base_response_data(result, StatusCode::OK);
        let res = match data.content {
            Some(ref content) => py_json_response_with_status(py, data.status_code, content)
                .unwrap_or_else(|err| render_failed(py, &err)),
            None => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        };
        apply_response_metadata(py, res, data.headers.as_ref(), data.media_type.as_deref())
    }
}

#[inline(always)]
pub fn convert_text_response(py: Python, result: &Bound<PyAny>) -> Response {
    if let Some(response) = rendered_response(result) {
        return response;
    }
    if let Ok(resp_bound) = result.cast::<PyPlainTextResponse>() {
        let resp = resp_bound.borrow();
        let status_code = StatusCode::from_u16(resp.status_code).unwrap_or(StatusCode::OK);
        let content = match render_body(py, resp.content.bind(py), &resp.charset) {
            Ok(content) => content,
            Err(err) => return render_failed(py, &err),
        };
        let res = (
            status_code,
            [(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/plain; charset=utf-8"),
            )],
            content,
        )
            .into_response();
        apply_response_metadata(py, res, resp.headers.as_ref(), resp.media_type.as_deref())
    } else if response_kind(result) == ResponseKind::Text {
        let data = extract_base_response_data(result, StatusCode::OK);
        let content = match data.content.map_or_else(
            || Ok(Bytes::new()),
            |content| render_body(py, &content, "utf-8"),
        ) {
            Ok(content) => content,
            Err(err) => return render_failed(py, &err),
        };
        let res = (
            data.status_code,
            [(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/plain; charset=utf-8"),
            )],
            content,
        )
            .into_response();
        apply_response_metadata(py, res, data.headers.as_ref(), data.media_type.as_deref())
    } else {
        error!("Expected PlainTextResponse, but got another type.");
        StatusCode::INTERNAL_SERVER_ERROR.into_response()
    }
}

/// The redirect of a route that returns the url. Like FastAPI, a value that is not a string
/// goes through `jsonable_encoder`, and Starlette's `RedirectResponse` quotes its `str()`.
fn url_redirect(
    py: Python<'_>,
    url: &Bound<'_, PyAny>,
    status: Option<StatusCode>,
) -> PyResult<Response> {
    let url = if url.is_instance_of::<PyString>() || url.is_none() {
        url.str()?
    } else {
        JSONABLE_ENCODER.get(py)?.call1((url,))?.str()?
    };
    let location = HeaderValue::from_str(&quoted_location(&url.to_cow()?))
        .map_err(|err| PyValueError::new_err(err.to_string()))?;
    Ok((
        status.unwrap_or(StatusCode::TEMPORARY_REDIRECT),
        [(header::LOCATION, location)],
    )
        .into_response())
}

fn redirect_response(status: u16, url: &str) -> Response {
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::TEMPORARY_REDIRECT);
    HeaderValue::try_from(url).map_or_else(
        |_| StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        |location| (status, [(header::LOCATION, location)]).into_response(),
    )
}

#[inline(always)]
pub fn convert_redirect_response(py: Python, result: &Bound<PyAny>) -> Response {
    if let Some(response) = rendered_response(result) {
        return response;
    }
    if let Ok(resp_bound) = result.cast::<PyRedirectResponse>() {
        let resp = resp_bound.borrow();
        let res = redirect_response(resp.status_code, &resp.url);
        apply_response_metadata(py, res, resp.headers.as_ref(), None)
    } else if response_kind(result) == ResponseKind::Redirect {
        let url = result
            .getattr(intern!(py, "url"))
            .ok()
            .and_then(|url| url.str().ok().map(|url| url.to_string()))
            .unwrap_or_default();
        let status = result
            .getattr(intern!(py, "status_code"))
            .ok()
            .and_then(|status| status.extract::<u16>().ok())
            .unwrap_or(307);
        let headers = result
            .getattr(intern!(py, "headers"))
            .ok()
            .and_then(|h| h.extract::<Py<PyDict>>().ok());
        let res = redirect_response(status, &url);
        apply_response_metadata(py, res, headers.as_ref(), None)
    } else {
        error!("Expected RedirectResponse, but got another type.");
        StatusCode::INTERNAL_SERVER_ERROR.into_response()
    }
}

/// Converts a response object by its class. It returns `None` for a value that is not one
/// of the response classes, which the caller then writes as JSON.
fn convert_by_response_class(
    py: Python,
    result: &Bound<PyAny>,
    request_headers: Option<&HeaderMap>,
) -> Option<PyResult<Response>> {
    let kind = response_kind(result);
    let response = if result.is_instance_of::<PyJSONResponse>() || kind == ResponseKind::Json {
        convert_json_response(py, result)
    } else if result.is_instance_of::<PyPlainTextResponse>() || kind == ResponseKind::Text {
        convert_text_response(py, result)
    } else if result.is_instance_of::<PyHTMLResponse>() || kind == ResponseKind::Html {
        convert_html_response(py, result)
    } else if result.is_instance_of::<PyRedirectResponse>() || kind == ResponseKind::Redirect {
        convert_redirect_response(py, result)
    } else if result.is_instance_of::<PyStreamingResponse>()
        || matches!(kind, ResponseKind::Streaming | ResponseKind::Sse)
    {
        convert_streaming_response(py, result)
    } else if result.is_instance_of::<PyFileResponse>() || kind == ResponseKind::File {
        return Some(convert_file_response(py, result, request_headers));
    } else {
        return None;
    };
    Some(Ok(response))
}

#[inline(always)]
#[must_use]
pub fn convert_auto_response(py: Python, result: &Bound<PyAny>) -> Response {
    if let Some(response) = rendered_response(result) {
        return response;
    }
    if result.is_none() {
        return null_json_response(StatusCode::OK);
    }

    if let Some(response) = convert_by_response_class(py, result, None) {
        return response.unwrap_or_else(|err| render_failed(py, &err));
    }

    let status = response_status(result, StatusCode::OK);
    py_json_response_with_status(py, status, result).unwrap_or_else(|err| render_failed(py, &err))
}
