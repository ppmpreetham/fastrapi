//! This module contains the `Request` Python class, which is compatible with starlette.
//! It gives Python access to the body of a request, its form, and its JSON.

use super::connection::PyHTTPConnection;
use super::cookies::cookie_dict;
use super::input::RequestInput;
use super::scope::{PyScopeHeaders, http_scope, path_params};
use crate::exceptions::http_exception;
use crate::form::parse::{FormLimits, PyFormCall, parse_form, to_form_data};
use crate::render::JSON_LOADS;
use axum::http::HeaderMap;
use axum::http::header::COOKIE;
use bytes::Bytes;
use fastrapi_pyutil::body::bytes_body;
use fastrapi_pyutil::imports::STARLETTE_HEADERS;
use fastrapi_runtime::py_bridge;
use futures_util::FutureExt;
use pyo3::exceptions::{PyAssertionError, PyRuntimeError, PyStopIteration};
use pyo3::prelude::*;
use pyo3::types::{PyAny, PyBytes, PyDict, PyList};
use pyo3::{Py, PyClassInitializer, intern};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::OnceCell;

/// Upper bound on the up-front body allocation; a client-supplied `Content-Length` must not size it.
const MAX_INITIAL_BODY_CAPACITY: usize = 64 * 1024;

fn process_asgi_message(message: &Bound<'_, PyAny>, full_body: &mut Vec<u8>) -> PyResult<bool> {
    let typ_item = message.get_item(intern!(message.py(), "type"))?;
    let typ: &str = typ_item.extract()?;

    if typ != "http.request" {
        return Ok(false);
    }

    if let Ok(body_item) = message.get_item(intern!(message.py(), "body")) {
        if let Ok(py_bytes) = body_item.cast::<PyBytes>() {
            full_body.extend_from_slice(py_bytes.as_bytes());
        } else {
            let bytes: Vec<u8> = body_item.extract()?;
            full_body.extend_from_slice(&bytes);
        }
    }

    let more_body = message
        .get_item(intern!(message.py(), "more_body"))
        .ok()
        .and_then(|m| m.extract::<bool>().ok())
        .unwrap_or(false);

    Ok(!more_body)
}

/// The request body that the server read before the endpoint runs.
pub enum ReadBody {
    /// FastAPI reads the body for the body fields, so `stream()` replays it.
    Fields(Bytes),
    /// the body is read ahead only for the `Request`, so its first `stream()` consumes it.
    Ahead(Bytes),
}

/// How far user code read the body, as Starlette tracks it with `_body` and `_stream_consumed`.
enum BodyRead {
    Unread,
    /// `stream()` gave the stream of this Starlette request. Once that stream ended, the body
    /// and a new stream are gone.
    Streaming(Py<PyAny>),
    /// `body()` or FastAPI read the body, so `stream()` replays it.
    Cached,
}

impl BodyRead {
    /// Whether a stream that `stream()` gave read the last message, as Starlette's `_stream_consumed`.
    fn stream_ended(&self, py: Python<'_>) -> PyResult<bool> {
        match self {
            Self::Streaming(request) => request
                .bind(py)
                .getattr(intern!(py, "_stream_consumed"))?
                .is_truthy(),
            Self::Unread | Self::Cached => Ok(false),
        }
    }
}

/// Creates the `Request` of a middleware, which has no path parameters and reads the body
/// through `receive`.
pub fn create_middleware_request<'py>(
    py: Python<'py>,
    input: &RequestInput<'_>,
    receive: Py<PyAny>,
) -> PyResult<Bound<'py, PyRequest>> {
    let scope_headers = Bound::new(py, PyScopeHeaders::new(input.python_headers()))?;
    let scope = http_scope(py, input, scope_headers.as_any())?;
    let conn = PyHTTPConnection::from_scope(scope.into_any().unbind(), receive)
        .with_server(input.server_addr());
    let request = PyRequest {
        send: py.None(),
        body_cache: Arc::new(OnceCell::new()),
        body_read: BodyRead::Unread,
        raw_headers: Some(scope_headers.unbind()),
        form: None,
    };
    Bound::new(py, PyClassInitializer::from(conn).add_subclass(request))
}

pub fn create_py_request(
    py: Python<'_>,
    input: &RequestInput<'_>,
    body: Option<ReadBody>,
) -> PyResult<Py<PyAny>> {
    let scope_headers = Bound::new(py, PyScopeHeaders::new(input.python_headers()))?;
    let scope = http_scope(py, input, scope_headers.as_any())?;

    scope.set_item(intern!(py, "path_params"), path_params(py, input)?)?;

    let bound_req = PyRequest::create_bound(
        py,
        scope.into_any().unbind(),
        Some(scope_headers.unbind()),
        body,
        input.server_addr(),
    )?;
    Ok(bound_req.into_any().unbind())
}

pub fn create_stub_request(py: Python<'_>) -> PyResult<Py<PyAny>> {
    let scope = PyDict::new(py);
    scope.set_item(intern!(py, "type"), intern!(py, "http"))?;
    scope.set_item(intern!(py, "headers"), PyList::empty(py))?;
    let bound_req = PyRequest::create_bound(py, scope.into_any().unbind(), None, None, None)?;
    Ok(bound_req.into_any().unbind())
}

/// The Starlette `Headers` of `headers`, made once per connection.
fn starlette_headers(
    py: Python<'_>,
    conn: &PyHTTPConnection,
    headers: &HeaderMap,
) -> PyResult<Py<PyAny>> {
    conn.cached_headers(py, || {
        let raw_list = PyList::empty(py);
        for (key, value) in headers {
            raw_list.append((
                PyBytes::new(py, key.as_str().as_bytes()),
                PyBytes::new(py, value.as_bytes()),
            ))?;
        }
        let kwargs = PyDict::new(py);
        kwargs.set_item(intern!(py, "raw"), &raw_list)?;
        STARLETTE_HEADERS.get(py)?.call((), Some(&kwargs))
    })
}

/// A base class for incoming HTTP connections, that is used to provide
/// any functionality that is common to both `Request` and `WebSocket`.
#[pyclass(
    extends = PyHTTPConnection,
    subclass,
    name = "Request",
    module = "fastrapi.request",
    skip_from_py_object
)]
pub struct PyRequest {
    #[pyo3(get, set, name = "_send")]
    pub send: Py<PyAny>,
    pub(crate) body_cache: Arc<OnceCell<Bytes>>,
    body_read: BodyRead,
    /// the `headers` of the scope that the server made.
    raw_headers: Option<Py<PyScopeHeaders>>,
    /// Starlette's `_form`: the form that `form()` parsed, which later calls return.
    #[pyo3(get, set, name = "_form")]
    form: Option<Py<PyAny>>,
}

impl PyRequest {
    /// The form of a body that the server already read, parsed at once with the default limits.
    pub fn read_form<'py>(self_: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        let py = self_.py();
        let raw = self_.borrow().body_cache.get().cloned().unwrap_or_default();
        let content_type = self_.as_super().borrow().content_type(py);
        let parsed = parse_form(&content_type, raw, FormLimits::default())
            .now_or_never()
            .ok_or_else(|| PyRuntimeError::new_err("the form parser did not finish"))?
            .map_err(|message| http_exception(py, 400, Some(&message), None))?;
        to_form_data(py, parsed).map(|value| value.into_bound(py))
    }

    pub fn create_bound(
        py: Python<'_>,
        scope: Py<PyAny>,
        headers: Option<Py<PyScopeHeaders>>,
        body: Option<ReadBody>,
        server: Option<SocketAddr>,
    ) -> PyResult<Bound<'_, Self>> {
        let conn = PyHTTPConnection::from_scope(scope, py.None()).with_server(server);
        let (body_read, bytes) = match body {
            Some(ReadBody::Fields(bytes)) => (BodyRead::Cached, Some(bytes)),
            Some(ReadBody::Ahead(bytes)) => (BodyRead::Unread, Some(bytes)),
            None => (BodyRead::Unread, None),
        };
        let req = Self {
            send: py.None(),
            body_cache: Arc::new(OnceCell::new_with(bytes)),
            body_read,
            raw_headers: headers,
            form: None,
        };

        let initializer = PyClassInitializer::from(conn).add_subclass(req);
        Bound::new(py, initializer)
    }
}

fn stream_consumed() -> PyErr {
    PyRuntimeError::new_err("Stream consumed")
}

#[pyclass(frozen, name = "_ReadyAwaitable", module = "fastrapi.requests")]
struct ReadyAwaitable {
    value: Py<PyAny>,
}

#[pymethods]
impl ReadyAwaitable {
    const fn __await__(slf: Bound<'_, Self>) -> Bound<'_, Self> {
        slf
    }

    const fn __iter__(slf: Bound<'_, Self>) -> Bound<'_, Self> {
        slf
    }

    fn __next__(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        py.get_type::<PyStopIteration>()
            .call1((&self.value,))
            .and_then(|stop| Err(PyErr::from_value(stop)))
    }

    #[pyo3(signature = (_value=None))]
    fn send(&self, py: Python<'_>, _value: Option<&Bound<'_, PyAny>>) -> PyResult<Py<PyAny>> {
        self.__next__(py)
    }
}

#[pyclass(frozen, name = "_BodyReceive", module = "fastrapi.requests")]
struct BodyReceive {
    body: Arc<OnceCell<Bytes>>,
    delivered: AtomicBool,
}

#[pymethods]
impl BodyReceive {
    fn __call__<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let message = PyDict::new(py);
        if self.delivered.swap(true, Ordering::AcqRel) {
            message.set_item(intern!(py, "type"), intern!(py, "http.disconnect"))?;
        } else {
            let body = self.body.get().map_or(&b""[..], |body| body);
            message.set_item(intern!(py, "type"), intern!(py, "http.request"))?;
            message.set_item(intern!(py, "body"), PyBytes::new(py, body))?;
            message.set_item(intern!(py, "more_body"), false)?;
        }
        ready(py, message.into_any())
    }
}

fn ready<'py>(py: Python<'py>, value: Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    Ok(Bound::new(
        py,
        ReadyAwaitable {
            value: value.unbind(),
        },
    )?
    .into_any())
}

#[pymethods]
impl PyRequest {
    #[getter]
    fn receive(slf: &Bound<'_, Self>) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        if let Some(receive) = slf.as_super().borrow().asgi_receive(py) {
            return Ok(receive);
        }
        let body = Arc::clone(&slf.borrow().body_cache);
        Py::new(
            py,
            BodyReceive {
                body,
                delivered: AtomicBool::new(false),
            },
        )
        .map(Py::into_any)
    }

    #[new]
    #[pyo3(signature = (scope, receive=None, send=None))]
    fn new(
        py: Python<'_>,
        scope: Py<PyAny>,
        receive: Option<Py<PyAny>>,
        send: Option<Py<PyAny>>,
    ) -> PyResult<PyClassInitializer<Self>> {
        // like Starlette's `assert scope["type"] == "http"`, which raises the same errors as the
        // check of `HTTPConnection` for a scope that is not a request.
        if !scope
            .bind(py)
            .get_item(intern!(py, "type"))?
            .eq(intern!(py, "http"))?
        {
            return Err(PyAssertionError::new_err(()));
        }
        let conn = PyHTTPConnection::new(py, scope, receive)?;
        let req = Self {
            send: send.unwrap_or_else(|| py.None()),
            body_cache: Arc::new(OnceCell::new()),
            body_read: BodyRead::Unread,
            raw_headers: None,
            form: None,
        };
        Ok(PyClassInitializer::from(conn).add_subclass(req))
    }

    #[getter]
    pub fn method<'py>(self_: &Bound<'py, Self>, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self_.as_super().borrow().method(py)
    }

    #[getter]
    pub fn headers(self_: &Bound<'_, Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let conn = self_.as_super().borrow();
        // a `Request` that user code makes from a scope reads the headers of the scope.
        match &self_.borrow().raw_headers {
            Some(headers) => starlette_headers(py, &conn, headers.get().map()),
            None => conn.headers(py),
        }
    }

    #[getter]
    pub fn cookies(self_: &Bound<'_, Self>, py: Python<'_>) -> PyResult<Py<PyDict>> {
        let conn = self_.as_super().borrow();
        let request = self_.borrow();
        let Some(headers) = &request.raw_headers else {
            return conn.cookies(py);
        };
        conn.cached_cookies(py, || {
            cookie_dict(
                py,
                headers
                    .get()
                    .map()
                    .get_all(COOKIE)
                    .iter()
                    .filter_map(|value| value.to_str().ok()),
            )
        })
    }

    /// The body, read once. Like Starlette, it is gone after `stream()` consumed it.
    fn body<'py>(self_: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        let py = self_.py();
        let body_cell = {
            let mut request = self_.borrow_mut();
            if request.body_read.stream_ended(py)? {
                return py_bridge::future_into_py(py, async { Err::<(), _>(stream_consumed()) });
            }
            request.body_read = BodyRead::Cached;
            if let Some(bytes) = request.body_cache.get() {
                return ready(py, PyBytes::new(py, bytes).into_any());
            }
            Arc::clone(&request.body_cache)
        };
        // the base class shares the borrow flag, so the request borrow ends first.
        let Some((receive, content_length)) = self_.as_super().borrow().body_source(py) else {
            return ready(py, PyBytes::new(py, &[]).into_any());
        };
        let locals = py_bridge::get_current_locals(py)?;

        py_bridge::future_into_py_with_locals(py, locals.clone(), async move {
            let body = body_cell
                .get_or_try_init(|| async {
                    let mut full_body = content_length.map_or_else(Vec::new, |len| {
                        Vec::with_capacity(len.min(MAX_INITIAL_BODY_CAPACITY))
                    });

                    loop {
                        let fut = Python::attach(|py| -> PyResult<_> {
                            let awaitable = receive.bind(py).call0()?;
                            py_bridge::into_future_with_locals(&locals, awaitable)
                        })?;

                        let message = fut.await?;

                        let done = Python::attach(|py| {
                            process_asgi_message(message.bind(py), &mut full_body)
                        })?;

                        if done {
                            break;
                        }
                    }
                    Ok::<Bytes, PyErr>(full_body.into())
                })
                .await?;
            Python::attach(|py| Ok(PyBytes::new(py, body).into_any().unbind()))
        })
    }

    fn json<'py>(self_: &Bound<'py, Self>, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let body_awaitable = Self::body(self_)?;
        let locals = py_bridge::get_current_locals(py)?;
        let body_fut = py_bridge::into_future_with_locals(&locals, body_awaitable)?;
        py_bridge::future_into_py_with_locals(py, locals, async move {
            let body_bytes: Py<PyAny> = body_fut.await?;

            Python::attach(|py| Ok(JSON_LOADS.get(py)?.call1((body_bytes,))?.unbind()))
        })
    }

    #[pyo3(
        signature = (*, max_files=1000.0, max_fields=1000.0, max_part_size=1024 * 1024),
        text_signature = "($self, *, max_files=1000, max_fields=1000, max_part_size=1048576)"
    )]
    fn form<'py>(
        self_: &Bound<'py, Self>,
        py: Python<'py>,
        max_files: f64,
        max_fields: f64,
        max_part_size: i64,
    ) -> PyResult<Bound<'py, PyAny>> {
        if let Some(form) = &self_.borrow().form {
            let cached = ready(py, form.bind(py).clone())?;
            return Bound::new(py, PyFormCall::new(cached)).map(Bound::into_any);
        }
        let limits = FormLimits {
            files: max_files,
            fields: max_fields,
            part_size: max_part_size,
        };
        let request = self_.as_unbound().clone_ref(py);
        let body_awaitable = Self::body(self_)?;
        let content_type = self_.as_super().borrow().content_type(py);
        let locals = py_bridge::get_current_locals(py)?;
        let body_fut = py_bridge::into_future_with_locals(&locals, body_awaitable)?;
        let body_cell = self_.borrow().body_cache.clone();

        let parsed = py_bridge::future_into_py_with_locals(py, locals, async move {
            let body_bytes: Py<PyAny> = body_fut.await?;

            let raw: Bytes = body_cell.get().cloned().unwrap_or_else(|| {
                Python::attach(|py| {
                    body_bytes
                        .bind(py)
                        .cast::<PyBytes>()
                        .map_or_default(bytes_body)
                })
            });

            let entries = match parse_form(&content_type, raw, limits).await {
                Ok(entries) => entries,
                Err(message) => {
                    return Python::attach(|py| Err(http_exception(py, 400, Some(&message), None)));
                }
            };
            Python::attach(|py| {
                let form = to_form_data(py, entries)?;
                request.borrow_mut(py).form = Some(form.clone_ref(py));
                Ok(form)
            })
        })?;
        Bound::new(py, PyFormCall::new(parsed)).map(Bound::into_any)
    }

    fn close<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        py_bridge::future_into_py(py, async move { Ok(()) })
    }

    fn is_disconnected<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        py_bridge::future_into_py(py, async move { Ok(false) })
    }

    fn stream<'py>(self_: &Bound<'py, Self>, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let receive = self_.getattr(intern!(py, "receive"))?;
        let send = self_.borrow().send.clone_ref(py);
        let starlette = self_
            .as_super()
            .borrow()
            .starlette_request(py, Some(&receive), &send)?;
        let mut request = self_.borrow_mut();
        if let BodyRead::Cached = request.body_read {
            let body = request.body_cache.get().map_or(&b""[..], |body| body);
            starlette.setattr(intern!(py, "_body"), PyBytes::new(py, body))?;
            return starlette.call_method0(intern!(py, "stream"));
        }
        if request.body_read.stream_ended(py)? {
            starlette.setattr(intern!(py, "_stream_consumed"), true)?;
        }
        // starlette's `stream` is an async generator function, so no body code runs here.
        let stream = starlette.call_method0(intern!(py, "stream"))?;
        request.body_read = BodyRead::Streaming(starlette.unbind());
        Ok(stream)
    }

    fn send_push_promise<'py>(
        self_: &Bound<'py, Self>,
        py: Python<'py>,
        path: &str,
    ) -> PyResult<Bound<'py, PyAny>> {
        let starlette =
            self_
                .as_super()
                .borrow()
                .starlette_request(py, None, &self_.borrow().send)?;
        starlette.call_method1(intern!(py, "send_push_promise"), (path,))
    }
}
