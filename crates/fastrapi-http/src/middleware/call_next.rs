//! This module contains the `call_next` support for starlette-style middleware.
//! It runs the next layers of the middleware stack and gives the result to Python as a `DownstreamResponse` object.

use fastrapi_runtime::py_bridge;
use fastrapi_runtime::server_state::{self, EventLoop};
use std::sync::Arc;

use super::registry::PyMiddleware;
use crate::asgi::has_content_length;
use crate::exceptions::{ErrorRequest, UnhandledError, plain_server_error, server_error_response};
use crate::render::{CookieValue, headers, set_cookie};
use crate::request::input::RequestInput;
use crate::request::py_request::create_middleware_request;
use crate::response::convert::convert_auto_response;
use axum::body::{Body, BodyDataStream, HttpBody as _, to_bytes};
use axum::extract::Request;
use axum::http::header::CONTENT_LENGTH;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use bytes::Bytes;
use fastrapi_runtime::blocking::run_python;
use futures_util::StreamExt;
use parking_lot::Mutex;
use pyo3::exceptions::{PyRuntimeError, PyStopAsyncIteration};
use pyo3::prelude::*;
use pyo3::types::{PyAny, PyBytes, PyDict, PyList};
use pyo3::{Bound, intern};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};

#[pyclass(
    frozen,
    name = "DownstreamResponse",
    module = "fastrapi.middleware",
    skip_from_py_object
)]
pub struct PyDownstreamResponse {
    status_code: AtomicU16,
    raw_headers: Py<PyList>,
    /// the `content-length` of a body of known size. Like the headers of Starlette's response,
    /// the headers list it, but only once Python reads them.
    content_length: Mutex<Option<HeaderValue>>,
    stream: Mutex<Option<BodyDataStream>>,
}

impl PyDownstreamResponse {
    /// The raw headers, with the `content-length` of a body of known size listed once.
    fn listed_headers<'py>(&self, py: Python<'py>) -> PyResult<&Bound<'py, PyList>> {
        let raw_headers = self.raw_headers.bind(py);
        if let Some(length) = self.content_length.lock().take() {
            raw_headers.append((
                PyBytes::new(py, CONTENT_LENGTH.as_str().as_bytes()),
                PyBytes::new(py, length.as_bytes()),
            ))?;
        }
        Ok(raw_headers)
    }
}

#[pymethods]
impl PyDownstreamResponse {
    #[getter]
    fn status_code(&self) -> u16 {
        self.status_code.load(Ordering::Relaxed)
    }

    #[setter]
    fn set_status_code(&self, status_code: u16) {
        self.status_code.store(status_code, Ordering::Relaxed);
    }

    #[getter]
    fn raw_headers<'py>(&self, py: Python<'py>) -> PyResult<&Bound<'py, PyList>> {
        self.listed_headers(py)
    }

    #[getter]
    fn headers<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.listed_headers(py)?;
        headers(py, &self.raw_headers)
    }

    #[getter]
    const fn body_iterator(slf: Py<Self>) -> PyBodyIterator {
        PyBodyIterator { response: slf }
    }

    #[pyo3(
        signature = (key, value=CookieValue::default(), max_age=None, expires=None, path=Some("/"), domain=None, secure=false, httponly=false, samesite=Some("lax"), partitioned=false),
        text_signature = "($self, key, value='', max_age=None, expires=None, path='/', domain=None, secure=False, httponly=False, samesite='lax', partitioned=False)"
    )]
    #[expect(
        clippy::too_many_arguments,
        reason = "the signature copies starlette Response.set_cookie"
    )]
    fn set_cookie(
        &self,
        py: Python<'_>,
        key: &str,
        value: CookieValue,
        max_age: Option<i64>,
        expires: Option<&Bound<'_, PyAny>>,
        path: Option<&str>,
        domain: Option<&str>,
        secure: bool,
        httponly: bool,
        samesite: Option<&str>,
        partitioned: bool,
    ) -> PyResult<()> {
        self.listed_headers(py)?;
        set_cookie(
            py,
            &self.raw_headers,
            key,
            value,
            max_age,
            expires,
            path,
            domain,
            secure,
            httponly,
            samesite,
            partitioned,
        )
    }

    #[pyo3(
        signature = (key, path=Some("/"), domain=None, secure=false, httponly=false, samesite=Some("lax"), partitioned=false),
        text_signature = "($self, key, path='/', domain=None, secure=False, httponly=False, samesite='lax', partitioned=False)"
    )]
    #[expect(
        clippy::too_many_arguments,
        reason = "the signature copies starlette Response.delete_cookie"
    )]
    fn delete_cookie(
        &self,
        py: Python<'_>,
        key: &str,
        path: Option<&str>,
        domain: Option<&str>,
        secure: bool,
        httponly: bool,
        samesite: Option<&str>,
        partitioned: bool,
    ) -> PyResult<()> {
        let expires = pyo3::types::PyInt::new(py, 0);
        self.listed_headers(py)?;
        set_cookie(
            py,
            &self.raw_headers,
            key,
            CookieValue::default(),
            Some(0),
            Some(expires.as_any()),
            path,
            domain,
            secure,
            httponly,
            samesite,
            partitioned,
        )
    }

    fn __repr__(&self) -> String {
        format!("DownstreamResponse(status_code={})", self.status_code())
    }
}

#[pyclass(frozen, name = "BodyIterator", module = "fastrapi.middleware")]
pub struct PyBodyIterator {
    response: Py<PyDownstreamResponse>,
}

#[pymethods]
impl PyBodyIterator {
    const fn __aiter__(slf: Bound<'_, Self>) -> Bound<'_, Self> {
        slf
    }

    fn __anext__(slf: Py<Self>, py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
        py_bridge::future_into_py(py, async move {
            let slot = &slf.get().response.get().stream;
            let next = py_bridge::lease(slot, async |stream: &mut BodyDataStream| {
                let next = stream.next().await;
                let ended = !matches!(next, Some(Ok(_)));
                (next, ended)
            })
            .await;
            match next.flatten() {
                Some(Ok(chunk)) => Ok(Python::attach(|py| {
                    drop(slf);
                    PyBytes::new(py, &chunk).unbind()
                })),
                Some(Err(err)) => Err(PyRuntimeError::new_err(err.to_string())),
                None => Err(PyStopAsyncIteration::new_err(())),
            }
        })
    }
}

#[pyclass(
    frozen,
    name = "CallNext",
    module = "fastrapi.middleware",
    skip_from_py_object
)]
pub struct PyCallNext {
    downstream: DownstreamSlot,
    event_loop: EventLoop,
}

type DownstreamSlot = Arc<Mutex<Option<Downstream>>>;

/// The `receive` of the request that a `call_next` middleware gets. It reads the request body
/// and puts it back, so that the next layers still get the body, like Starlette's cached request.
#[pyclass(
    frozen,
    name = "DownstreamReceive",
    module = "fastrapi.middleware",
    skip_from_py_object
)]
pub struct PyDownstreamReceive {
    downstream: DownstreamSlot,
    delivered: AtomicBool,
}

#[pymethods]
impl PyDownstreamReceive {
    fn __call__(slf: Py<Self>, py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
        let this = slf.get();
        let delivered = this.delivered.swap(true, Ordering::AcqRel);
        let body = this
            .downstream
            .lock()
            .as_mut()
            .filter(|_| !delivered)
            .map(|downstream| std::mem::take(downstream.request.body_mut()));
        py_bridge::future_into_py(py, async move {
            let body = match body {
                Some(body) => {
                    let body = to_bytes(body, usize::MAX)
                        .await
                        .map_err(|err| PyRuntimeError::new_err(err.to_string()))?;
                    if let Some(downstream) = slf.get().downstream.lock().as_mut() {
                        *downstream.request.body_mut() = Body::from(body.clone());
                    }
                    body
                }
                None => Bytes::new(),
            };
            Python::attach(|py| {
                drop(slf);
                let message = PyDict::new(py);
                if delivered {
                    message.set_item(intern!(py, "type"), intern!(py, "http.disconnect"))?;
                } else {
                    message.set_item(intern!(py, "type"), intern!(py, "http.request"))?;
                    message.set_item(intern!(py, "body"), PyBytes::new(py, &body))?;
                    message.set_item(intern!(py, "more_body"), false)?;
                }
                Ok(message.unbind())
            })
        })
    }
}

struct Downstream {
    request: Request,
    next: Next,
    /// the loop of the ASGI call, which the rest of the stack keeps.
    caller: Option<py_bridge::TaskLocals>,
}

#[pymethods]
impl PyCallNext {
    fn __call__<'py>(
        &self,
        py: Python<'py>,
        _request: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let Some(Downstream {
            mut request,
            next,
            caller,
        }) = self.downstream.lock().take()
        else {
            return Err(PyRuntimeError::new_err("call_next was already called"));
        };
        let context = py_bridge::RequestContext::capture(py)?;
        request.extensions_mut().insert(context.clone());
        let bridged = async move {
            let mut response =
                py_bridge::scoped_request_context(Some(context), next.run(request)).await;
            if let Some(UnhandledError(err)) = response.extensions_mut().remove() {
                return Err(Python::attach(|py| err.clone_ref(py)));
            }
            let (parts, body) = split_response(response);
            Python::attach(|py| Ok(parts_to_py(py, &parts, body)?.unbind()))
        };
        let locals = caller
            .as_ref()
            .map_or_else(|| self.event_loop.locals().into_owned(), Clone::clone);
        py_bridge::future_into_py_with_locals(
            py,
            locals,
            server_state::on_caller_loop(caller, bridged),
        )
    }
}

struct DownstreamParts {
    status: u16,
    headers: HeaderMap,
}

fn split_response(response: Response) -> (DownstreamParts, Body) {
    let (parts, body) = response.into_parts();
    (
        DownstreamParts {
            status: parts.status.as_u16(),
            headers: parts.headers,
        },
        body,
    )
}

fn parts_to_py<'py>(
    py: Python<'py>,
    parts: &DownstreamParts,
    body: Body,
) -> PyResult<Bound<'py, PyAny>> {
    let raw_headers = PyList::empty(py);
    for (name, value) in &parts.headers {
        raw_headers.append((
            PyBytes::new(py, name.as_str().as_bytes()),
            PyBytes::new(py, value.as_bytes()),
        ))?;
    }
    // like the `init_headers` of the Starlette response that `call_next` gives, a body of
    // known size declares its length.
    let content_length = body
        .size_hint()
        .exact()
        .filter(|_| has_content_length(parts.status) && !parts.headers.contains_key(CONTENT_LENGTH))
        .map(HeaderValue::from);

    Bound::new(
        py,
        PyDownstreamResponse {
            status_code: AtomicU16::new(parts.status),
            raw_headers: raw_headers.unbind(),
            content_length: Mutex::new(content_length),
            stream: Mutex::new(Some(body.into_data_stream())),
        },
    )
    .map(Bound::into_any)
}

fn py_to_response(py: Python<'_>, value: &Bound<'_, PyAny>) -> Response {
    if let Ok(downstream) = value.cast::<PyDownstreamResponse>() {
        let ds = downstream.get();
        let status =
            StatusCode::from_u16(ds.status_code()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let mut builder = Response::builder().status(status);
        for item in ds.raw_headers.bind(py).iter() {
            if let Ok((name, value)) = item.extract::<(&[u8], &[u8])>() {
                builder = builder.header(name, value);
            }
        }
        if let Some(length) = ds.content_length.lock().take() {
            builder = builder.header(CONTENT_LENGTH, length);
        }
        let body = ds
            .stream
            .lock()
            .take()
            .map_or_else(Body::empty, Body::from_stream);
        return builder.body(body).unwrap_or_else(|_| plain_server_error());
    }

    convert_auto_response(py, value)
}

enum Outcome {
    Respond(Response),
    /// The running middleware and its `Request`, which an error response keeps.
    Await(py_bridge::PyTaskFuture, Py<PyAny>),
}

/// The 500 response of an error that the middleware of `request` raised.
fn middleware_error(
    py: Python<'_>,
    err: &PyErr,
    event_loop: EventLoop,
    request: Py<PyAny>,
) -> Response {
    err.print(py);
    let mut response = server_error_response(py, err, Some(event_loop));
    response.extensions_mut().insert(ErrorRequest(request));
    response
}

/// Runs a `call_next` middleware in the request context that the layer above handed down.
pub(crate) async fn run_call_next(
    middleware: &'static PyMiddleware,
    request: Request,
    next: Next,
    event_loop: EventLoop,
) -> Response {
    let context = request
        .extensions()
        .get::<py_bridge::RequestContext>()
        .cloned();
    let downstream = Downstream {
        request,
        next,
        caller: server_state::caller(),
    };
    let call = move |py: Python<'_>| invoke(py, middleware, downstream, event_loop);
    py_bridge::scoped_request_context(context, async move {
        let outcome = if middleware.is_async {
            Ok(Python::attach(call))
        } else {
            run_python(call).await
        };

        match outcome {
            Ok(Ok(Outcome::Respond(response)) | Err(response)) => response,
            Ok(Ok(Outcome::Await(fut, request))) => {
                let awaited = fut.await;
                Python::attach(|py| match awaited {
                    Ok(value) => {
                        // drop the request while the thread is attached.
                        drop(request);
                        py_to_response(py, value.bind(py))
                    }
                    Err(err) => middleware_error(py, &err, event_loop, request),
                })
            }
            _ => {
                tracing::error!("call_next middleware returned no response");
                plain_server_error()
            }
        }
    })
    .await
}

fn invoke(
    py: Python<'_>,
    mw: &PyMiddleware,
    downstream: Downstream,
    event_loop: EventLoop,
) -> Result<Outcome, Response> {
    let fail = |err: PyErr| -> Response {
        err.print(py);
        server_error_response(py, &err, Some(event_loop))
    };

    let slot = Arc::new(Mutex::new(None));
    let receive = Bound::new(
        py,
        PyDownstreamReceive {
            downstream: Arc::clone(&slot),
            delivered: AtomicBool::new(false),
        },
    )
    .map_err(fail)?
    .into_any()
    .unbind();
    let req_obj = {
        let request = &downstream.request;
        let input = RequestInput::new(
            request.method(),
            request.uri(),
            request.headers(),
            request.extensions(),
            Some(event_loop),
        );
        create_middleware_request(py, &input, receive)
    }
    .map_err(fail)?
    .into_any()
    .unbind();
    *slot.lock() = Some(downstream);
    let downstream = slot;

    let call_next = Bound::new(
        py,
        PyCallNext {
            downstream,
            event_loop,
        },
    )
    .map_err(fail)?;

    match call_middleware(py, mw, &req_obj, &call_next, event_loop) {
        Ok(Returned::Awaitable(fut)) => Ok(Outcome::Await(fut, req_obj)),
        Ok(Returned::Value(value)) if value.is_none() => {
            tracing::error!("call_next middleware returned None without awaiting call_next");
            Err(plain_server_error())
        }
        Ok(Returned::Value(value)) => Ok(Outcome::Respond(py_to_response(py, &value))),
        Err(err) => Err(middleware_error(py, &err, event_loop, req_obj)),
    }
}

/// What a `call_next` middleware returned when it was called.
enum Returned<'py> {
    Value(Bound<'py, PyAny>),
    Awaitable(py_bridge::PyTaskFuture),
}

fn call_middleware<'py>(
    py: Python<'py>,
    mw: &PyMiddleware,
    request: &Py<PyAny>,
    call_next: &Bound<'py, PyCallNext>,
    event_loop: EventLoop,
) -> PyResult<Returned<'py>> {
    let result = mw.func.bind(py).call1((request, call_next))?;
    // A plain `def` middleware may return `call_next(request)` un-awaited, which Starlette still awaits.
    if !result.is_none() && (mw.is_async || result.hasattr(intern!(py, "__await__"))?) {
        return py_bridge::schedule_task(py, event_loop, result).map(Returned::Awaitable);
    }
    Ok(Returned::Value(result))
}
