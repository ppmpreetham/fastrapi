//! The documentation routes of the `FastrAPI` application class.

use super::FastrAPI;
use crate::ffi::helpers::py_helpers;
use pyo3::prelude::*;
use pyo3::types::PyList;
use pyo3::{Bound, intern};

impl FastrAPI {
    /// The built-in documentation routes, made once. When two threads make them at the same
    /// time, both get the routes that were stored first.
    pub(super) fn docs_routes<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyList>> {
        let py = slf.py();
        if let Some(routes) = slf.borrow().docs_routes.get() {
            return Ok(routes.bind(py).clone());
        }
        let routes = Self::new_docs_routes(slf)?.unbind();
        Ok(slf
            .borrow()
            .docs_routes
            .get_or_init(|| routes)
            .bind(py)
            .clone())
    }

    /// New route objects for the documentation paths of the app.
    pub(super) fn new_docs_routes<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyList>> {
        let py = slf.py();
        let app = slf.borrow();
        let paths = &app.docs_paths;
        py_helpers(py)?
            .getattr(intern!(py, "docs_routes"))?
            .call1((
                slf,
                paths.openapi.as_deref(),
                paths.docs.as_deref(),
                paths.oauth2_redirect.as_deref(),
                paths.redoc.as_deref(),
            ))?
            .cast_into::<PyList>()
            .map_err(PyErr::from)
    }
}
