//! The executor that runs Python route handlers for HTTP requests.
//! It prepares the arguments, resolves the dependencies and calls sync or async handlers.
//! It then converts the handler result into an HTTP response.

mod inputs;
mod managed;
mod operation;

pub(crate) use inputs::{RequestHead, build_request_input};
use inputs::{
    dependency_request_input, inject_dependencies, kwargs_or_pending, prepare_kwargs_and_payload,
    request_object,
};
use managed::run_managed_handler;

use super::handler_errors::{
    error_response, python_error_to_response, python_error_to_response_in,
};
use super::pending_validation::{PendingValidation, dependency_failure};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use fastrapi_core::body::BodyPayload;
use fastrapi_core::params::PathParamRange;
use fastrapi_http::request::input::RequestInput;
use fastrapi_http::response::model::ResponseType;
use fastrapi_routing::dependencies::{
    self, TeardownTasks, execute_teardowns_async, execute_teardowns_sync, offload_sync,
    run_teardowns_async, run_teardowns_sync, split_function_scope,
};
use fastrapi_routing::route::{ExecutionMode, RouteHandler};
use fastrapi_runtime::py_bridge::IfMissing;
use fastrapi_runtime::server_state::EventLoop;
use fastrapi_runtime::{blocking, py_bridge};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyString};
use smallvec::SmallVec;

use super::deferred::{Cleanup, finish_request};
use fastrapi_http::exceptions::plain_server_error;
use fastrapi_http::response::convert::convert_response_by_type;
use fastrapi_http::response::convert::is_plain_or_subclass_value;
use fastrapi_http::status::body_allowed;
use fastrapi_pyutil::call::CallArgs;
use fastrapi_pyutil::json::py_json_response_with_dump_options;
use fastrapi_runtime::thread_state;

#[inline(always)]
fn specialized_response_conversion(
    py: Python<'_>,
    result: &Bound<'_, PyAny>,
    handler: &RouteHandler,
    request_input: Option<&RequestInput<'_>>,
    server: EventLoop,
) -> Response {
    let request_headers = request_input.map(|input| input.headers);
    if matches!(handler.response.response_type, ResponseType::PlainText)
        && handler.response.response_model.is_none()
        && handler
            .response
            .default_status
            .is_none_or(|status| body_allowed(status.as_u16()))
        && let Ok(s) = result.cast::<PyString>()
    {
        return match fastrapi_pyutil::body::str_body(s) {
            Ok(body) => (
                handler.response.default_status.unwrap_or(StatusCode::OK),
                [(
                    axum::http::header::CONTENT_TYPE,
                    axum::http::HeaderValue::from_static("text/plain; charset=utf-8"),
                )],
                body,
            )
                .into_response(),
            Err(_) => s.to_string_lossy().into_owned().into_response(),
        };
    }
    match convert_response_by_type(py, result, &handler.response, request_headers) {
        Ok(resp) => resp,
        Err(err) => error_response(py, &err, request_input, server),
    }
}

#[inline(always)]
fn resolve_sync_deps(
    py: Python<'_>,
    handler: &RouteHandler,
    request_input: &RequestInput<'_>,
    request_object: Option<Py<PyAny>>,
    kwargs: &mut CallArgs,
    pending: Option<PendingValidation>,
) -> Result<TeardownTasks, Response> {
    let (dep_results, teardowns) = match dependencies::execute_dependencies_sync(
        py,
        &handler.payload.dependencies,
        request_input,
        request_object,
    ) {
        Ok(resolved) => resolved,
        Err(err) => {
            let err = dependency_failure(py, pending, err);
            return Err(python_error_to_response_in(py, &err, Some(request_input)));
        }
    };
    if let Some(pending) = pending {
        execute_teardowns_sync(py, teardowns, Some(pending.error()));
        return Err(python_error_to_response_in(
            py,
            pending.error(),
            Some(request_input),
        ));
    }

    inject_dependencies(py, kwargs, dep_results).map_err(|_| plain_server_error())?;
    Ok(teardowns)
}

/// Builds the request object when the dependencies need one.
#[inline(always)]
fn dependency_request_object(
    py: Python<'_>,
    needed: bool,
    handler: &RouteHandler,
    kwargs: &CallArgs,
    request_input: &RequestInput<'_>,
    payload: Option<&BodyPayload>,
) -> Result<Option<Py<PyAny>>, Response> {
    if !needed {
        return Ok(None);
    }
    request_object(py, handler, kwargs, request_input, payload)
        .map(Some)
        .map_err(|err| python_error_to_response_in(py, &err, Some(request_input)))
}

/// Calls an async handler and starts the coroutine it returns.
#[inline(always)]
fn call_and_start(
    py: Python<'_>,
    event_loop: EventLoop,
    handler: &RouteHandler,
    request_input: &RequestInput<'_>,
    kwargs: &CallArgs,
) -> Result<HandlerRun, Response> {
    let coroutine = kwargs
        .call(
            handler.execution.func.bind(py),
            handler.execution.call_layout.as_deref(),
        )
        .map_err(|err| python_error_to_response_in(py, &err, Some(request_input)))?;
    start_coroutine(py, event_loop, handler, Some(request_input), coroutine)
}

#[inline(always)]
fn call_handler_and_convert(
    py: Python<'_>,
    handler: &RouteHandler,
    kwargs: Option<&CallArgs>,
    request_input: Option<&RequestInput<'_>>,
    server: EventLoop,
) -> Result<Response, PyErr> {
    let py_func = handler.execution.func.bind(py);
    let result = kwargs.map_or_else(
        || py_func.call0(),
        |kw| kw.call(py_func, handler.execution.call_layout.as_deref()),
    );
    result.map(|res| specialized_response_conversion(py, &res, handler, request_input, server))
}

pub(crate) fn render_no_request_response(
    py: Python<'_>,
    handler: &RouteHandler,
    server: EventLoop,
) -> Response {
    match call_handler_and_convert(py, handler, None, None, server) {
        Ok(res) => res,
        Err(err) => python_error_to_response(py, err, server),
    }
}

pub(crate) fn render_no_request_json_response(
    py: Python<'_>,
    handler: &RouteHandler,
    request_input: &RequestInput<'_>,
    server: EventLoop,
) -> Response {
    let fail = |err: PyErr| error_response(py, &err, Some(request_input), server);
    let result = match handler.execution.func.bind(py).call0() {
        Ok(result) => result,
        Err(err) => return fail(err),
    };

    if !is_plain_or_subclass_value(&result) {
        return match convert_response_by_type(
            py,
            &result,
            &handler.response,
            Some(request_input.headers),
        ) {
            Ok(resp) => resp,
            Err(err) => fail(err),
        };
    }

    py_json_response_with_dump_options(
        py,
        handler.response.default_status.unwrap_or(StatusCode::OK),
        &result,
        handler.response.serialization_hint,
        handler.response.dump_options.as_ref().map(|d| d.bind(py)),
    )
    .unwrap_or_else(fail)
}

pub(crate) type PyTaskFuture = py_bridge::PyTaskFuture;

pub(crate) enum HandlerRun {
    Done(Result<Response, Response>),
    Pending(PyTaskFuture),
}

enum Step<'py> {
    Return(Bound<'py, PyAny>),
    Raise(PyErr),
    Yield,
}

fn step_coroutine<'py>(py: Python<'py>, coroutine: &Bound<'py, PyAny>) -> Step<'py> {
    use pyo3::ffi;
    // SAFETY: the thread is attached (`py`), and `coroutine` is a live object borrowed for the
    // call. `PyIter_Send` sets `out` to a new reference on RETURN and NEXT and leaves an error set
    // on ERROR; RETURN's reference moves into a `Bound`, NEXT's is released at once, and ERROR's
    // error is fetched, so every reference is owned exactly once. `Py_None` is a borrowed
    // immortal object.
    unsafe {
        let mut out: *mut ffi::PyObject = std::ptr::null_mut();
        let status = ffi::PyIter_Send(coroutine.as_ptr(), ffi::Py_None(), &raw mut out);
        match status {
            ffi::PySendResult::PYGEN_RETURN => Step::Return(Bound::from_owned_ptr(py, out)),
            ffi::PySendResult::PYGEN_ERROR => Step::Raise(PyErr::fetch(py)),
            ffi::PySendResult::PYGEN_NEXT => {
                ffi::Py_DECREF(out);
                Step::Yield
            }
        }
    }
}

fn start_coroutine(
    py: Python<'_>,
    event_loop: EventLoop,
    handler: &RouteHandler,
    request_input: Option<&RequestInput<'_>>,
    coroutine: Bound<'_, PyAny>,
) -> Result<HandlerRun, Response> {
    if !handler.execution.inline_async {
        return into_asyncio_future(py, event_loop, coroutine).map(HandlerRun::Pending);
    }
    // like FastAPI, the endpoint and the conversion of its result run in the request context.
    let _entered = match py_bridge::enter_request_copy(py, IfMissing::Create) {
        Ok(entered) => entered,
        Err(err) => return Err(python_error_to_response_in(py, &err, request_input)),
    };
    Ok(HandlerRun::Done(match step_coroutine(py, &coroutine) {
        Step::Return(result) => Ok(specialized_response_conversion(
            py,
            &result,
            handler,
            request_input,
            event_loop,
        )),
        Step::Raise(err) => Err(python_error_to_response_in(py, &err, request_input)),
        Step::Yield => {
            _ = coroutine.call_method0(pyo3::intern!(py, "close"));
            let err =
                pyo3::exceptions::PyRuntimeError::new_err("inline handler suspended unexpectedly");
            Err(python_error_to_response_in(py, &err, request_input))
        }
    }))
}

#[inline(always)]
async fn await_python_future(
    event_loop: EventLoop,
    handler: &RouteHandler,
    request_input: Option<&RequestInput<'_>>,
    future_result: Result<HandlerRun, Response>,
) -> Result<Response, Response> {
    let future = match future_result {
        Ok(HandlerRun::Pending(f)) => f,
        Ok(HandlerRun::Done(r)) => return r,
        Err(r) => return Err(r),
    };

    let result = future.await;
    Python::attach(
        |py| match (result, py_bridge::enter_request_copy(py, IfMissing::Skip)) {
            (Ok(res), Ok(_entered)) => Ok(specialized_response_conversion(
                py,
                res.bind(py),
                handler,
                request_input,
                event_loop,
            )),
            (Err(err), _) | (Ok(_), Err(err)) => {
                Err(python_error_to_response_in(py, &err, request_input))
            }
        },
    )
}

#[inline(always)]
pub(crate) fn schedule_python_coroutine(
    py: Python<'_>,
    event_loop: EventLoop,
    coroutine: Bound<'_, PyAny>,
) -> PyResult<PyTaskFuture> {
    py_bridge::schedule_task(py, event_loop, coroutine)
}
#[inline(always)]
fn into_asyncio_future(
    py: Python<'_>,
    event_loop: EventLoop,
    coroutine: Bound<'_, PyAny>,
) -> Result<PyTaskFuture, Response> {
    schedule_python_coroutine(py, event_loop, coroutine)
        .map_err(|err| python_error_to_response(py, err, event_loop))
}

async fn core_sync_no_args(
    event_loop: EventLoop,
    handler: &'static RouteHandler,
    head: Option<RequestHead>,
    sync_to_threadpool: bool,
) -> Response {
    let run = move |py: Python<'_>| {
        let input = head.as_ref().map(|head| {
            build_request_input(head, &[], &handler.payload.path_param_names, event_loop)
        });
        call_handler_and_convert(py, handler, None, input.as_ref(), event_loop)
            .unwrap_or_else(|err| error_response(py, &err, input.as_ref(), event_loop))
    };
    if !sync_to_threadpool {
        return Python::attach(|py| {
            let _entered = py_bridge::enter_request_copy(py, IfMissing::Create);
            run(py)
        });
    }

    blocking::run_python(run)
        .await
        .unwrap_or_else(|_| plain_server_error())
}

async fn core_async_no_args(
    event_loop: EventLoop,
    handler: &'static RouteHandler,
    head: Option<RequestHead>,
    param_ranges: Option<SmallVec<[PathParamRange; 4]>>,
) -> Response {
    let request_input = head
        .as_ref()
        .zip(param_ranges.as_ref())
        .map(|(head, ranges)| {
            build_request_input(head, ranges, &handler.payload.path_param_names, event_loop)
        });
    let future_res = Python::attach(|py| -> Result<_, Response> {
        let coroutine = handler
            .execution
            .func
            .bind(py)
            .call0()
            .map_err(|err| error_response(py, &err, request_input.as_ref(), event_loop))?;
        start_coroutine(py, event_loop, handler, request_input.as_ref(), coroutine)
    });
    let (Ok(response) | Err(response)) =
        await_python_future(event_loop, handler, request_input.as_ref(), future_res).await;
    response
}

#[inline(always)]
fn run_sync_gil_section(
    py: Python<'_>,
    state: &GilSection<'_, '_, '_>,
) -> Result<(Response, TeardownTasks), Response> {
    let GilSection {
        handler,
        request_input,
        payload,
        needs_request_object,
        server,
    } = *state;

    let (mut kwargs, pending) = kwargs_or_pending(py, handler, request_input, payload)?;
    let req_obj = dependency_request_object(
        py,
        needs_request_object,
        handler,
        &kwargs,
        request_input,
        payload,
    )?;

    let teardowns = resolve_sync_deps(py, handler, request_input, req_obj, &mut kwargs, pending)?;

    let response =
        call_handler_and_convert(py, handler, Some(&kwargs), Some(request_input), server);
    match response {
        Ok(response) => {
            let (function, request) = split_function_scope(teardowns);
            // An exception raised after `yield` fails the request, as FastAPI's exit stack does.
            if let Err(err) = run_teardowns_sync(py, function, None) {
                execute_teardowns_sync(py, request, Some(&err));
                return Err(python_error_to_response_in(py, &err, Some(request_input)));
            }
            Ok((response, request))
        }
        Err(err) => {
            let err = run_teardowns_sync(py, teardowns, Some(&err))
                .err()
                .unwrap_or(err);
            Err(python_error_to_response_in(py, &err, Some(request_input)))
        }
    }
}

struct GilSection<'a, 'b, 'c> {
    handler: &'a RouteHandler,
    request_input: &'b RequestInput<'c>,
    payload: Option<&'a BodyPayload>,
    needs_request_object: bool,
    server: EventLoop,
}

#[inline]
fn overrides_active(py: Python<'_>, handler: &RouteHandler) -> bool {
    handler
        .payload
        .dependency_overrides
        .as_ref()
        .is_some_and(|overrides| {
            overrides
                .bind(py)
                .cast::<PyDict>()
                .map_or(true, |overrides| !overrides.is_empty())
        })
}

async fn core_sync<const NEEDS_REQ: bool>(
    event_loop: EventLoop,
    handler: &'static RouteHandler,
    head: RequestHead,
    param_ranges: SmallVec<[PathParamRange; 4]>,
    payload: Option<BodyPayload>,
    sync_to_threadpool: bool,
) -> Response {
    if !sync_to_threadpool {
        let handled = Python::attach(|py| {
            let _entered = py_bridge::enter_request_copy(py, IfMissing::Create);
            (!overrides_active(py, handler)).then(|| {
                run_sync_route::<NEEDS_REQ>(
                    py,
                    event_loop,
                    handler,
                    &head,
                    &param_ranges,
                    payload.as_ref(),
                )
            })
        });
        return match handled {
            Some(response) => response,
            None => {
                Box::pin(run_managed_handler(
                    event_loop,
                    handler,
                    head,
                    param_ranges,
                    payload,
                    false,
                ))
                .await
            }
        };
    }

    let handled = blocking::run_python(move |py| {
        if overrides_active(py, handler) {
            return Err((head, param_ranges, payload));
        }
        Ok(run_sync_route::<NEEDS_REQ>(
            py,
            event_loop,
            handler,
            &head,
            &param_ranges,
            payload.as_ref(),
        ))
    })
    .await;
    match handled {
        Ok(Ok(response)) => response,
        Ok(Err((head, param_ranges, payload))) => {
            Box::pin(run_managed_handler(
                event_loop,
                handler,
                head,
                param_ranges,
                payload,
                true,
            ))
            .await
        }
        Err(_) => plain_server_error(),
    }
}

fn run_sync_route<const NEEDS_REQ: bool>(
    py: Python<'_>,
    event_loop: EventLoop,
    handler: &RouteHandler,
    head: &RequestHead,
    param_ranges: &[PathParamRange],
    payload: Option<&BodyPayload>,
) -> Response {
    let request_input = dependency_request_input(head, param_ranges, handler, payload, event_loop);
    let section = GilSection {
        handler,
        request_input: &request_input,
        payload,
        needs_request_object: NEEDS_REQ,
        server: event_loop,
    };
    match run_sync_gil_section(py, &section) {
        Ok((response, teardowns)) => {
            let cleanup = (!teardowns.is_empty()).then(|| Cleanup::Sync(teardowns));
            finish_request(event_loop, &request_input, response, cleanup)
        }
        Err(response) => response,
    }
}

async fn core_async_no_deps(
    event_loop: EventLoop,
    handler: &'static RouteHandler,
    head: RequestHead,
    param_ranges: SmallVec<[PathParamRange; 4]>,
    payload: Option<BodyPayload>,
) -> Response {
    let request_input = build_request_input(
        &head,
        &param_ranges,
        &handler.payload.path_param_names,
        event_loop,
    );
    let started = Python::attach(|py| {
        let _entered = py_bridge::enter_request_copy(py, IfMissing::Skip)
            .map_err(|err| python_error_to_response_in(py, &err, Some(&request_input)))?;
        let kwargs = prepare_kwargs_and_payload(py, handler, &request_input, payload.as_ref())?;
        call_and_start(py, event_loop, handler, &request_input, &kwargs)
    });

    match await_python_future(event_loop, handler, Some(&request_input), started).await {
        Ok(response) => finish_request(event_loop, &request_input, response, None),
        Err(err_resp) => err_resp,
    }
}

async fn core_async_sync_deps<const NEEDS_REQ: bool>(
    event_loop: EventLoop,
    handler: &'static RouteHandler,
    head: RequestHead,
    param_ranges: SmallVec<[PathParamRange; 4]>,
    payload: Option<BodyPayload>,
    sync_to_threadpool: bool,
) -> Response {
    let request_input =
        dependency_request_input(&head, &param_ranges, handler, payload.as_ref(), event_loop);
    let setup = Python::attach(|py| -> Option<Result<HandlerRun, Response>> {
        if overrides_active(py, handler) {
            return None;
        }
        let _entered = match py_bridge::enter_request_copy(py, IfMissing::Skip) {
            Ok(entered) => entered,
            Err(err) => {
                return Some(Err(python_error_to_response_in(
                    py,
                    &err,
                    Some(&request_input),
                )));
            }
        };
        let start = || {
            start_async_with_sync_deps::<NEEDS_REQ>(
                py,
                event_loop,
                handler,
                &request_input,
                payload.as_ref(),
            )
        };
        // FastAPI runs a sync dependency of an async endpoint in its threadpool.
        Some(
            if sync_to_threadpool && handler.payload.sync_deps_run_python {
                offload_sync(start)
            } else {
                start()
            },
        )
    });
    let Some(setup) = setup else {
        drop(request_input);
        return Box::pin(run_managed_handler(
            event_loop,
            handler,
            head,
            param_ranges,
            payload,
            sync_to_threadpool,
        ))
        .await;
    };

    match await_python_future(event_loop, handler, Some(&request_input), setup).await {
        Ok(response) => finish_request(event_loop, &request_input, response, None),
        Err(err_resp) => err_resp,
    }
}

fn start_async_with_sync_deps<const NEEDS_REQ: bool>(
    py: Python<'_>,
    event_loop: EventLoop,
    handler: &RouteHandler,
    request_input: &RequestInput<'_>,
    payload: Option<&BodyPayload>,
) -> Result<HandlerRun, Response> {
    let (mut kwargs, pending) = kwargs_or_pending(py, handler, request_input, payload)?;
    let req_obj =
        dependency_request_object(py, NEEDS_REQ, handler, &kwargs, request_input, payload)?;

    resolve_sync_deps(py, handler, request_input, req_obj, &mut kwargs, pending)?;
    call_and_start(py, event_loop, handler, request_input, &kwargs)
}

type AsyncDepsPrep = (Option<Py<PyAny>>, CallArgs, Option<PendingValidation>);

async fn core_async_async_deps<const NEEDS_REQ: bool>(
    event_loop: EventLoop,
    handler: &'static RouteHandler,
    head: RequestHead,
    param_ranges: SmallVec<[PathParamRange; 4]>,
    payload: Option<BodyPayload>,
    sync_to_threadpool: bool,
) -> Response {
    let request_input =
        dependency_request_input(&head, &param_ranges, handler, payload.as_ref(), event_loop);
    let prep = Python::attach(|py| -> Option<Result<AsyncDepsPrep, Response>> {
        if overrides_active(py, handler) {
            return None;
        }
        let _entered = match py_bridge::enter_request_copy(py, IfMissing::Skip) {
            Ok(entered) => entered,
            Err(err) => {
                return Some(Err(python_error_to_response_in(
                    py,
                    &err,
                    Some(&request_input),
                )));
            }
        };
        Some((|| {
            let (kwargs, pending) =
                kwargs_or_pending(py, handler, &request_input, payload.as_ref())?;
            let req_obj = dependency_request_object(
                py,
                NEEDS_REQ,
                handler,
                &kwargs,
                &request_input,
                payload.as_ref(),
            )?;
            Ok((req_obj, kwargs, pending))
        })())
    });

    let (request_object, mut kwargs, pending) = match prep {
        Some(Ok(res)) => res,
        Some(Err(r)) => return r,
        None => {
            drop(request_input);
            return Box::pin(run_managed_handler(
                event_loop,
                handler,
                head,
                param_ranges,
                payload,
                sync_to_threadpool,
            ))
            .await;
        }
    };

    let (dependency_results, teardowns) = match dependencies::execute_dependencies(
        event_loop,
        &handler.payload.dependencies,
        &request_input,
        request_object,
    )
    .await
    {
        Ok(results) => results,
        Err(err) => {
            return Python::attach(|py| {
                let err = dependency_failure(py, pending, err);
                python_error_to_response_in(py, &err, Some(&request_input))
            });
        }
    };
    if let Some(pending) = pending {
        execute_teardowns_async(event_loop, teardowns, Some(pending.error())).await;
        return Python::attach(|py| {
            python_error_to_response_in(py, pending.error(), Some(&request_input))
        });
    }

    let setup = Python::attach(|py| -> Result<_, Response> {
        inject_dependencies(py, &mut kwargs, dependency_results)
            .map_err(|_| plain_server_error())?;
        call_and_start(py, event_loop, handler, &request_input, &kwargs)
    });

    let future_res = match setup {
        Ok(f) => f,
        Err(resp) => return resp,
    };

    match await_python_future(event_loop, handler, Some(&request_input), Ok(future_res)).await {
        Ok(response) => {
            let (function, request) = split_function_scope(teardowns);
            // An exception raised after `yield` fails the request, as FastAPI's exit stack does.
            if let Err(err) = run_teardowns_async(event_loop, function, None).await {
                execute_teardowns_async(event_loop, request, Some(&err)).await;
                return Python::attach(|py| {
                    python_error_to_response_in(py, &err, Some(&request_input))
                });
            }
            let cleanup = (!request.is_empty()).then(|| Cleanup::Async(request, event_loop));
            finish_request(event_loop, &request_input, response, cleanup)
        }
        Err(err_resp) => {
            execute_teardowns_async(event_loop, teardowns, None).await;
            err_resp
        }
    }
}

#[inline]
fn hold_thread_state(handler: &RouteHandler, sync_to_threadpool: bool) {
    let offloaded = sync_to_threadpool
        && matches!(
            handler.execution.execution_mode,
            ExecutionMode::SyncNoArgs
                | ExecutionMode::SyncNoDeps
                | ExecutionMode::SyncDepsNoReq
                | ExecutionMode::SyncDepsReq
        );
    if !offloaded {
        thread_state::hold();
    }
}

pub(crate) async fn run_py_handler(
    event_loop: EventLoop,
    sync_to_threadpool: bool,
    handler: &'static RouteHandler,
    head: RequestHead,
    param_ranges: SmallVec<[PathParamRange; 4]>,
    payload: Option<BodyPayload>,
) -> Response {
    hold_thread_state(handler, sync_to_threadpool);
    match handler.execution.execution_mode {
        ExecutionMode::Managed => {
            run_managed_handler(
                event_loop,
                handler,
                head,
                param_ranges,
                payload,
                sync_to_threadpool,
            )
            .await
        }
        ExecutionMode::SyncNoArgs => {
            core_sync_no_args(event_loop, handler, Some(head), sync_to_threadpool).await
        }
        ExecutionMode::AsyncNoArgs => {
            core_async_no_args(event_loop, handler, Some(head), Some(param_ranges)).await
        }

        ExecutionMode::SyncNoDeps | ExecutionMode::SyncDepsNoReq => {
            core_sync::<false>(
                event_loop,
                handler,
                head,
                param_ranges,
                payload,
                sync_to_threadpool,
            )
            .await
        }
        ExecutionMode::SyncDepsReq => {
            core_sync::<true>(
                event_loop,
                handler,
                head,
                param_ranges,
                payload,
                sync_to_threadpool,
            )
            .await
        }
        ExecutionMode::AsyncNoDeps => {
            core_async_no_deps(event_loop, handler, head, param_ranges, payload).await
        }
        ExecutionMode::AsyncSyncDepsNoReq => {
            core_async_sync_deps::<false>(
                event_loop,
                handler,
                head,
                param_ranges,
                payload,
                sync_to_threadpool,
            )
            .await
        }
        ExecutionMode::AsyncSyncDepsReq => {
            core_async_sync_deps::<true>(
                event_loop,
                handler,
                head,
                param_ranges,
                payload,
                sync_to_threadpool,
            )
            .await
        }
        ExecutionMode::AsyncAsyncDepsNoReq => {
            core_async_async_deps::<false>(
                event_loop,
                handler,
                head,
                param_ranges,
                payload,
                sync_to_threadpool,
            )
            .await
        }
        ExecutionMode::AsyncAsyncDepsReq => {
            core_async_async_deps::<true>(
                event_loop,
                handler,
                head,
                param_ranges,
                payload,
                sync_to_threadpool,
            )
            .await
        }
    }
}

#[inline(always)]
pub(crate) async fn run_py_handler_no_request(
    event_loop: EventLoop,
    sync_to_threadpool: bool,
    handler: &'static RouteHandler,
    head: Option<RequestHead>,
) -> Response {
    hold_thread_state(handler, sync_to_threadpool);
    match handler.execution.execution_mode {
        ExecutionMode::SyncNoArgs => {
            core_sync_no_args(event_loop, handler, head, sync_to_threadpool).await
        }
        ExecutionMode::AsyncNoArgs => core_async_no_args(event_loop, handler, head, None).await,
        _ => plain_server_error(),
    }
}
