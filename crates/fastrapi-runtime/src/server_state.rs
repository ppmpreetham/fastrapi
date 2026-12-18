//! The state of each running server.
//! Every server keeps its event loop, application object, lifespan state, and exception handlers in its own context.
//! A context lives for the rest of the process, so code passes a server around as a plain `EventLoop` reference.

use parking_lot::RwLock;
use pyaio_faq::tokio as pyaio_tokio;
use pyaio_faq::{Bridge, CallFuture};
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::types::PyDict;
use pyo3_async_runtimes::{TaskLocals, tokio as par};
use std::fmt;
use std::sync::{Arc, OnceLock};

use crate::tokio_runtime::PYTHON_RUNTIME;

/// A running server: its context, which is never freed.
pub type EventLoop = &'static ServerContext;

static LAST_STARTED: RwLock<Option<EventLoop>> = RwLock::new(None);

/// The server that started last.
pub(crate) fn last_started() -> Option<EventLoop> {
    *LAST_STARTED.read()
}

/// The asyncio event loop of a server, which the apps mounted in the server share.
struct LoopHandle {
    event_loop: Py<PyAny>,
    /// the locals of the tokio tasks that await Python code on the event loop.
    locals: TaskLocals,
    bridge: Arc<Bridge>,
}

pub struct ServerContext {
    host: &'static LoopHandle,
    app: Py<PyAny>,
    /// The `debug` setting of the app when the server started. Like FastAPI, which reads it
    /// when it builds the middleware stack, a later change does not count.
    debug: bool,
    exception_handlers: OnceLock<Py<PyDict>>,
    lifespan_state: RwLock<Option<Py<PyAny>>>,
    parent: Option<&'static Self>,
}

impl fmt::Debug for ServerContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerContext")
            .field("event_loop", &self.host.event_loop)
            .field("app", &self.app)
            .field("has_parent", &self.parent.is_some())
            .finish_non_exhaustive()
    }
}

impl ServerContext {
    fn leak_new(
        host: &'static LoopHandle,
        app: Py<PyAny>,
        debug: bool,
        parent: Option<&'static Self>,
    ) -> EventLoop {
        Box::leak(Box::new(Self {
            host,
            app,
            debug,
            exception_handlers: OnceLock::new(),
            lifespan_state: RwLock::new(None),
            parent,
        }))
    }

    /// Makes the context of a new server for `app`, which runs its Python tasks on `event_loop`.
    /// The bridges between tokio and asyncio run on the fastrapi runtime from now on, and the
    /// new server runs the Python work that is not part of a request.
    pub fn leak(
        py: Python<'_>,
        event_loop: Py<PyAny>,
        app: Py<PyAny>,
        debug: bool,
    ) -> PyResult<EventLoop> {
        _ = par::init_with_runtime(&PYTHON_RUNTIME);
        _ = pyaio_tokio::init_with_runtime(&PYTHON_RUNTIME);
        let bridge = Bridge::for_loop(py, event_loop.bind(py))?;
        let host = Box::leak(Box::new(LoopHandle {
            locals: TaskLocals::new(event_loop.bind(py).clone()),
            event_loop,
            bridge,
        }));
        let server = Self::leak_new(host, app, debug, None);
        *LAST_STARTED.write() = Some(server);
        Ok(server)
    }

    /// Makes the context of `app` mounted in this server. It uses the same event loop, and
    /// without a lifespan state of its own it sees the state of this server.
    #[must_use]
    pub fn sibling(&'static self, app: Py<PyAny>, debug: bool) -> EventLoop {
        Self::leak_new(self.host, app, debug, Some(self))
    }

    /// The asyncio event loop of the server.
    #[inline]
    #[must_use]
    pub fn bind<'py>(&self, py: Python<'py>) -> &Bound<'py, PyAny> {
        self.host.event_loop.bind(py)
    }

    /// The locals of a tokio task that awaits Python code on the event loop of the server.
    #[inline]
    #[must_use]
    pub const fn locals(&self) -> &TaskLocals {
        &self.host.locals
    }

    /// Runs `awaitable` as a task on the event loop of the server, in `context` when one is given.
    #[inline]
    pub(crate) fn schedule(
        &self,
        context: Option<Py<PyAny>>,
        awaitable: Py<PyAny>,
    ) -> CallFuture<Py<PyAny>> {
        match context {
            Some(context) => self.host.bridge.call_in_shared(
                context,
                move |py| Ok(awaitable.into_bound(py)),
                |obj| Ok(obj.unbind()),
            ),
            None => self.host.bridge.call(
                move |py| Ok(awaitable.into_bound(py)),
                |obj| Ok(obj.unbind()),
            ),
        }
    }

    /// Sets the app of the server as `app` in an ASGI scope.
    pub fn set_scope_app(&self, scope: &Bound<'_, PyDict>) -> PyResult<()> {
        scope.set_item(intern!(scope.py(), "app"), &self.app)
    }

    /// The `debug` setting of the app when the server started.
    pub const fn debug(&self) -> bool {
        self.debug
    }

    pub fn set_exception_handlers(&self, registry: Py<PyDict>) {
        _ = self.exception_handlers.set(registry);
    }

    pub fn exception_handlers(&self) -> Option<&Py<PyDict>> {
        self.exception_handlers.get()
    }

    /// Makes `state` the lifespan state of the server until the returned lifespan is dropped.
    #[must_use]
    pub fn enter_lifespan(&'static self, state: Py<PyAny>) -> EnteredLifespanState {
        *self.lifespan_state.write() = Some(state);
        EnteredLifespanState(self)
    }

    fn exit_lifespan(&self) {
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

/// The lifespan state of a server while its lifespan runs. Dropping it removes the state.
#[derive(Debug)]
pub struct EnteredLifespanState(EventLoop);

impl Drop for EnteredLifespanState {
    fn drop(&mut self) {
        self.0.exit_lifespan();
    }
}
