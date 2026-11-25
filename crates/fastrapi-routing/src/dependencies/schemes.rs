//! The changes that the plan makes to the nodes of security schemes and of the OAuth2 password form.

use super::node::{DependencyNode, InjectionType};
use crate::security::{OAuth2PasswordRequestForm, describe_scheme};
use fastrapi_core::security::SecurityKind;
use fastrapi_pyutil::call::{ArgName, CallLayout};
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::types::{IntoPyDict, PyAny, PyCFunction, PyFunction, PyModule, PyString, PyType};
use std::sync::Arc;

pub(super) fn adapt_security_schemes(py: Python<'_>, nodes: &mut [DependencyNode]) {
    for node in nodes.iter_mut() {
        // a subclass with its own `__init__` declares its own form fields, so it stays a class dependency.
        let is_form_type = node.func.bind(py).cast::<PyType>().is_ok_and(|ty| {
            ty.is_subclass_of::<OAuth2PasswordRequestForm>()
                .unwrap_or(false)
                && !overridden_in_python(ty, intern!(py, "__init__"))
        });
        let is_form = node
            .func
            .bind(py)
            .is_instance_of::<OAuth2PasswordRequestForm>();
        // The instance only stands in for the class: its `__call__` reads the request's form.
        if is_form_type
            && let Ok(instance) = [
                ("grant_type", "password"),
                ("username", ""),
                ("password", ""),
            ]
            .into_py_dict(py)
            .and_then(|blank| node.func.bind(py).call((), Some(&blank)))
        {
            node.func = instance.unbind();
            node.call = node.func.clone_ref(py);
        }
        let native_scheme = describe_scheme(py, node.func.bind(py))
            .is_some_and(|spec| !matches!(spec.kind, SecurityKind::Model { .. }));
        if native_scheme || is_form || is_form_type {
            node.injection_plan = vec![(ArgName::intern(py, "request"), InjectionType::Request)];
            node.needs_request_object = true;
        }
        if native_scheme && let Ok(Some(resolve)) = sync_resolve(node.func.bind(py)) {
            node.call = resolve.unbind();
        }
        node.call_layout = CallLayout::of(node.call.bind(py)).map(Arc::new);
        node.runs_python = !node.call.bind(py).is_instance_of::<PyCFunction>();
    }
}

/// Returns the sync `_resolve` of a security scheme whose awaitable `__call__` is not overridden in Python.
fn sync_resolve<'py>(scheme: &Bound<'py, PyAny>) -> PyResult<Option<Bound<'py, PyAny>>> {
    let py = scheme.py();
    let resolve = scheme.getattr_opt(intern!(py, "_resolve"))?;
    Ok(resolve.filter(|_| !overridden_in_python(&scheme.get_type(), intern!(py, "__call__"))))
}

/// The callable that the Python `solve_dependencies` runs for `call`.
/// It is the choice that the plan makes for a security scheme, so the two cannot differ.
#[pyfunction(name = "_sync_resolve")]
fn resolved_call(call: Bound<'_, PyAny>) -> PyResult<Bound<'_, PyAny>> {
    Ok(sync_resolve(&call)?
        .filter(|resolve| !resolve.is_none())
        .unwrap_or(call))
}

/// Adds the dependency rules that Rust owns to the module of the Python compatibility code.
/// The name is private there, so it is set as an attribute and does not go into `__all__`.
pub fn register_shared_rules(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.setattr(
        intern!(module.py(), "_sync_resolve"),
        wrap_pyfunction!(resolved_call, module)?,
    )
}

/// Returns true when a Python class body replaces the native method `name` of a security class.
fn overridden_in_python(ty: &Bound<'_, PyType>, name: &Bound<'_, PyString>) -> bool {
    ty.getattr(name)
        .is_ok_and(|method| method.is_instance_of::<PyFunction>())
}
