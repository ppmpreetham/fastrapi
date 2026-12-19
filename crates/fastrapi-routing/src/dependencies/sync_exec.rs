//! The driver for sync nodes.
//! A sync route runs its whole plan with it, and an async route runs each run of sync nodes with it.

use super::invoke::{
    Resolution, ResolvedDependencies, SharedPyObject, before_first_yield, call_dependency,
};
use super::node::DependencyNode;
use super::teardown::{TeardownTask, TeardownTasks};
use fastrapi_http::request::input::RequestInput;
use fastrapi_runtime::py_bridge::{self, IfMissing};
use pyo3::exceptions::PyStopIteration;
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::types::PyAny;

/// Runs the plan of a sync route and returns the values the endpoint receives and the teardowns to run.
/// When a node fails, it returns the error only. It does not run the teardowns collected so far.
#[expect(
    clippy::needless_pass_by_value,
    reason = "the caller gives the request object away, so it is released here as before"
)]
pub fn execute_dependencies_sync(
    py: Python<'_>,
    flat_plan: &[DependencyNode],
    request_input: &RequestInput<'_>,
    request: Option<Py<PyAny>>,
) -> PyResult<(ResolvedDependencies, TeardownTasks)> {
    let mut resolution = Resolution::new(flat_plan);
    let mut teardowns = TeardownTasks::new();
    run_sync_nodes(
        py,
        flat_plan,
        &mut resolution,
        request_input,
        request.as_ref(),
        &mut teardowns,
    )?;
    Ok((resolution.results, teardowns))
}

/// Runs sync nodes in plan order: the whole plan of a sync route, or one run of sync nodes of an async route.
#[inline]
pub(super) fn run_sync_nodes(
    py: Python<'_>,
    nodes: &[DependencyNode],
    resolution: &mut Resolution,
    request_input: &RequestInput<'_>,
    request: Option<&SharedPyObject>,
    teardowns: &mut TeardownTasks,
) -> PyResult<()> {
    for node in nodes {
        let value = execute_sync_node(
            py,
            node,
            &resolution.registry,
            request_input,
            request,
            teardowns,
        )?;
        resolution.register(py, node, value);
    }
    Ok(())
}

/// Runs one sync node in a copy of the request context and keeps the teardown of a generator.
#[inline]
fn execute_sync_node(
    py: Python<'_>,
    dep: &DependencyNode,
    results_registry: &[Option<SharedPyObject>],
    request_input: &RequestInput<'_>,
    request: Option<&SharedPyObject>,
    teardowns: &mut TeardownTasks,
) -> PyResult<SharedPyObject> {
    let _entered = py_bridge::enter_request_copy(py, IfMissing::Create)?;
    let called = call_dependency(py, dep, results_registry, request_input, request)?;
    if !dep.is_generator {
        return Ok(called.unbind());
    }
    let value = called
        .call_method0(intern!(py, "__next__"))
        .map_err(|raised| {
            before_first_yield::<PyStopIteration>(
                py,
                raised,
                "Generator dependency exited before yielding",
            )
        })?;
    teardowns.push(TeardownTask::new(dep, called.unbind(), false));
    Ok(value.unbind())
}
