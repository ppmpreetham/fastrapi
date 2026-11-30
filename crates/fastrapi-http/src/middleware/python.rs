//! This module runs middleware that is written in Python.
//! It supports three middleware types: context functions, starlette-style `call_next` functions, and ASGI classes.
//! It also contains the `Headers` class that Python middleware reads.

use super::call_next::run_call_next_stack;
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
use std::sync::Arc;
use tracing::error;

fn context_error(err: &PyErr) -> Response {
    error!("Failed to build middleware context: {}", err);
    plain_server_error()
}

fn build_request_context(
    py: Python<'_>,
    request: &Request,
    event_loop: EventLoop,
) -> PyResult<Py<PyDict>> {
    let ctx = PyDict::new(py);
    let headers = Arc::new(request.headers().clone());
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

    Ok(ctx.unbind())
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
    pub headers: Arc<HeaderMap>,
}

impl PyLazyHeaders {
    fn unique_entries(&self) -> SmallVec<[(&str, &HeaderValue); 16]> {
        let mut out: SmallVec<[(&str, &HeaderValue); 16]> = SmallVec::new();
        for (name, value) in self.headers.iter() {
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

enum Step {
    Continue,
    Respond(Response),
    Await(py_bridge::PyTaskFuture),
}

pub struct PreparedMiddlewares {
    context: Arc<Vec<Arc<PyMiddleware>>>,
    call_next: Arc<Vec<Arc<PyMiddleware>>>,
    sync_prefix: usize,
    sync_to_threadpool: bool,
}

impl PreparedMiddlewares {
    #[must_use]
    pub fn new(middlewares: &[Arc<PyMiddleware>], sync_to_threadpool: bool) -> Self {
        let (context, call_next): (Vec<Arc<PyMiddleware>>, Vec<Arc<PyMiddleware>>) = middlewares
            .iter()
            .filter(|mw| mw.kind != PyMiddlewareKind::Asgi)
            .cloned()
            .partition(|mw| mw.kind == PyMiddlewareKind::Context);
        let sync_prefix = context
            .iter()
            .position(|mw| mw.is_async)
            .unwrap_or(context.len());

        Self {
            sync_prefix,
            context: Arc::new(context),
            call_next: Arc::new(call_next),
            sync_to_threadpool,
        }
    }

    fn sync_chain(&self) -> &[Arc<PyMiddleware>] {
        &self.context[..self.sync_prefix]
    }

    fn async_chain(&self) -> &[Arc<PyMiddleware>] {
        &self.context[self.sync_prefix..]
    }
}

pub async fn execute_py_middlewares(
    middlewares: Arc<PreparedMiddlewares>,
    request: Request,
    next: Next,
    event_loop: EventLoop,
) -> Response {
    let (mut ctx, request) = if middlewares.context.is_empty() {
        (None, request)
    } else if middlewares.sync_prefix > 0 && middlewares.sync_to_threadpool {
        let sync_chain = middlewares.clone();
        let outcome = run_python(move |py| {
            let ctx = build_request_context(py, &request, event_loop)
                .map_err(|err| context_error(&err))
                .and_then(|ctx| run_sync_chain(py, sync_chain.sync_chain(), ctx));
            (ctx, request)
        })
        .await;
        match outcome {
            Ok((Ok(ctx), request)) => (Some(ctx), request),
            Ok((Err(resp), _)) => return resp,
            Err(_) => return plain_server_error(),
        }
    } else {
        let outcome = Python::attach(|py| -> Result<Py<PyDict>, Response> {
            let ctx = build_request_context(py, &request, event_loop)
                .map_err(|err| context_error(&err))?;
            run_sync_chain(py, middlewares.sync_chain(), ctx)
        });
        match outcome {
            Ok(ctx) => (Some(ctx), request),
            Err(resp) => return resp,
        }
    };

    let chain = middlewares.async_chain();
    if !chain.is_empty() {
        let Some(current_ctx) = ctx.take() else {
            return plain_server_error();
        };

        let outcome = async move {
            let ctx = current_ctx;
            for mw in chain {
                let step = Python::attach(|py| -> PyResult<Step> {
                    let result = mw.func.bind(py).call1((ctx.bind(py),))?;
                    if result.is_none() {
                        return Ok(Step::Continue);
                    }
                    if mw.is_async {
                        let fut = py_bridge::schedule_task(py, event_loop, result)?;
                        return Ok(Step::Await(fut));
                    }
                    Ok(Step::Respond(convert_auto_response(py, &result)))
                });

                match step {
                    Ok(Step::Continue) => {}
                    Ok(Step::Respond(resp)) => return Err(resp),
                    Ok(Step::Await(fut)) => {
                        let result = fut.await;
                        let responded = Python::attach(|py| match result {
                            Ok(value) => {
                                let bound = value.bind(py);
                                if bound.is_none() {
                                    None
                                } else {
                                    Some(convert_auto_response(py, bound))
                                }
                            }
                            Err(err) => {
                                err.print(py);
                                Some(plain_server_error())
                            }
                        });
                        if let Some(resp) = responded {
                            return Err(resp);
                        }
                    }
                    Err(err) => {
                        Python::attach(|py| err.print(py));
                        return Err(plain_server_error());
                    }
                }
            }
            Ok(())
        }
        .await;

        if let Err(resp) = outcome {
            return resp;
        }
    }

    if !middlewares.call_next.is_empty() {
        return run_call_next_stack(&middlewares.call_next, request, next, event_loop).await;
    }

    next.run(request).await
}

fn run_sync_chain(
    py: Python<'_>,
    chain: &[Arc<PyMiddleware>],
    ctx: Py<PyDict>,
) -> Result<Py<PyDict>, Response> {
    for middleware in chain {
        let middleware_func = middleware.func.bind(py);
        match middleware_func.call1((ctx.bind(py),)) {
            Ok(result) => {
                if !result.is_none() {
                    return Err(convert_auto_response(py, &result));
                }
            }
            Err(err) => {
                err.print(py);
                return Err(plain_server_error());
            }
        }
    }
    Ok(ctx)
}
