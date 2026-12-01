//! The documentation routes of the `FastrAPI` application class.

use crate::engine::config::FastrAPI;
use crate::ffi::compat::py_helpers;
use pyo3::prelude::*;
use pyo3::types::PyList;
use pyo3::{Bound, intern};

impl FastrAPI {
    /// The built-in documentation routes, made once.
    pub(super) fn docs_routes<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyList>> {
        let py = slf.py();
        let docs = slf
            .borrow()
            .docs_routes
            .get_or_try_init(py, || Self::new_docs_routes(slf).map(Bound::unbind))?
            .bind(py)
            .clone();
        Ok(docs)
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
