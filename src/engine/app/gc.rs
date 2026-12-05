//! The garbage collector support of the `FastrAPI` application class.
//! The app shows the collector the Python objects it refers to, so that reference cycles
//! through the app (for example its documentation routes, which refer to the app) are freed.
//!
//! An object behind an `Arc` is shown only while the app is the one owner of the `Arc`:
//! when a copy of the app or a built server shares it, the collector must not count the
//! one reference of the `Arc` more than once. The ASGI app is not shown: a built server
//! keeps the app for the life of the process, so the collector cannot free it.

use super::FastrAPI;
use pyo3::prelude::*;
use pyo3::{PyTraverseError, PyVisit};
use std::sync::Arc;

impl FastrAPI {
    /// The Python objects that only this app refers to through its fields.
    fn owned_objects(&self) -> impl Iterator<Item = &Py<PyAny>> {
        [
            &self.routes,
            &self.openapi_tags,
            &self.servers,
            &self.dependencies,
            &self.swagger_ui_init_oauth,
            &self.dependency_overrides,
            &self.exception_handlers,
            &self.on_startup,
            &self.on_shutdown,
            &self.lifespan,
            &self.contact,
            &self.license_info,
            &self.responses,
            &self.callbacks,
            &self.webhooks,
            &self.swagger_ui_parameters,
            &self.generate_unique_id_function,
            &self.openapi_external_docs,
            &self.stack_override,
        ]
        .into_iter()
        .flatten()
        .chain([
            &self.state,
            &self.default_response_class,
            self.user_middleware.as_any(),
            self.telemetry.as_any(),
            self.router.as_any(),
        ])
        .chain(self.app_mounts.iter().map(|mount| mount.app.as_any()))
        .chain(self.static_mounts.iter().map(|mount| mount.app.as_any()))
        .chain(self.host_mounts.iter().map(|mount| mount.app.as_any()))
        .chain(self.docs_routes.get().map(Py::as_any))
        .chain(self.native_telemetry.get())
        .chain(
            self.asgi_mounts
                .iter()
                .filter(|mount| Arc::strong_count(&mount.app) == 1)
                .map(|mount| &*mount.app),
        )
    }
}

#[pymethods]
impl FastrAPI {
    #[expect(
        clippy::needless_pass_by_value,
        reason = "pyo3 passes the visitor by value"
    )]
    fn __traverse__(&self, visit: PyVisit<'_>) -> Result<(), PyTraverseError> {
        for object in self.owned_objects() {
            visit.call(object)?;
        }
        // a lock that another thread holds is skipped: the collector then keeps the objects.
        if let Some(schema) = self.openapi_schema.try_lock() {
            visit.call(schema.as_ref())?;
        }
        if Arc::strong_count(&self.setup_docs_routes) == 1
            && let Some(setups) = self.setup_docs_routes.try_lock()
        {
            for (_, routes) in setups.iter() {
                visit.call(routes)?;
            }
        }
        Ok(())
    }

    /// Breaks the reference cycles through the documentation routes and the mounted apps.
    /// The other objects that the app shows the collector can break their cycles themselves.
    fn __clear__(&mut self) {
        self.docs_routes.take();
        self.openapi_schema.get_mut().take();
        self.app_mounts.clear();
        self.host_mounts.clear();
    }
}
