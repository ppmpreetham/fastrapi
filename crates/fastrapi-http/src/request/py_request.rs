//! This module contains the `Request` Python class, which is compatible with starlette.
//! It gives Python access to the body of a request, its form, and its JSON.

use super::connection::PyHTTPConnection;
use super::input::RequestInput;
use super::scope::{PyScopeHeaders, http_scope, path_params};
use crate::exceptions::http_exception;
use crate::form::parse::{FormLimits, PyFormCall, parse_form, to_form_data};
use axum::http::HeaderMap;
use axum::http::header::COOKIE;
use bytes::Bytes;
use cookie::Cookie;
use fastrapi_pyutil::body::bytes_body;
use fastrapi_pyutil::cached_py_import;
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

cached_py_import!(JSON_MODULE, "json");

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

/// Creates the `Request` of a middleware, which has no path parameters and reads the body
/// through `receive`.
pub fn create_middleware_request<'py>(
    py: Python<'py>,
    input: &RequestInput<'_>,
    receive: Py<PyAny>,
) -> PyResult<Bound<'py, PyRequest>> {
    let headers = Arc::new(input.headers.clone());
    let scope_headers = Bound::new(py, PyScopeHeaders::new(Arc::clone(&headers)))?;
    let scope = http_scope(py, input, scope_headers.as_any())?;
    let conn = PyHTTPConnection::from_scope(scope.into_any().unbind(), receive)
        .with_server(input.server_addr());
    let request = PyRequest {
        send: py.None(),
        body_cache: Arc::new(OnceCell::new()),
        raw_headers: Some(headers),
    };
    Bound::new(py, PyClassInitializer::from(conn).add_subclass(request))
}

pub fn create_py_request(
    py: Python<'_>,
    input: &RequestInput<'_>,
    raw_body: Option<Bytes>,
) -> PyResult<Py<PyAny>> {
    let headers = Arc::new(input.headers.clone());
    let scope_headers = Bound::new(py, PyScopeHeaders::new(Arc::clone(&headers)))?;
    let scope = http_scope(py, input, scope_headers.as_any())?;

    scope.set_item(intern!(py, "path_params"), path_params(py, input)?)?;

    let bound_req = PyRequest::create_bound(
        py,
        scope.into_any().unbind(),
        Some(headers),
        raw_body,
        input.server_addr(),
    )?;
    Ok(bound_req.into_any().unbind())
}

pub fn create_stub_request(py: Python<'_>) -> PyResult<Py<PyAny>> {
    let scope = PyDict::new(py);
    scope.set_item(intern!(py, "type"), intern!(py, "http"))?;
    let bound_req = PyRequest::create_bound(py, scope.into_any().unbind(), None, None, None)?;
    Ok(bound_req.into_any().unbind())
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
#[derive(Clone)]
pub struct PyRequest {
    #[pyo3(get, set)]
    pub send: Py<PyAny>,
    pub(crate) body_cache: Arc<OnceCell<Bytes>>,
    pub(crate) raw_headers: Option<Arc<HeaderMap>>,
}

impl PyRequest {
    pub fn create_bound(
        py: Python<'_>,
        scope: Py<PyAny>,
        headers: Option<Arc<HeaderMap>>,
        raw_body: Option<Bytes>,
        server: Option<SocketAddr>,
    ) -> PyResult<Bound<'_, Self>> {
        let conn = PyHTTPConnection::from_scope(scope, py.None()).with_server(server);
        let req = Self {
            send: py.None(),
            body_cache: Arc::new(OnceCell::new()),
            raw_headers: headers,
        };

        if let Some(bytes) = raw_body {
            _ = req.body_cache.set(bytes);
        }

        let initializer = PyClassInitializer::from(conn).add_subclass(req);
        Bound::new(py, initializer)
    }

    fn starlette_headers<'py>(
        &self,
        py: Python<'py>,
        conn: &PyHTTPConnection,
    ) -> PyResult<Bound<'py, PyAny>> {
        conn.cached_headers(py, || {
            let raw_list = PyList::empty(py);
            if let Some(headers) = &self.raw_headers {
                for (key, value) in headers.iter() {
                    raw_list.append((
                        PyBytes::new(py, key.as_str().as_bytes()),
                        PyBytes::new(py, value.as_bytes()),
                    ))?;
                }
            }
            let kwargs = PyDict::new(py);
            kwargs.set_item(intern!(py, "raw"), &raw_list)?;
            STARLETTE_HEADERS.get(py)?.call((), Some(&kwargs))
        })
    }

    fn read_body<'py>(
        &self,
        py: Python<'py>,
        conn: &PyHTTPConnection,
    ) -> PyResult<Bound<'py, PyAny>> {
        if let Some(bytes) = self.body_cache.get() {
            return ready(py, PyBytes::new(py, bytes).into_any());
        }
        let Some((receive, content_length)) = conn.body_source(py) else {
            return ready(py, PyBytes::new(py, &[]).into_any());
        };
        let body_cell = self.body_cache.clone();
        let locals = py_bridge::get_current_locals(py)?;

        py_bridge::future_into_py_with_locals(py, locals.clone(), async move {
            let body: Bytes = body_cell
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
                .await?
                .clone();
            Python::attach(|py| Ok(PyBytes::new(py, &body).into_any().unbind()))
        })
    }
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
        Err(PyStopIteration::new_err((self.value.clone_ref(py),)))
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
            raw_headers: None,
        };
        Ok(PyClassInitializer::from(conn).add_subclass(req))
    }

    #[getter]
    pub fn method<'py>(self_: &Bound<'py, Self>, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self_.as_super().borrow().method(py)
    }

    #[getter]
    pub fn headers<'py>(self_: &Bound<'_, Self>, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let conn: &Bound<'_, PyHTTPConnection> = self_.as_super();
        self_.borrow().starlette_headers(py, &conn.borrow())
    }

    #[getter]
    pub fn cookies<'py>(self_: &Bound<'py, Self>, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        self_.as_super().borrow().cached_cookies(py, || {
            let dict = PyDict::new(py);
            if let Some(headers) = &self_.borrow().raw_headers {
                for header_value in headers.get_all(COOKIE) {
                    let Ok(raw) = header_value.to_str() else {
                        continue;
                    };
                    for parsed in Cookie::split_parse(raw) {
                        let Ok(cookie) = parsed else { continue };
                        if let (Some(name), Some(value)) = (cookie.name_raw(), cookie.value_raw()) {
                            dict.set_item(name, value)?;
                        }
                    }
                }
            }
            Ok(dict)
        })
    }

    fn body<'py>(self_: &Bound<'py, Self>, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let conn: &Bound<'py, PyHTTPConnection> = self_.as_super();
        let conn_borrow = conn.borrow();
        let req_borrow = self_.borrow();
        req_borrow.read_body(py, &conn_borrow)
    }

    fn json<'py>(self_: &Bound<'py, Self>, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let conn: &Bound<'py, PyHTTPConnection> = self_.as_super();
        let conn_borrow = conn.borrow();
        let req_borrow = self_.borrow();
        let body_awaitable = req_borrow.read_body(py, &conn_borrow)?;
        let locals = py_bridge::get_current_locals(py)?;
        let body_fut = py_bridge::into_future_with_locals(&locals, body_awaitable)?;
        py_bridge::future_into_py_with_locals(py, locals, async move {
            let body_bytes: Py<PyAny> = body_fut.await?;

            Python::attach(|py| {
                let bytes = body_bytes.bind(py);
                let obj = JSON_MODULE
                    .get(py)?
                    .call_method1(intern!(py, "loads"), (bytes,))?;
                Ok(obj.unbind())
            })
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
        max_part_size: usize,
    ) -> PyResult<Bound<'py, PyAny>> {
        let limits = FormLimits {
            files: max_files,
            fields: max_fields,
            part_size: max_part_size,
        };
        let conn: &Bound<'py, PyHTTPConnection> = self_.as_super();
        let conn_borrow = conn.borrow();
        let req_borrow = self_.borrow();
        let body_awaitable = req_borrow.read_body(py, &conn_borrow)?;
        let content_type = conn_borrow.content_type(py);
        let locals = py_bridge::get_current_locals(py)?;
        let body_fut = py_bridge::into_future_with_locals(&locals, body_awaitable)?;
        let body_cell = req_borrow.body_cache.clone();

        let parsed = py_bridge::future_into_py_with_locals(py, locals, async move {
            let body_bytes: Py<PyAny> = body_fut.await?;

            let raw: Bytes = body_cell.get().cloned().unwrap_or_else(|| {
                Python::attach(|py| {
                    body_bytes
                        .bind(py)
                        .cast::<PyBytes>()
                        .map(bytes_body)
                        .unwrap_or_default()
                })
            });

            let entries = match parse_form(&content_type, raw, limits).await {
                Ok(entries) => entries,
                Err(message) => {
                    return Python::attach(|py| Err(http_exception(py, 400, Some(&message), None)));
                }
            };
            Python::attach(|py| to_form_data(py, entries))
        })?;
        Bound::new(py, PyFormCall::new(parsed)).map(Bound::into_any)
    }

    fn form_sync<'py>(self_: &Bound<'py, Self>, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let conn: &Bound<'py, PyHTTPConnection> = self_.as_super();
        let request = self_.borrow();
        let raw = request.body_cache.get().cloned().unwrap_or_default();
        let content_type = conn.borrow().content_type(py);
        let parsed = parse_form(&content_type, raw, FormLimits::default())
            .now_or_never()
            .ok_or_else(|| PyRuntimeError::new_err("the form parser did not finish"))?
            .map_err(|message| http_exception(py, 400, Some(&message), None))?;
        to_form_data(py, parsed).map(|value| value.bind(py).clone())
    }

    fn close<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        py_bridge::future_into_py(py, async move { Ok(()) })
    }

    fn is_disconnected<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        py_bridge::future_into_py(py, async move { Ok(false) })
    }

    fn stream<'py>(self_: &Bound<'py, Self>, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let receive = self_.getattr(intern!(py, "receive"))?;
        let request = self_.borrow();
        let starlette =
            self_
                .as_super()
                .borrow()
                .starlette_request(py, Some(receive), &request.send)?;
        if let Some(body) = request.body_cache.get() {
            starlette.setattr(intern!(py, "_body"), PyBytes::new(py, body.as_ref()))?;
        }
        starlette.call_method0(intern!(py, "stream"))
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

    fn __repr__(self_: &Bound<'_, Self>) -> String {
        let py = self_.py();
        let conn = self_.as_super().borrow();
        let method = conn.scope_text(py, intern!(py, "method"));
        let path = conn.scope_text(py, intern!(py, "path"));
        format!("Request(method={method:?}, path={path:?})")
    }
}
