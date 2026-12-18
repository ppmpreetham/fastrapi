//! This module runs middleware that is written in Python.
//! It supports three middleware types: context functions, starlette-style `call_next` functions, and ASGI classes.
//! It also contains the `Headers` class that Python middleware reads.

use super::call_next::run_call_next;
use super::registry::{PyMiddleware, PyMiddlewareKind};
use crate::exceptions::plain_server_error;
use crate::request::input::RequestInput;
use crate::request::scope::{complete_scope, http_scope};
use crate::response::convert::convert_auto_response;
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderValue};
use axum::middleware::Next;
use axum::response::Response;
use fastrapi_runtime::blocking::run_python;
use fastrapi_runtime::py_bridge;
use fastrapi_runtime::server_state::EventLoop;
use pyo3::exceptions::{PyKeyError, PyTypeError};
use pyo3::prelude::*;
use pyo3::types::{PyAny, PyBytes, PyDict, PyIterator, PyList, PyString};
use pyo3::{Bound, intern};
use smallvec::SmallVec;
use std::borrow::Cow;
use std::fmt::Write as _;
use std::str;
use tracing::error;

fn context_error(err: &PyErr) -> Response {
    error!("Failed to build middleware context: {}", err);
    plain_server_error()
}

fn build_request_context<'py>(
    py: Python<'py>,
    request: &Request,
    event_loop: EventLoop,
) -> PyResult<Bound<'py, PyDict>> {
    let ctx = PyDict::new(py);
    // the next layers still need the headers of the request, so Python gets its own.
    let headers = request.headers().clone();
    let headers_obj = Bound::new(py, PyLazyHeaders { headers })?.into_any();
    let input = RequestInput::new(
        request.method(),
        request.uri(),
        request.headers(),
        request.extensions(),
        Some(event_loop),
    );
    let scope = http_scope(py, &input, &headers_obj)?;
    complete_scope(scope.as_any(), input.server_addr())?;

    ctx.set_item(intern!(py, "scope"), scope)?;
    ctx.set_item(intern!(py, "headers"), &headers_obj)?;
    ctx.set_item(intern!(py, "method"), input.method)?;
    ctx.set_item(intern!(py, "path"), input.path)?;

    Ok(ctx)
}

fn header_key_bytes<'a>(key: &'a Bound<'_, PyAny>) -> PyResult<Cow<'a, [u8]>> {
    if let Ok(s) = key.cast::<PyString>() {
        Ok(Cow::Borrowed(s.to_str()?.as_bytes()))
    } else if let Ok(b) = key.cast::<PyBytes>() {
        Ok(Cow::Borrowed(b.as_bytes()))
    } else {
        Err(PyTypeError::new_err("header keys must be str or bytes"))
    }
}

/// An immutable, case-insensitive multidict.
#[pyclass(
    frozen,
    name = "Headers",
    module = "fastrapi.middleware",
    skip_from_py_object
)]
pub struct PyLazyHeaders {
    pub headers: HeaderMap,
}

impl PyLazyHeaders {
    fn unique_entries(&self) -> SmallVec<[(&str, &HeaderValue); 16]> {
        let mut out: SmallVec<[(&str, &HeaderValue); 16]> = SmallVec::new();
        for (name, value) in &self.headers {
            let name = name.as_str();
            let found = match out.last() {
                Some((last, _)) if *last == name => Some(out.len() - 1),
                _ => out.iter().position(|(n, _)| *n == name),
            };
            match found {
                Some(i) => out[i].1 = value,
                None => out.push((name, value)),
            }
        }
        out
    }

    fn last_value(&self, key: &[u8]) -> Option<&[u8]> {
        let key = str::from_utf8(key).ok()?;
        self.headers
            .get_all(key)
            .into_iter()
            .next_back()
            .map(HeaderValue::as_bytes)
    }
}

#[pymethods]
impl PyLazyHeaders {
    fn __len__(&self) -> usize {
        self.unique_entries().len()
    }

    fn __contains__(&self, key: &Bound<'_, PyAny>) -> PyResult<bool> {
        let key = header_key_bytes(key)?;
        Ok(match str::from_utf8(&key) {
            Ok(key) => self.headers.get(key).is_some(),
            Err(_) => false,
        })
    }

    fn __getitem__<'py>(
        &self,
        py: Python<'py>,
        key: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyBytes>> {
        let key = header_key_bytes(key)?;
        self.last_value(&key)
            .map(|v| PyBytes::new(py, v))
            .ok_or_else(|| PyKeyError::new_err(String::from_utf8_lossy(&key).into_owned()))
    }

    fn __iter__<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyIterator>> {
        let names: Vec<Bound<'py, PyBytes>> = self
            .unique_entries()
            .iter()
            .map(|(name, _)| PyBytes::new(py, name.as_bytes()))
            .collect();
        PyList::new(py, names)?.into_any().try_iter()
    }

    fn __repr__(&self) -> String {
        let entries = self.unique_entries();
        let mut out = String::with_capacity(entries.len() * 24);
        out.push_str("Headers({");
        for (i, (name, value)) in entries.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            let _ = write!(
                out,
                "b'{name}': b'{}'",
                String::from_utf8_lossy(value.as_bytes())
            );
        }
        out.push_str("})");
        out
    }

    #[pyo3(signature = (key, default=None))]
    fn get<'py>(
        &self,
        py: Python<'py>,
        key: &Bound<'py, PyAny>,
        default: Option<Bound<'py, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        let key = header_key_bytes(key)?;
        match self.last_value(&key) {
            Some(v) => Ok(PyBytes::new(py, v).into_any().unbind()),
            None => Ok(default.map_or_else(|| py.None(), Bound::unbind)),
        }
    }

    /// D.keys() -> a set-like object providing a view on D's keys
    fn keys<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let names: Vec<Bound<'py, PyBytes>> = self
            .unique_entries()
            .iter()
            .map(|(name, _)| PyBytes::new(py, name.as_bytes()))
            .collect();
        PyList::new(py, names)
    }

    /// D.values() -> an object providing a view on D's values
    fn values<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let values: Vec<Bound<'py, PyBytes>> = self
            .unique_entries()
            .iter()
            .map(|(_, value)| PyBytes::new(py, value.as_bytes()))
            .collect();
        PyList::new(py, values)
    }

    /// D.items() -> a set-like object providing a view on D's items
    fn items<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let items: Vec<(Bound<'py, PyBytes>, Bound<'py, PyBytes>)> = self
            .unique_entries()
            .iter()
            .map(|(name, value)| {
                (
                    PyBytes::new(py, name.as_bytes()),
                    PyBytes::new(py, value.as_bytes()),
                )
            })
            .collect();
        PyList::new(py, items)
    }
}

/// A Python middleware that the `middleware` decorator or `add_middleware` added.
pub struct PythonLayer {
    middleware: PyMiddleware,
    sync_to_threadpool: bool,
}

impl PythonLayer {
    #[must_use]
    pub const fn new(middleware: PyMiddleware, sync_to_threadpool: bool) -> Self {
        Self {
            middleware,
            sync_to_threadpool,
        }
    }
}

/// Runs one Python middleware and, unless it answers the request itself, the layers below it.
pub async fn run_python_layer(
    layer: &'static PythonLayer,
    request: Request,
    next: Next,
    event_loop: EventLoop,
) -> Response {
    let middleware = &layer.middleware;
    if middleware.kind == PyMiddlewareKind::CallNext {
        return run_call_next(middleware, request, next, event_loop).await;
    }
    let (called, request) = if !middleware.is_async && layer.sync_to_threadpool {
        let outcome = run_python(move |py| {
            (
                call_with_context(py, middleware, &request, event_loop),
                request,
            )
        });
        match outcome.await {
            Ok(outcome) => outcome,
            Err(_) => return plain_server_error(),
        }
    } else {
        (
            Python::attach(|py| call_with_context(py, middleware, &request, event_loop)),
            request,
        )
    };
    let response = match called {
        Called::Answered(response) => response,
        Called::Awaiting(future) => {
            let result = future.await;
            Python::attach(|py| answer(py, result.map(|value| value.into_bound(py))))
        }
    };
    match response {
        Some(response) => response,
        None => next.run(request).await,
    }
}

/// How far a context middleware came when it was called.
enum Called {
    /// the middleware ended, with the response when it answers the request itself.
    Answered(Option<Response>),
    Awaiting(py_bridge::PyTaskFuture),
}

/// Calls a context middleware with the context dict of `request`.
fn call_with_context(
    py: Python<'_>,
    middleware: &PyMiddleware,
    request: &Request,
    event_loop: EventLoop,
) -> Called {
    let context = match build_request_context(py, request, event_loop) {
        Ok(context) => context,
        Err(err) => return Called::Answered(Some(context_error(&err))),
    };
    let called = middleware.func.bind(py).call1((context,));
    if !middleware.is_async {
        return Called::Answered(answer(py, called));
    }
    match called {
        Ok(value) if value.is_none() => Called::Answered(None),
        Ok(awaitable) => match py_bridge::schedule_task(py, event_loop, awaitable) {
            Ok(future) => Called::Awaiting(future),
            Err(err) => Called::Answered(answer(py, Err(err))),
        },
        Err(err) => Called::Answered(answer(py, Err(err))),
    }
}

/// The response that the `result` of a context middleware gives; `None` runs the next layer.
fn answer(py: Python<'_>, result: PyResult<Bound<'_, PyAny>>) -> Option<Response> {
    match result {
        Ok(value) if value.is_none() => None,
        Ok(value) => Some(convert_auto_response(py, &value)),
        Err(err) => {
            err.print(py);
            Some(plain_server_error())
        }
    }
}
