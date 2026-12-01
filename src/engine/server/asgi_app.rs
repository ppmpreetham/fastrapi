//! The ASGI app of a built app: its router, its lifespan and the request body limit.

use super::lifecycle::{
    EnteredLifespan, PreparedApp, run_shutdown_phase, run_startup_phase,
    stop_background_asyncio_loop,
};
use super::telemetry::Telemetry;
use axum::Router;
use bytes::Bytes;
use fastrapi_http::asgi::drain_receive;
use fastrapi_runtime::py_bridge::TaskLocals;
use pyo3::prelude::*;
use std::sync::OnceLock;

pub(crate) struct AsgiApp {
    app: Py<PyAny>,
    prepared: PreparedApp,
    router: OnceLock<Router>,
}

impl AsgiApp {
    pub(crate) const fn new(app: Py<PyAny>, prepared: PreparedApp) -> Self {
        Self {
            app,
            prepared,
            router: OnceLock::new(),
        }
    }

    /// The router, with telemetry added on the first request when a provider is configured.
    pub(crate) fn router(&self) -> Router {
        self.router
            .get_or_init(|| match self.prepared.telemetry {
                Some(telemetry) => {
                    Python::attach(|py| telemetry.instrument(py, self.prepared.router.clone()))
                }
                None => self.prepared.router.clone(),
            })
            .clone()
    }

    /// Reads the body of an HTTP request from `receive`, or `None` when it is too large.
    #[inline]
    pub(crate) async fn receive_body(
        &self,
        locals: &TaskLocals,
        receive: &Py<PyAny>,
    ) -> PyResult<Option<Bytes>> {
        drain_receive(locals, receive, self.prepared.max_body_size).await
    }

    /// Configures the telemetry, then enters the lifespan or runs the startup handlers.
    pub(crate) fn startup(&self, py: Python<'_>) -> PyResult<Option<EnteredLifespan>> {
        if let Some(telemetry) = self.prepared.telemetry {
            telemetry.configure(py);
        }
        let hooks = &self.prepared.hooks;
        run_startup_phase(
            py,
            &self.app,
            hooks
                .lifespan
                .as_ref()
                .map(|lifespan| lifespan.clone_ref(py)),
            hooks
                .on_startup
                .as_ref()
                .map(|handlers| handlers.clone_ref(py)),
            self.prepared.event_loop,
        )
    }

    /// Exits the lifespan or runs the shutdown handlers.
    pub(crate) fn shutdown(
        &self,
        py: Python<'_>,
        entered: Option<EnteredLifespan>,
    ) -> PyResult<()> {
        run_shutdown_phase(
            py,
            entered,
            self.prepared
                .hooks
                .on_shutdown
                .as_ref()
                .map(|handlers| handlers.clone_ref(py)),
            self.prepared.event_loop,
        )
    }

    /// Sends the telemetry that is still buffered, when the app has telemetry.
    pub(crate) fn flush_telemetry(&self) {
        if self.prepared.telemetry.is_some() {
            Python::attach(Telemetry::flush);
        }
    }
}

/// Stops the background asyncio loop of an app that a reset of the
/// middleware stack (or the drop of the `FastrAPI` instance) discarded, once
/// its last in-flight request has finished.
impl Drop for AsgiApp {
    fn drop(&mut self) {
        let event_loop = self.prepared.event_loop;
        _ = Python::try_attach(|py| stop_background_asyncio_loop(py, event_loop));
    }
}
