//! The work for one node that all the drivers share.
//! This module builds the arguments of a dependency call, calls it and keeps its value.

use super::node::{DependencyNode, InjectionType};
use crate::request_data::{Errors, apply_dependency_body, request_param_value};
use crate::security::PySecurityScopes;
use fastrapi_http::request_input::RequestInput;
use fastrapi_pyutil::call::{ArgName, CallArgs};
use pyo3::PyTypeInfo;
use pyo3::exceptions::PyRuntimeError;
use pyo3::prelude::*;
use pyo3::types::PyAny;
use smallvec::{SmallVec, smallvec};

pub(super) type SharedPyObject = Py<PyAny>;

pub type ResolvedDependency = (ArgName, SharedPyObject);
pub type ResolvedDependencies = SmallVec<[ResolvedDependency; 4]>;
pub type ResultRegistry = SmallVec<[Option<SharedPyObject>; 8]>;

/// The values of the nodes that already ran in one request.
pub(super) struct Resolution {
    /// The value of each node, by the index of the node in the plan.
    pub(super) registry: ResultRegistry,
    /// The values the endpoint receives, by parameter name.
    pub(super) results: ResolvedDependencies,
}

impl Resolution {
    #[inline]
    pub(super) fn new(plan: &[DependencyNode]) -> Self {
        Self {
            registry: smallvec![None; plan.len()],
            results: ResolvedDependencies::new(),
        }
    }

    /// Keeps the value of `node` for the nodes that depend on it and for the endpoint parameters it binds.
    #[inline]
    pub(super) fn register(
        &mut self,
        py: Python<'_>,
        node: &DependencyNode,
        value: SharedPyObject,
    ) {
        self.results.extend(
            node.bindings
                .iter()
                .map(|name| (name.clone_ref(py), value.clone_ref(py))),
        );
        self.registry[node.index] = Some(value);
    }
}

/// The arguments of one dependency call, built from its injection plan.
/// Only the exit-stack driver has a `response` to inject.
pub(super) fn dependency_args(
    py: Python<'_>,
    dep: &DependencyNode,
    results_registry: &[Option<SharedPyObject>],
    request_input: &RequestInput<'_>,
    request: Option<&SharedPyObject>,
    response: Option<&SharedPyObject>,
) -> PyResult<CallArgs> {
    let mut final_kwargs = CallArgs::new();
    let mut errors = Errors::new(py);

    for (arg_name, injection_type) in &dep.injection_plan {
        match injection_type {
            InjectionType::Dependency(target_idx) => {
                if let Some(cached_val) = &results_registry[*target_idx] {
                    final_kwargs.set(py, arg_name, cached_val.bind(py))?;
                }
            }
            InjectionType::Parameter(parameter) => {
                if let Some(value) = request_param_value(py, parameter, request_input, &mut errors)?
                {
                    final_kwargs.set(py, arg_name, value)?;
                }
            }
            InjectionType::Body(fields) => {
                apply_dependency_body(py, fields, request_input, &mut final_kwargs, &mut errors)?;
            }
            InjectionType::Request => {
                if let Some(req) = request {
                    final_kwargs.set(py, arg_name, req.bind(py))?;
                }
            }
            InjectionType::SecurityScopes => {
                let py_scopes = Py::new(
                    py,
                    PySecurityScopes {
                        scopes: dep.scopes.clone(),
                    },
                )?;
                final_kwargs.set(py, arg_name, py_scopes)?;
            }
            InjectionType::Response => {
                if let Some(response) = response {
                    final_kwargs.set(py, arg_name, response.bind(py))?;
                }
            }
        }
    }

    errors.check(|| Ok(None))?;
    Ok(final_kwargs)
}

/// Calls a node of a sync or async route, which has no `Response` to inject.
pub(super) fn call_dependency<'py>(
    py: Python<'py>,
    dep: &DependencyNode,
    results_registry: &[Option<SharedPyObject>],
    request_input: &RequestInput<'_>,
    request: Option<&SharedPyObject>,
) -> PyResult<Bound<'py, PyAny>> {
    let func = dep.call.bind(py);
    if dep.injection_plan.is_empty() {
        return func.call0();
    }
    let args = dependency_args(py, dep, results_registry, request_input, request, None)?;
    args.call(func, dep.call_layout.as_deref())
}

/// The error of a generator dependency that stopped before its first `yield`.
/// A generator that returned without a `yield` gives `message`. Any other exception stays as it is.
pub(super) fn before_first_yield<Done: PyTypeInfo>(
    py: Python<'_>,
    raised: PyErr,
    message: &'static str,
) -> PyErr {
    if raised.is_instance_of::<Done>(py) {
        PyRuntimeError::new_err(message)
    } else {
        raised
    }
}
