//! Streaming responses: the factory that wraps a generator endpoint in a response, the item
//! encoding that the stream applies to each yielded item, and the axum body that streams them.

use super::classes::PyStreamingResponse;
use super::model::validate_stream_item;
use super::object::{
    ResponseKind, apply_response_metadata, extract_base_response_data, response_kind,
};
use super::sse::{PyEventSourceResponse, event_chunk, format_sse_event, json_dumps, sse_options};
use crate::background::spawn_response_background_value;
use crate::render::content_type;
use axum::body::Body;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use fastrapi_pyutil::body::{bytes_body, str_body};
use fastrapi_pyutil::json::write_py_json;
use fastrapi_runtime::blocking::run_python;
use fastrapi_runtime::py_bridge;
use fastrapi_runtime::py_bridge::current_server;
use fastrapi_runtime::server_state::EventLoop;
use fastrapi_runtime::tokio_runtime::PYTHON_RUNTIME;
use pyo3::exceptions::{PyRuntimeError, PyStopAsyncIteration, PyStopIteration};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict, PyMemoryView, PyString};
use pyo3::{Bound, intern};
use pyo3_async_runtimes::TaskLocals;
use std::io;
use std::pin::pin;
use tokio::time::timeout;
use tracing::error;

#[derive(Clone, Copy, PartialEq, Eq)]
enum StreamMode {
    Jsonl,
    Sse,
    Raw,
}

#[pyclass(frozen, name = "_StreamFactory", module = "fastrapi.responses")]
pub struct StreamFactory {
    mode: StreamMode,
    adapter: Option<Py<PyAny>>,
    response_class: Option<Py<PyAny>>,
    options: Option<Py<PyDict>>,
    status_code: Option<u16>,
}

#[pyclass(frozen, name = "_StreamItems", module = "fastrapi.responses")]
pub struct StreamItems {
    pub content: Py<PyAny>,
    sse: bool,
    adapter: Option<Py<PyAny>>,
    options: Option<Py<PyDict>>,
}

pub fn stream_factory(
    py: Python<'_>,
    mode: &str,
    item_type: Option<&Bound<'_, PyAny>>,
    response_class: Option<&Bound<'_, PyAny>>,
    options: Option<&Bound<'_, PyDict>>,
    status_code: Option<u16>,
) -> PyResult<Py<PyAny>> {
    let mode = match mode {
        "jsonl" => StreamMode::Jsonl,
        "sse" => StreamMode::Sse,
        _ => StreamMode::Raw,
    };
    let adapter = item_type
        .map(|item_type| {
            py.import(intern!(py, "pydantic"))?
                .getattr(intern!(py, "TypeAdapter"))?
                .call1((item_type,))
                .map(Bound::unbind)
        })
        .transpose()?;
    let options = options
        .map(|options| options.copy().map(Bound::unbind))
        .transpose()?;
    let factory = StreamFactory {
        mode,
        adapter,
        response_class: response_class.map(|class| class.clone().unbind()),
        options,
        status_code,
    };
    Ok(Bound::new(py, factory)?.into_any().unbind())
}

#[pymethods]
impl StreamFactory {
    fn __call__<'py>(
        &self,
        py: Python<'py>,
        generator: Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let response_class = || {
            self.response_class.as_ref().map_or_else(
                || py.get_type::<PyStreamingResponse>().into_any(),
                |class| class.bind(py).clone(),
            )
        };
        if self.mode == StreamMode::Raw {
            return response_class().call1((generator,));
        }
        let items = Bound::new(
            py,
            StreamItems {
                content: generator.unbind(),
                sse: self.mode == StreamMode::Sse,
                adapter: self.adapter.as_ref().map(|adapter| adapter.clone_ref(py)),
                options: self.options.as_ref().map(|options| options.clone_ref(py)),
            },
        )?;
        let kwargs = PyDict::new(py);
        if let Some(status_code) = self.status_code {
            kwargs.set_item(intern!(py, "status_code"), status_code)?;
        }
        if self.mode == StreamMode::Jsonl {
            kwargs.set_item(intern!(py, "media_type"), "application/jsonl")?;
            return py
                .get_type::<PyStreamingResponse>()
                .call((items,), Some(&kwargs));
        }
        let headers = PyDict::new(py);
        headers.set_item("cache-control", "no-cache")?;
        headers.set_item("x-accel-buffering", "no")?;
        kwargs.set_item(intern!(py, "headers"), headers)?;
        response_class().call((items,), Some(&kwargs))
    }
}

impl StreamItems {
    fn dump_json<'py>(
        &self,
        py: Python<'py>,
        adapter: &Bound<'py, PyAny>,
        item: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyBytes>> {
        let kwargs = PyDict::new(py);
        kwargs.set_item(intern!(py, "from_attributes"), true)?;
        let validated =
            match adapter.call_method(intern!(py, "validate_python"), (item,), Some(&kwargs)) {
                Ok(validated) => validated,
                Err(_) => validate_stream_item(py, adapter, item)?,
            };
        adapter
            .call_method(
                intern!(py, "dump_json"),
                (validated,),
                self.options.as_ref().map(|options| options.bind(py)),
            )?
            .cast_into::<PyBytes>()
            .map_err(PyErr::from)
    }

    pub fn encode(&self, py: Python<'_>, item: &Bound<'_, PyAny>, sep: &str) -> PyResult<Bytes> {
        if self.sse {
            if let Some(chunk) = event_chunk(py, item, sep) {
                return chunk;
            }
            let data = match &self.adapter {
                Some(adapter) => {
                    let json = self.dump_json(py, adapter.bind(py), item)?;
                    String::from_utf8_lossy(json.as_bytes()).into_owned()
                }
                None => json_dumps(item)?,
            };
            return Ok(format_sse_event(Some(&data), None, None, None, None, sep));
        }
        let mut line = match &self.adapter {
            Some(adapter) => self
                .dump_json(py, adapter.bind(py), item)?
                .as_bytes()
                .to_vec(),
            None => json_dumps(item)?.into_bytes(),
        };
        line.push(b'\n');
        Ok(Bytes::from(line))
    }
}

#[inline(always)]
fn sse_chunk(py: Python<'_>, value: &Bound<'_, PyAny>, sep: &str) -> PyResult<Bytes> {
    if let Some(chunk) = event_chunk(py, value, sep) {
        return chunk;
    }
    let mut data = Vec::new();
    write_py_json(py, value, &mut data)?;
    Ok(format_sse_event(
        Some(&String::from_utf8_lossy(&data)),
        None,
        None,
        None,
        None,
        sep,
    ))
}

fn stream_chunk(py: Python<'_>, value: &Bound<'_, PyAny>, sse: bool, sep: &str) -> PyResult<Bytes> {
    if sse {
        return sse_chunk(py, value, sep);
    }
    if let Ok(bytes) = value.cast::<PyBytes>() {
        return Ok(bytes_body(bytes));
    }
    // like Starlette, any other chunk is `chunk.encode(...)`, so a bytearray raises.
    if value.is_instance_of::<PyMemoryView>() {
        let bytes = py.get_type::<PyBytes>().call1((value,))?;
        return Ok(bytes_body(bytes.cast::<PyBytes>()?));
    }
    if let Ok(text) = value.cast::<PyString>() {
        return str_body(text);
    }
    let encoded = value.call_method1(intern!(py, "encode"), ("utf-8",))?;
    Ok(bytes_body(encoded.cast::<PyBytes>()?))
}

/// Cleans up a streaming body when it ends or is dropped early by a client disconnect.
/// Like Starlette's `StreamingResponse`, the background task still runs after a disconnect,
/// but not after the stream raised. An unfinished async iterator is `aclose()`d.
struct StreamGuard {
    background: Option<Py<PyAny>>,
    iterator: Option<Py<PyAny>>,
    event_loop: EventLoop,
}

impl Drop for StreamGuard {
    fn drop(&mut self) {
        if let Some(background) = self.background.take() {
            spawn_response_background_value(background);
        }
        let Some(iterator) = self.iterator.take() else {
            return;
        };
        let event_loop = self.event_loop;
        Python::attach(|py| {
            let closing = iterator
                .bind(py)
                .call_method0(intern!(py, "aclose"))
                .and_then(|closing| py_bridge::schedule_task(py, event_loop, closing));
            if let Ok(closing) = closing {
                // An `__anext__` still running makes `aclose()` raise; asyncio's
                // async-generator finalizer closes it once that call finishes.
                PYTHON_RUNTIME.spawn(async move {
                    _ = closing.await;
                });
            }
        });
    }
}

pub fn convert_streaming_response(py: Python, result: &Bound<PyAny>) -> Response {
    let background = result
        .getattr(intern!(py, "background"))
        .ok()
        .filter(|value| !value.is_none())
        .map(Bound::unbind);
    let (content, status_code, headers, media_type, sse, ping, sep) =
        if let Ok(resp_bound) = result.cast::<PyStreamingResponse>() {
            let resp = resp_bound.borrow();
            let sse = result.is_instance_of::<PyEventSourceResponse>();
            let (ping, sep) = if sse {
                sse_options(result)
            } else {
                (None, "\n".to_owned())
            };
            (
                resp.content.clone_ref(py),
                StatusCode::from_u16(resp.status_code).unwrap_or(StatusCode::OK),
                resp.headers.clone(),
                resp.media_type
                    .as_deref()
                    .map(|media_type| content_type(media_type, &resp.charset).into_owned()),
                sse,
                ping,
                sep,
            )
        } else if matches!(
            response_kind(result),
            ResponseKind::Streaming | ResponseKind::Sse
        ) {
            let data = extract_base_response_data(result, StatusCode::OK);
            let content = data.content.map_or_else(|| py.None(), Bound::unbind);
            let (ping, sep) = sse_options(result);
            (
                content,
                data.status_code,
                data.headers,
                data.media_type
                    .as_deref()
                    .map(|media_type| content_type(media_type, "utf-8").into_owned()),
                response_kind(result) == ResponseKind::Sse,
                ping,
                sep,
            )
        } else {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        };

    let Some(request_loop) = current_server() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let ping_chunk = sse.then(|| format_sse_event(None, None, None, None, Some("ping"), &sep));

    let (content, items) = match content.bind(py).cast::<StreamItems>() {
        Ok(items) => (
            items.get().content.clone_ref(py),
            Some(items.clone().unbind()),
        ),
        Err(_) => (content, None),
    };
    let content = {
        let bound = content.bind(py);
        let is_iterator = bound.hasattr(intern!(py, "__anext__")).unwrap_or(false)
            || bound.hasattr(intern!(py, "__next__")).unwrap_or(false);
        let iterator = if is_iterator {
            None
        } else if bound.hasattr(intern!(py, "__aiter__")).unwrap_or(false) {
            bound.call_method0(intern!(py, "__aiter__")).ok()
        } else {
            bound.try_iter().ok().map(Bound::into_any)
        };
        iterator.map_or_else(|| bound.clone().unbind(), Bound::unbind)
    };
    let is_async = content
        .bind(py)
        .hasattr(intern!(py, "__anext__"))
        .unwrap_or(false);
    let locals = TaskLocals::new(request_loop.bind(py).clone());
    let mut guard = StreamGuard {
        background,
        iterator: is_async.then(|| content.clone_ref(py)),
        event_loop: request_loop,
    };

    let stream = async_stream::stream! {
        loop {
            let next: PyResult<Option<Py<PyAny>>> = if is_async {
                let pending = Python::attach(|py| -> PyResult<Option<_>> {
                    match content.bind(py).call_method0(intern!(py, "__anext__")) {
                        Ok(awaitable) => {
                            py_bridge::into_future_with_locals(&locals, awaitable).map(Some)
                        }
                        Err(error) if error.is_instance_of::<PyStopAsyncIteration>(py) => Ok(None),
                        Err(error) => Err(error),
                    }
                });
                match pending {
                    Ok(Some(future)) => {
                        let awaited = if let Some(period) = ping {
                            let mut future = pin!(future);
                            loop {
                                if let Ok(result) = timeout(period, future.as_mut()).await {
                                    break result;
                                }
                                if let Some(chunk) = ping_chunk.clone() {
                                    yield Ok::<_, io::Error>(chunk);
                                }
                            }
                        } else {
                            future.await
                        };
                        match awaited {
                            Ok(value) => Ok(Some(value)),
                            Err(error) => {
                                if Python::attach(|py| error.is_instance_of::<PyStopAsyncIteration>(py)) {
                                    Ok(None)
                                } else {
                                    Err(error)
                                }
                            }
                        }
                    }
                    Ok(None) => Ok(None),
                    Err(error) => Err(error),
                }
            } else {
                let iterator = Python::attach(|py| content.clone_ref(py));
                match run_python(move |py| -> PyResult<Option<Py<PyAny>>> {
                    match iterator.bind(py).call_method0(intern!(py, "__next__")) {
                        Ok(value) => Ok(Some(value.unbind())),
                        Err(error) if error.is_instance_of::<PyStopIteration>(py) => Ok(None),
                        Err(error) => Err(error),
                    }
                })
                .await
                {
                    Ok(result) => result,
                    Err(join_error) => Err(PyRuntimeError::new_err(join_error.to_string())),
                }
            };
            let chunk = match next {
                Ok(Some(value)) => Python::attach(|py| match &items {
                    Some(items) => items.get().encode(py, value.bind(py), &sep),
                    None => stream_chunk(py, value.bind(py), sse, &sep),
                }),
                Ok(None) => {
                    guard.iterator = None;
                    break;
                }
                Err(error) => Err(error),
            };
            match chunk {
                Ok(bytes) => yield Ok(bytes),
                Err(error) => {
                    error!("StreamingResponse failed");
                    Python::attach(|py| error.print(py));
                    guard.background = None;
                    // the error goes to the ASGI caller, which raises it like Starlette.
                    yield Err(io::Error::other(error));
                    break;
                }
            }
        }
        drop(guard);
    };
    let res = (status_code, Body::from_stream(stream)).into_response();
    let media_type = media_type
        .as_deref()
        .or_else(|| sse.then_some("text/event-stream; charset=utf-8"));
    apply_response_metadata(py, res, headers.as_ref(), media_type)
}
