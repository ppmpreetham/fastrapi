//! FastAPI's `DefaultPlaceholder`: a value that the user did not set, which a later layer
//! can replace.

use pyo3::prelude::*;
use pyo3::types::{PyModule, PyTuple};

#[pyclass(
    name = "DefaultPlaceholder",
    module = "fastrapi.datastructures",
    frozen
)]
pub(crate) struct DefaultPlaceholder {
    #[pyo3(get)]
    value: Py<PyAny>,
}

#[pymethods]
impl DefaultPlaceholder {
    #[new]
    pub(crate) const fn new(value: Py<PyAny>) -> Self {
        Self { value }
    }

    fn __bool__(&self, py: Python<'_>) -> PyResult<bool> {
        self.value.bind(py).is_truthy()
    }

    fn __eq__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<bool> {
        match other.cast::<Self>() {
            Ok(other) => self.value.bind(py).eq(other.get().value.bind(py)),
            Err(_) => Ok(false),
        }
    }
}

#[pyfunction(name = "Default")]
const fn default_placeholder(value: Py<PyAny>) -> DefaultPlaceholder {
    DefaultPlaceholder::new(value)
}

/// Adds the `DefaultPlaceholder` class and the `Default` function to `module`.
pub(crate) fn add_default_names(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_class::<DefaultPlaceholder>()?;
    module.add_function(wrap_pyfunction!(default_placeholder, module)?)
}

/// Adds the names of FastAPI's `datastructures` for unset values to `module`.
pub(crate) fn register_default_placeholder(module: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = module.py();
    add_default_names(module)?;
    module.add("_Unset", DefaultPlaceholder::new(py.None()))?;
    let default_type = py
        .import("typing")?
        .getattr("TypeVar")?
        .call1(("DefaultType",))?;
    module.add("DefaultType", default_type)
}

/// Pass items or `DefaultPlaceholder`s by descending priority.
///
/// The first one to _not_ be a `DefaultPlaceholder` will be returned.
///
/// Otherwise, the first item (a `DefaultPlaceholder`) will be returned.
#[pyfunction]
#[pyo3(signature = (first_item, *extra_items))]
pub(crate) fn get_value_or_default(
    py: Python<'_>,
    first_item: Py<PyAny>,
    extra_items: &Bound<'_, PyTuple>,
) -> Py<PyAny> {
    if !first_item.bind(py).is_instance_of::<DefaultPlaceholder>() {
        return first_item;
    }
    extra_items
        .iter()
        .find(|item| !item.is_instance_of::<DefaultPlaceholder>())
        .map_or(first_item, Bound::unbind)
}
