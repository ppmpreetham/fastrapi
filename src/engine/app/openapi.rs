//! The OpenAPI methods of the `FastrAPI` application class.

use crate::engine::config::FastrAPI;
use crate::ffi::compat::py_helpers;
use crate::ffi::decorators::collect_router_routes;
use fastrapi_openapi::spec::{AppDocument, build_openapi_spec};
use pyo3::prelude::*;
use pyo3::types::{PyAny, PyList};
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

    /// The OpenAPI document of the app. Unlike FastAPI's `/openapi.json` route, it has no
    /// `root_path` server: the route adds it.
    fn openapi_document<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let flat = self.router.bind(py).borrow().flatten(py)?;
        let document = AppDocument {
            openapi_version: &self.openapi_version,
            title: &self.title,
            version: &self.version,
            summary: self.summary.as_deref(),
            description: &self.description,
            terms_of_service: self.terms_of_service.as_deref(),
            contact: self.contact.as_ref(),
            license_info: self.license_info.as_ref(),
            servers: self.servers.as_ref(),
            openapi_tags: self.openapi_tags.as_ref(),
            openapi_external_docs: self.openapi_external_docs.as_ref(),
            responses: self.responses.as_ref(),
            webhooks: self.webhooks.as_ref(),
            generate_unique_id_function: self.generate_unique_id_function.as_ref(),
            separate_input_output_schemas: self.separate_input_output_schemas,
            routes: &flat.0,
        };
        build_openapi_spec(py, &document, collect_router_routes)
    }
}

#[pymethods]
impl FastrAPI {
    /// Generate the OpenAPI schema of the application. This is called by FastAPI
    /// internally.
    ///
    /// The first time it is called it stores the result in the attribute
    /// `app.openapi_schema`, and next times it is called, it just returns that same
    /// result. To avoid the cost of generating the schema every time.
    ///
    /// If you need to modify the generated OpenAPI schema, you could modify it.
    ///
    /// Read more in the
    /// [FastAPI docs for OpenAPI](https://fastapi.tiangolo.com/how-to/extending-openapi/).
    #[pyo3(signature = ())]
    pub(crate) fn openapi(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        // like FastAPI, the schema is made again when it is empty or the routes changed.
        let version = self.router.bind(py).borrow().routes_version(py)?;
        if let Some(schema) = self.get_openapi_schema(py)
            && schema.bind(py).is_truthy()?
            && *self.openapi_routes_version.lock() == Some(version)
        {
            return Ok(schema);
        }
        let schema = self.openapi_document(py)?.unbind();
        *self.openapi_schema.lock() = Some(schema.clone_ref(py));
        *self.openapi_routes_version.lock() = Some(version);
        Ok(schema)
    }

    #[getter]
    fn get_openapi_schema(&self, py: Python<'_>) -> Option<Py<PyAny>> {
        self.openapi_schema
            .lock()
            .as_ref()
            .map(|schema| schema.clone_ref(py))
    }

    #[setter]
    fn set_openapi_schema(&self, schema: Option<Py<PyAny>>) {
        *self.openapi_schema.lock() = schema;
    }
}
