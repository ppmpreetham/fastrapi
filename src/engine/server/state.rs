//! The shared state of an app on the server: its settings and its frozen router.

use crate::engine::exception_dispatch::RoutingErrorHandlers;
use fastrapi_core::router::FrozenRouter;
use fastrapi_routing::route::RouteHandler;
use fastrapi_runtime::server_state::EventLoop;
use pyo3::prelude::*;
use std::sync::OnceLock;

#[expect(
    clippy::struct_excessive_bools,
    reason = "The application state carries several independent server switches"
)]
pub(crate) struct AppState {
    pub(crate) event_loop: EventLoop,
    pub(crate) sync_to_threadpool: bool,
    pub(crate) max_body_size: Option<usize>,
    pub(crate) max_field_size: Option<usize>,
    pub(crate) max_file_size: Option<usize>,
    pub(crate) reject_unknown_multipart_fields: bool,
    pub(crate) root_path: Box<str>,
    /// Where the app is mounted in its parent, which its docs pages add to the schema URL.
    pub(crate) mount_prefix: Box<str>,
    pub(crate) metrics_enabled: bool,
    pub(crate) redirect_slashes: bool,
    pub(crate) app: Py<PyAny>,
    pub(crate) router: OnceLock<&'static FrozenRouter<RouteHandler>>,
    pub(crate) routing_handlers: OnceLock<RoutingErrorHandlers>,
}

impl AppState {
    #[must_use]
    pub(crate) fn leak(self) -> &'static Self {
        Box::leak(Box::new(self))
    }
}
