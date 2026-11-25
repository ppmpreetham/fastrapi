//! The state of each running server.
//! Every server keeps its event loop, application object, lifespan state, and exception handlers in its own context.

use parking_lot::RwLock;
use pyo3::prelude::*;
use pyo3::types::PyDict;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use crate::py_bridge::{EventLoop, request_loop};

pub struct ServerContext {
    pub(crate) event_loop: Py<PyAny>,
    pub(crate) bridge: Arc<pyaio_faq::Bridge>,
    app: OnceLock<Py<PyAny>>,
    /// The `debug` setting of the app when the server started. Like FastAPI, which reads it
    /// when it builds the middleware stack, a later change does not count.
    debug: AtomicBool,
    exception_handlers: OnceLock<Py<PyDict>>,
    lifespan_state: RwLock<Option<Py<PyAny>>>,
    parent: Option<&'static Self>,
}

impl std::fmt::Debug for ServerContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerContext")
            .field("event_loop", &self.event_loop)
            .field("app", &self.app.get())
            .field("has_parent", &self.parent.is_some())
            .finish_non_exhaustive()
    }
}

impl ServerContext {
    pub(crate) const fn new(
        event_loop: Py<PyAny>,
        bridge: Arc<pyaio_faq::Bridge>,
        parent: Option<&'static Self>,
    ) -> Self {
        Self {
            event_loop,
            bridge,
            app: OnceLock::new(),
            debug: AtomicBool::new(false),
            exception_handlers: OnceLock::new(),
            lifespan_state: RwLock::new(None),
            parent,
        }
    }

    /// Keeps the app of the server and its `debug` setting at this time.
    pub fn set_app(&self, app: Py<PyAny>, debug: bool) {
        _ = self.app.set(app);
        self.debug.store(debug, Ordering::Relaxed);
    }

    pub fn app(&self) -> Option<&Py<PyAny>> {
        self.app.get()
    }

    /// The `debug` setting of the app when the server started.
    pub fn debug(&self) -> bool {
        self.debug.load(Ordering::Relaxed)
    }

    pub fn set_exception_handlers(&self, registry: Py<PyDict>) {
        _ = self.exception_handlers.set(registry);
    }

    pub fn exception_handlers(&self) -> Option<&Py<PyDict>> {
        self.exception_handlers.get()
    }

    pub fn set_lifespan_state(&self, state: Py<PyAny>) {
        *self.lifespan_state.write() = Some(state);
    }

    pub fn clear_lifespan_state(&self) {
        *self.lifespan_state.write() = None;
    }

    /// Returns this server's lifespan state, or the state of the app it is mounted in.
    pub fn lifespan_state(&self, py: Python<'_>) -> Option<Py<PyAny>> {
        self.lifespan_state
            .read()
            .as_ref()
            .map(|state| state.clone_ref(py))
            .or_else(|| self.parent?.lifespan_state(py))
    }
}

static SERVER_LOOP: RwLock<Option<EventLoop>> = RwLock::new(None);

pub fn set_server_loop(event_loop: EventLoop) {
    *SERVER_LOOP.write() = Some(event_loop);
}

pub fn server_loop() -> Option<EventLoop> {
    *SERVER_LOOP.read()
}

pub fn current_server() -> Option<EventLoop> {
    request_loop().or_else(server_loop)
}
