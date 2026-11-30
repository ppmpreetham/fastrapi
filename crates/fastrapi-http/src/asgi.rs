//! This module carries ASGI messages between Rust and the `receive` and `send` callables of Python.
//! It reads a request body from `receive` and sends an axum response through `send`.

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use bytes::{Bytes, BytesMut};
use fastrapi_pyutil::body::bytes_body;
use fastrapi_runtime::py_bridge;
use futures_util::StreamExt;
use pyo3::exceptions::PyRuntimeError;
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::types::{PyAny, PyByteArray, PyBytes, PyDict, PyList};

/// Awaits one message from an ASGI `receive` callable.
pub async fn asgi_receive(
    locals: &py_bridge::TaskLocals,
    receive: &Py<PyAny>,
) -> PyResult<Py<PyAny>> {
    let fut = Python::attach(|py| -> PyResult<_> {
        let awaitable = receive.bind(py).call0()?;
        py_bridge::into_future_with_locals(locals, awaitable)
    })?;
    fut.await
}

/// The response sent when a request body is larger than `max_body_size`.
#[must_use]
pub fn payload_too_large() -> Response {
    (StatusCode::PAYLOAD_TOO_LARGE, "Request body too large").into_response()
}

/// Calls the `receive` callable of the middleware and assembles the body again.
/// It returns `None` as soon as the body grows past `limit`.
pub async fn drain_receive(
    locals: &py_bridge::TaskLocals,
    receive: &Py<PyAny>,
    limit: usize,
) -> PyResult<Option<Bytes>> {
    let mut buf = BytesMut::new();
    loop {
        let msg = asgi_receive(locals, receive).await?;

        let (chunk, more) = Python::attach(|py| parse_request_message(py, msg.bind(py)));
        let Some(chunk) = chunk else {
            break;
        };
        if chunk.len() > limit.saturating_sub(buf.len()) {
            return Ok(None);
        }
        buf.extend(chunk);
        if !more {
            break;
        }
    }
    Ok(Some(buf.freeze()))
}

/// Reads (`body`, `more_body`) from an ASGI `http.request` message.
/// The body is `None` when the client disconnects.
fn parse_request_message(py: Python<'_>, msg: &Bound<'_, PyAny>) -> (Option<Bytes>, bool) {
    let Ok(kind) = msg.get_item(intern!(py, "type")) else {
        return (None, false);
    };
    if kind
        .extract::<String>()
        .is_ok_and(|kind| kind == "http.disconnect")
    {
        return (None, false);
    }

    let body = msg
        .get_item(intern!(py, "body"))
        .ok()
        .and_then(|raw| python_bytes(py, &raw));
    let more = msg
        .get_item(intern!(py, "more_body"))
        .ok()
        .and_then(|value| value.is_truthy().ok())
        .unwrap_or(false);
    (body, more)
}

pub(crate) fn python_bytes(py: Python<'_>, obj: &Bound<'_, PyAny>) -> Option<Bytes> {
    if let Ok(bytes) = obj.cast::<PyBytes>() {
        return Some(bytes_body(bytes));
    }
    if let Ok(bytearray) = obj.cast::<PyByteArray>() {
        return Some(Bytes::from(bytearray.to_vec()));
    }
    let as_bytes = obj.call_method0(intern!(py, "__bytes__")).ok()?;
    let bytes = as_bytes.cast::<PyBytes>().ok()?;
    Some(bytes_body(bytes))
}

/// The ASGI message types a response is sent with.
#[derive(Clone, Copy)]
pub enum ResponseMessages {
    /// `http.response.start` and `http.response.body`.
    Http,
    /// `websocket.http.response.start` and `websocket.http.response.body`, which deny a handshake.
    WebSocketDenial,
}

impl ResponseMessages {
    const fn start(self) -> &'static str {
        match self {
            Self::Http => "http.response.start",
            Self::WebSocketDenial => "websocket.http.response.start",
        }
    }

    const fn body(self) -> &'static str {
        match self {
            Self::Http => "http.response.body",
            Self::WebSocketDenial => "websocket.http.response.body",
        }
    }
}

/// Sends `http.response.start`, then one `http.response.body` message per body frame.
pub async fn send_response(
    locals: &py_bridge::TaskLocals,
    send: &Py<PyAny>,
    resp: Response,
) -> PyResult<()> {
    send_response_as(locals, send, resp, ResponseMessages::Http).await
}

/// Sends the response with the given kind of ASGI messages.
pub async fn send_response_as(
    locals: &py_bridge::TaskLocals,
    send: &Py<PyAny>,
    resp: Response,
    messages: ResponseMessages,
) -> PyResult<()> {
    let (parts, body) = resp.into_parts();
    let start = Python::attach(|py| -> PyResult<Py<PyAny>> {
        let msg = PyDict::new(py);
        msg.set_item(intern!(py, "type"), messages.start())?;
        msg.set_item(intern!(py, "status"), parts.status.as_u16())?;
        let headers = PyList::empty(py);
        for (name, value) in &parts.headers {
            headers.append((
                PyBytes::new(py, name.as_str().as_bytes()),
                PyBytes::new(py, value.as_bytes()),
            ))?;
        }
        msg.set_item(intern!(py, "headers"), headers)?;
        Ok(msg.unbind().into_any())
    })?;
    asgi_call(locals, send, start).await?;

    let mut frames = body.into_data_stream();
    while let Some(chunk) = frames.next().await {
        let chunk = chunk.map_err(|err| PyRuntimeError::new_err(err.to_string()))?;
        if !chunk.is_empty() {
            asgi_call(locals, send, body_message(messages, &chunk, true)?).await?;
        }
    }
    asgi_call(locals, send, body_message(messages, &[], false)?).await
}

fn body_message(messages: ResponseMessages, chunk: &[u8], more_body: bool) -> PyResult<Py<PyAny>> {
    Python::attach(|py| {
        let msg = PyDict::new(py);
        msg.set_item(intern!(py, "type"), messages.body())?;
        msg.set_item(intern!(py, "body"), PyBytes::new(py, chunk))?;
        msg.set_item(intern!(py, "more_body"), more_body)?;
        Ok(msg.unbind().into_any())
    })
}

/// Awaits one `send(message)` call on the Python event loop.
pub async fn asgi_call(
    locals: &py_bridge::TaskLocals,
    target: &Py<PyAny>,
    message: Py<PyAny>,
) -> PyResult<()> {
    let fut = Python::attach(|py| -> PyResult<_> {
        let awaitable = target.bind(py).call1((message.bind(py),))?;
        py_bridge::into_future_with_locals(locals, awaitable)
    })?;
    fut.await?;
    Ok(())
}
