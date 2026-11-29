//! The shallow copy of a `FastrAPI` app, as `copy.copy` makes of a FastAPI app.

use crate::engine::config::{AsgiMount, FastrAPI, HostMount};
use parking_lot::Mutex;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::PyDict;
use pyo3::{Bound, intern};
use std::sync::Arc;

/// A new cell that holds the value of `cell`, when `cell` has one.
fn copied_cell<T: Clone>(py: Python<'_>, cell: &PyOnceLock<T>) -> PyOnceLock<T> {
    let copy = PyOnceLock::new();
    if let Some(value) = cell.get(py) {
        _ = copy.set(py, value.clone());
    }
    copy
}

impl FastrAPI {
    /// The fields of a copy that refers to the same objects, like the copy of the instance
    /// `__dict__` that `copy.copy` makes for a FastAPI app.
    fn shallow_copy(&self, py: Python<'_>) -> Self {
        Self {
            debug: self.debug,
            state: self.state.clone_ref(py),
            routes: self.routes.clone(),
            title: self.title.clone(),
            summary: self.summary.clone(),
            description: self.description.clone(),
            version: self.version.clone(),
            openapi_url: self.openapi_url.clone(),
            openapi_tags: self.openapi_tags.clone(),
            servers: self.servers.clone(),
            dependencies: self.dependencies.clone(),
            default_response_class: self.default_response_class.clone_ref(py),
            redirect_slashes: self.redirect_slashes,
            docs_url: self.docs_url.clone(),
            redoc_url: self.redoc_url.clone(),
            scalar_url: self.scalar_url.clone(),
            elements_url: self.elements_url.clone(),
            swagger_ui_oauth2_redirect_url: self.swagger_ui_oauth2_redirect_url.clone(),
            swagger_ui_init_oauth: self.swagger_ui_init_oauth.clone(),
            middleware: self.middleware.clone(),
            user_middleware: self.user_middleware.clone_ref(py),
            dependency_overrides: self.dependency_overrides.clone(),
            exception_handlers: self.exception_handlers.clone(),
            on_startup: self.on_startup.clone(),
            on_shutdown: self.on_shutdown.clone(),
            lifespan: self.lifespan.clone(),
            terms_of_service: self.terms_of_service.clone(),
            contact: self.contact.clone(),
            license_info: self.license_info.clone(),
            root_path: self.root_path.clone(),
            root_path_in_servers: self.root_path_in_servers,
            responses: self.responses.clone(),
            callbacks: self.callbacks.clone(),
            webhooks: self.webhooks.clone(),
            deprecated: self.deprecated,
            include_in_schema: self.include_in_schema,
            swagger_ui_parameters: self.swagger_ui_parameters.clone(),
            generate_unique_id_function: self.generate_unique_id_function.clone(),
            separate_input_output_schemas: self.separate_input_output_schemas,
            openapi_external_docs: self.openapi_external_docs.clone(),
            sync_to_threadpool: self.sync_to_threadpool,
            max_body_size: self.max_body_size,
            max_field_size: self.max_field_size,
            max_file_size: self.max_file_size,
            reject_unknown_multipart_fields: self.reject_unknown_multipart_fields,
            trace_requests: self.trace_requests,
            catch_panics: self.catch_panics,
            request_timeout: self.request_timeout,
            request_id_header: self.request_id_header.clone(),
            powered_by_header: self.powered_by_header.clone(),
            openapi_version: self.openapi_version.clone(),
            telemetry: self.telemetry.clone_ref(py),
            router: self.router.clone_ref(py),
            static_mounts: self.static_mounts.clone(),
            frontend_mounts: self.frontend_mounts.clone(),
            app_mounts: self.app_mounts.clone(),
            asgi_mounts: self
                .asgi_mounts
                .iter()
                .map(|mount| AsgiMount {
                    path: mount.path.clone(),
                    app: Arc::clone(&mount.app),
                    name: mount.name.clone(),
                })
                .collect(),
            host_mounts: self
                .host_mounts
                .iter()
                .map(|mount| HostMount {
                    host: mount.host.clone(),
                    app: mount.app.clone_ref(py),
                    name: mount.name.clone(),
                })
                .collect(),
            prometheus_config: self.prometheus_config.clone(),
            middlewares: self.middlewares.clone(),
            openapi_schema: Mutex::new(self.openapi_schema.lock().clone()),
            openapi_routes_version: Mutex::new(*self.openapi_routes_version.lock()),
            asgi: Arc::new(copied_cell(py, &self.asgi)),
            stack_override: self.stack_override.clone(),
            docs_routes: copied_cell(py, &self.docs_routes),
            routes_before_docs: self.routes_before_docs,
            setup_docs_routes: Arc::clone(&self.setup_docs_routes),
            docs_paths: self.docs_paths.clone(),
        }
    }
}

#[pymethods]
impl FastrAPI {
    /// Like `copy.copy` of a FastAPI app, the copy shares the router, the state and the other
    /// objects, and setting an attribute on one does not change the other.
    /// Like `copy.copy`, the copy has the class of the app and `__init__` does not run.
    fn __copy__<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, Self>> {
        let py = slf.py();
        // the copy shares the documentation routes, as it shares the router in FastAPI.
        Self::docs_routes(slf)?;
        let class = slf.get_type();
        let copy = class
            .call_method1(intern!(py, "__new__"), (&class,))?
            .cast_into::<Self>()?;
        *copy.borrow_mut() = slf.borrow().shallow_copy(py);
        let attributes = intern!(py, "__dict__");
        copy.getattr(attributes)?
            .cast_into::<PyDict>()?
            .update(slf.getattr(attributes)?.cast::<PyDict>()?.as_mapping())?;
        Ok(copy)
    }
}
