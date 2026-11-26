//! The OpenAPI methods of the `FastrAPI` application class.

use crate::engine::config::FastrAPI;
use crate::ffi::compat::py_helpers;
use crate::ffi::decorators::collect_router_routes;
use fastrapi_openapi::spec::{AppDocument, build_openapi_spec};
use fastrapi_pyutil::json::json_value_to_py;
use pyo3::prelude::*;
use pyo3::types::{PyAny, PyList};
use pyo3::{Bound, intern};
use simd_json::OwnedValue;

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

    /// The `/openapi.json` route adds the `root_path` server, but a direct `openapi()` call does not.
    pub(crate) fn openapi_spec(
        &self,
        py: Python<'_>,
        with_root_path_server: bool,
    ) -> PyResult<OwnedValue> {
        let flat = self.router.bind(py).borrow().flatten(py)?;
        let routes = &flat.0;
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
            root_path_in_servers: self.root_path_in_servers && with_root_path_server,
            root_path: &self.root_path,
            openapi_tags: self.openapi_tags.as_ref(),
            openapi_external_docs: self.openapi_external_docs.as_ref(),
            responses: self.responses.as_ref(),
            webhooks: self.webhooks.as_ref(),
            generate_unique_id_function: self.generate_unique_id_function.as_ref(),
            separate_input_output_schemas: self.separate_input_output_schemas,
            routes,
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
    fn openapi(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        if let Some(schema) = self.get_openapi_schema(py) {
            return Ok(schema);
        }
        let spec = self.openapi_spec(py, false)?;
        let schema = json_value_to_py(py, &spec)?.unbind();
        *self.openapi_schema.lock() = Some(schema.clone_ref(py));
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
