//! The driver for the plan of an async route or a websocket.
//! It awaits coroutine and async generator nodes on the event loop and gives runs of sync nodes to the sync driver.

use super::invoke::{Resolution, ResolvedDependencies, before_first_yield, call_dependency};
use super::node::DependencyNode;
use super::sync_exec::run_sync_nodes;
use super::teardown::{TeardownTask, TeardownTasks, execute_teardowns_async};
use fastrapi_http::request_input::RequestInput;
use fastrapi_runtime::py_bridge;
use fastrapi_runtime::py_bridge::EventLoop;
use pyo3::exceptions::PyStopAsyncIteration;
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::types::{PyAny, PyCFunction};
use tokio::runtime::{Handle, RuntimeFlavor};
use tokio::task::block_in_place;

/// Runs the plan of an async route or a websocket and returns the values the endpoint receives and the teardowns to run.
/// When a node fails, it runs the teardowns collected so far with the error.
pub async fn execute_dependencies(
    event_loop: EventLoop,
    flat_plan: &[DependencyNode],
    request_input: &RequestInput<'_>,
    request: Option<Py<PyAny>>,
) -> PyResult<(ResolvedDependencies, TeardownTasks)> {
    let mut teardowns = TeardownTasks::new();
    match execute_dependencies_inner(
        event_loop,
        flat_plan,
        request_input,
        request,
        &mut teardowns,
    )
    .await
    {
        Ok(results) => Ok((results, teardowns)),
        Err(error) => {
            execute_teardowns_async(event_loop, teardowns, Some(&error)).await;
            Err(error)
        }
    }
}

async fn execute_dependencies_inner(
    event_loop: EventLoop,
    flat_plan: &[DependencyNode],
    request_input: &RequestInput<'_>,
    request: Option<Py<PyAny>>,
    teardown_tasks: &mut TeardownTasks,
) -> PyResult<ResolvedDependencies> {
    let mut resolution = Resolution::new(flat_plan);

    let mut idx = 0;
    while idx < flat_plan.len() {
        let dep = &flat_plan[idx];

        if dep.is_sync_callable() {
            let run_end = idx
                + flat_plan[idx..]
                    .iter()
                    .take_while(|node| node.is_sync_callable())
                    .count();

            let batch = &flat_plan[idx..run_end];
            Python::attach(|py| -> PyResult<()> {
                let mut run = || {
                    run_sync_nodes(
                        py,
                        batch,
                        &mut resolution,
                        request_input,
                        request.as_ref(),
                        teardown_tasks,
                    )
                };
                if batch.iter().any(|node| runs_python_code(py, node)) {
                    offload_sync(run)
                } else {
                    run()
                }
            })?;

            idx = run_end;
            continue;
        }

        if dep.is_async_generator {
            let (generator, first_yield) = Python::attach(|py| -> PyResult<_> {
                let generator = call_dependency(
                    py,
                    dep,
                    &resolution.registry,
                    request_input,
                    request.as_ref(),
                )?;
                let anext_coroutine = generator.call_method0(intern!(py, "__anext__"))?;
                let future = py_bridge::schedule_task(py, event_loop, anext_coroutine)?;
                Ok((generator.unbind(), future))
            })?;

            let outcome = first_yield.await;
            Python::attach(|py| -> PyResult<()> {
                let value = outcome.map_err(|raised| {
                    before_first_yield::<PyStopAsyncIteration>(
                        py,
                        raised,
                        "Async generator dependency exited before yielding",
                    )
                })?;
                teardown_tasks.push(TeardownTask::new(dep, generator, true));
                resolution.register(py, dep, value);
                Ok(())
            })?;
        } else {
            let future = Python::attach(|py| -> PyResult<_> {
                let coroutine = call_dependency(
                    py,
                    dep,
                    &resolution.registry,
                    request_input,
                    request.as_ref(),
                )?;
                py_bridge::schedule_task(py, event_loop, coroutine)
            })?;
            let outcome = future.await;

            Python::attach(|py| -> PyResult<()> {
                resolution.register(py, dep, outcome?);
                Ok(())
            })?;
        }

        idx += 1;
    }

    Ok(resolution.results)
}

/// Whether a sync dependency runs Python code that could block, rather than a native security
/// scheme's `_resolve`.
#[inline]
fn runs_python_code(py: Python<'_>, node: &DependencyNode) -> bool {
    !node.call.bind(py).is_instance_of::<PyCFunction>()
}

/// Runs sync dependency code off the async scheduler, as FastAPI runs a sync dependency of an
/// async endpoint with `run_in_threadpool`: tokio hands this worker's other tasks to another
/// thread while `run` blocks. Outside a multi-thread runtime it runs `run` in place.
#[inline]
pub fn offload_sync<R>(run: impl FnOnce() -> R) -> R {
    match Handle::try_current() {
        Ok(handle) if handle.runtime_flavor() == RuntimeFlavor::MultiThread => block_in_place(run),
        _ => run(),
    }
}
