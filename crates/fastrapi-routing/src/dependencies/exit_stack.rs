//! The driver for routes that need a managed Python context, for example with dependency overrides.
//! It enters generator dependencies as context managers on an `AsyncExitStack` for each scope, as FastAPI does.
//! The caller closes the stacks, so this driver has no teardown tasks.

use super::invoke::{Resolution, ResolvedDependencies, dependency_args};
use super::node::DependencyNode;
use fastrapi_http::request::input::RequestInput;
use fastrapi_pyutil::cached_py_import;
use fastrapi_pyutil::call::CallArgs;
use fastrapi_runtime::py_bridge::{self, IfMissing};
use fastrapi_runtime::server_state::EventLoop;
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::types::PyAny;

cached_py_import!(ASYNC_EXIT_STACK, "contextlib", "AsyncExitStack");
cached_py_import!(TO_THREAD, "asyncio", "to_thread");
cached_py_import!(PARTIAL, "functools", "partial");

/// The exit stacks of one request, one for each dependency scope. A stack is made when a generator needs it.
#[derive(Default)]
pub struct ExitStacks {
    pub request: Option<Py<PyAny>>,
    pub function: Option<Py<PyAny>>,
}

impl ExitStacks {
    const fn slot(&mut self, node: &DependencyNode) -> &mut Option<Py<PyAny>> {
        if node.function_scope {
            &mut self.function
        } else {
            &mut self.request
        }
    }
}

enum NodeStep {
    Done,
    Pending {
        future: py_bridge::PyTaskFuture,
        exit: Option<Py<PyAny>>,
    },
}

fn exit_stack<'a, 'py>(
    py: Python<'py>,
    slot: &'a mut Option<Py<PyAny>>,
) -> PyResult<&'a Bound<'py, PyAny>> {
    let stack = match slot.take() {
        Some(stack) => stack,
        None => ASYNC_EXIT_STACK.get(py)?.call0()?.unbind(),
    };
    Ok(slot.insert(stack).bind(py))
}

/// Runs the plan in order and returns the values the endpoint receives.
/// When a node fails, the caller closes `stacks` with the error.
pub async fn execute_request_dependencies(
    event_loop: EventLoop,
    plan: &[DependencyNode],
    input: &RequestInput<'_>,
    request: Option<&Py<PyAny>>,
    response: Option<&Py<PyAny>>,
    stacks: &mut ExitStacks,
    sync_to_threadpool: bool,
) -> PyResult<ResolvedDependencies> {
    let mut resolution = Resolution::new(plan);
    for node in plan {
        let step = Python::attach(|py| {
            let args = dependency_args(py, node, &resolution.registry, input, request, response)?;
            start_node(
                py,
                event_loop,
                node,
                &args,
                &mut resolution,
                stacks,
                sync_to_threadpool,
            )
        })?;
        if let NodeStep::Pending { future, exit } = step {
            let value = future.await?;
            Python::attach(|py| -> PyResult<()> {
                if let Some(exit) = exit {
                    exit_stack(py, stacks.slot(node))?
                        .call_method1(intern!(py, "push_async_exit"), (exit,))?;
                }
                resolution.register(py, node, value);
                Ok(())
            })?;
        }
    }
    Ok(resolution.results)
}

/// Starts one node with its arguments. A node that must be awaited returns its future.
fn start_node(
    py: Python<'_>,
    event_loop: EventLoop,
    node: &DependencyNode,
    args: &CallArgs,
    resolution: &mut Resolution,
    stacks: &mut ExitStacks,
    sync_to_threadpool: bool,
) -> PyResult<NodeStep> {
    if node.is_generator || node.is_async_generator {
        return enter_generator(
            py,
            event_loop,
            node,
            args,
            resolution,
            stacks,
            sync_to_threadpool,
        );
    }
    let func = node.call.bind(py);
    let pending = |coroutine| {
        Ok(NodeStep::Pending {
            future: py_bridge::schedule_task(py, event_loop, coroutine)?,
            exit: None,
        })
    };
    if !node.is_async && sync_to_threadpool {
        let call = PARTIAL.get(py)?.call((func,), Some(&args.to_dict(py)?))?;
        return pending(TO_THREAD.get(py)?.call1((call,))?);
    }
    if node.is_async {
        return pending(args.call(func, node.call_layout.as_deref())?);
    }
    let value = {
        let _entered = py_bridge::enter_request_copy(py, IfMissing::Create)?;
        args.call(func, node.call_layout.as_deref())?
    };
    resolution.register(py, node, value.unbind());
    Ok(NodeStep::Done)
}

/// Enters a generator node as a context manager on the exit stack of its scope.
fn enter_generator(
    py: Python<'_>,
    event_loop: EventLoop,
    node: &DependencyNode,
    args: &CallArgs,
    resolution: &mut Resolution,
    stacks: &mut ExitStacks,
    sync_to_threadpool: bool,
) -> PyResult<NodeStep> {
    let manager = node
        .context_factory(py)?
        .call((), Some(&args.to_dict(py)?))?;
    if node.is_generator && sync_to_threadpool {
        let to_thread = TO_THREAD.get(py)?;
        let coroutine = to_thread.call1((manager.getattr(intern!(py, "__enter__"))?,))?;
        let exit = PARTIAL
            .get(py)?
            .call1((to_thread, manager.getattr(intern!(py, "__exit__"))?))?;
        return Ok(NodeStep::Pending {
            future: py_bridge::schedule_task(py, event_loop, coroutine)?,
            exit: Some(exit.unbind()),
        });
    }
    let stack = exit_stack(py, stacks.slot(node))?;
    if node.is_async_generator {
        let entered = stack.call_method1(intern!(py, "enter_async_context"), (manager,))?;
        return Ok(NodeStep::Pending {
            future: py_bridge::schedule_task(py, event_loop, entered)?,
            exit: None,
        });
    }
    let value = {
        let _entered = py_bridge::enter_request_copy(py, IfMissing::Create)?;
        stack.call_method1(intern!(py, "enter_context"), (manager,))?
    };
    resolution.register(py, node, value.unbind());
    Ok(NodeStep::Done)
}
