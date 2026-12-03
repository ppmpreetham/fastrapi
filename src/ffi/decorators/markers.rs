//! The dependency markers of the `dependencies` lists of routers and routes.

use fastrapi_routing::dependencies::{
    collect_dependency_markers, listed_dependency_markers, parse_external_dependencies,
};
use fastrapi_routing::params::PathParams;
use pyo3::prelude::*;

/// The markers of several dependency lists in order, read now: FastAPI copies them at registration.
pub(crate) fn chained_markers(
    py: Python<'_>,
    layers: &[Option<&Py<PyAny>>],
) -> PyResult<Vec<Py<PyAny>>> {
    let lists = layers
        .iter()
        .map(|layer| collect_dependency_markers(py, *layer))
        .collect::<PyResult<Vec<_>>>()?;
    Ok(lists.into_iter().flatten().collect())
}

/// The markers of the `dependencies` lists in `layers`, in order, without a check.
pub(crate) fn listed_markers(
    py: Python<'_>,
    layers: &[Option<&Py<PyAny>>],
) -> PyResult<Vec<Py<PyAny>>> {
    let lists = layers
        .iter()
        .map(|layer| listed_dependency_markers(py, *layer))
        .collect::<PyResult<Vec<_>>>()?;
    Ok(lists.into_iter().flatten().collect())
}

pub fn validate_dependencies(py: Python<'_>, dependencies: Option<&Py<PyAny>>) -> PyResult<()> {
    let markers = collect_dependency_markers(py, dependencies)?;
    if !markers.is_empty() {
        parse_external_dependencies(py, &markers, &PathParams::default())?;
    }
    Ok(())
}
