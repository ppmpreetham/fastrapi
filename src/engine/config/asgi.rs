//! The lifespan and the request body of the ASGI app of a `FastrAPI` instance.

use super::AsgiApp;
use crate::engine::server::lifecycle::{EnteredLifespan, run_shutdown_phase, run_startup_phase};
use crate::engine::server::telemetry::Telemetry;
use bytes::Bytes;
use fastrapi_http::asgi::drain_receive;
use fastrapi_runtime::py_bridge::TaskLocals;
use pyo3::prelude::*;

impl AsgiApp {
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
            self.app.as_any(),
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
