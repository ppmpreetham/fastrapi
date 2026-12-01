//! The `APIRouter` Python class and its methods.
//! A router holds HTTP routes, WebSocket routes and included sub-routers.

use crate::ffi::frontend::FrontendMount;
use fastrapi_core::path::join_path;
use fastrapi_pyutil::subclass::NativeSubclass;
use fastrapi_routing::route::{RouteEntry, WebSocketEntry};
use parking_lot::Mutex;
use pyo3::exceptions::{
    PyAssertionError, PyAttributeError, PyDeprecationWarning, PyRuntimeError, PyValueError,
};
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyDict, PyList, PyType};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// `APIRouter` class, used to group *path operations*, for example to structure
/// an app in multiple files. It would then be included in the `FastAPI` app, or
/// in another `APIRouter` (ultimately included in the app).
///
/// Read more about it in the
/// [FastAPI docs for Bigger Applications - Multiple Files](https://fastapi.tiangolo.com/tutorial/bigger-applications/).
///
/// ## Example
///
/// ```python
/// from fastrapi import APIRouter, FastAPI
///
/// app = FastAPI()
/// router = APIRouter()
///
///
/// @router.get("/users/", tags=["users"])
/// async def read_users():
///     return [{"username": "Rick"}, {"username": "Morty"}]
///
///
/// app.include_router(router)
/// ```
#[pyclass(name = "APIRouter", subclass, skip_from_py_object)]
#[derive(Clone)]
pub struct PyAPIRouter {
    #[pyo3(get)]
    pub prefix: String,
    #[pyo3(get)]
    pub tags: Vec<String>,
    #[pyo3(get)]
    pub dependencies: Option<Py<PyAny>>,
    #[pyo3(get)]
    pub responses: Option<Py<PyAny>>,
    #[pyo3(get)]
    pub deprecated: Option<bool>,
    #[pyo3(get)]
    pub include_in_schema: bool,
    pub default_response_class: Option<Py<PyAny>>,
    pub generate_unique_id_function: Option<Py<PyAny>>,
    pub route_class: Option<Py<PyAny>>,

    pub route_entries: Arc<Mutex<Vec<RouteEntry>>>,
    pub websocket_entries: Arc<Mutex<Vec<WebSocketEntry>>>,
    pub sub_routers: Arc<Mutex<Vec<SubRouterMount<Py<Self>>>>>,
    pub frozen: Arc<AtomicBool>,
    pub cached_flat: Arc<Mutex<Option<Arc<(Vec<RouteEntry>, Vec<WebSocketEntry>)>>>>,
    pub startup_handlers: Arc<Mutex<Vec<Py<PyAny>>>>,
    pub shutdown_handlers: Arc<Mutex<Vec<Py<PyAny>>>>,
    pub lifespan: Arc<Mutex<Option<Py<PyAny>>>>,
    #[pyo3(get)]
    pub callbacks: Option<Py<PyAny>>,
    #[pyo3(get)]
    pub redirect_slashes: bool,
    pub default: Option<Py<PyAny>>,
    #[pyo3(get)]
    pub dependency_overrides_provider: Option<Py<PyAny>>,
    #[pyo3(get)]
    pub strict_content_type: Option<bool>,
    pub mounts: Arc<Mutex<Vec<MountedApp>>>,
    pub hosts: Arc<Mutex<Vec<MountedApp>>>,
    pub frontends: Arc<Mutex<Vec<FrontendMount>>>,
    /// FastAPI's routes that are tried after all the others.
    #[pyo3(get, name = "_low_priority_routes")]
    pub low_priority_routes: Py<PyList>,
    pub asgi: Arc<PyOnceLock<Py<PyAny>>>,
}

impl PyAPIRouter {
    /// Whether the router or a router it includes has a route.
    pub(super) fn has_routes(&self) -> bool {
        !self.route_entries.lock().is_empty()
            || !self.websocket_entries.lock().is_empty()
            || !self.sub_routers.lock().is_empty()
    }

    /// The ASGI app that serves this router alone, which `build` makes on the first call.
    pub(crate) fn asgi_app<'py>(
        slf: &Bound<'py, Self>,
        build: impl FnOnce(&Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = slf.py();
        slf.borrow()
            .asgi
            .get_or_try_init(py, || build(slf).map(Bound::unbind))
            .map(|app| app.bind(py).clone())
    }

    /// Sets the provider of the dependency overrides: like FastAPI, the app of the router.
    pub(crate) fn provide_dependency_overrides(&mut self, provider: Py<PyAny>) {
        self.dependency_overrides_provider = Some(provider);
    }

    /// Moves the mounted apps, hosts and frontends of this router into the lists of the app,
    /// with their paths under `prefix`, the full prefix of this router.
    pub(crate) fn drain_mounts(
        &self,
        prefix: &str,
        apps: &mut Vec<MountedApp>,
        hosts: &mut Vec<MountedApp>,
        frontends: &mut Vec<FrontendMount>,
    ) {
        for (path, app, name) in self.mounts.lock().drain(..) {
            let path = if prefix.is_empty() || prefix == "/" {
                path
            } else {
                join_path(prefix, &path)
            };
            apps.push((path, app, name));
        }
        hosts.extend(self.hosts.lock().drain(..));
        for mut frontend in self.frontends.lock().drain(..) {
            frontend.path = join_path(prefix, &frontend.path);
            frontends.push(frontend);
        }
    }

    /// The startup handlers of the app, then the ones of this router and the routers it includes.
    pub(crate) fn startup_handlers_after(
        &self,
        py: Python<'_>,
        app_handlers: Option<&Py<PyAny>>,
    ) -> PyResult<Option<Py<PyAny>>> {
        combined_handlers(py, app_handlers, &self.startup_handlers.lock())
    }

    /// The shutdown handlers of the app, then the ones of this router and the routers it includes.
    pub(crate) fn shutdown_handlers_after(
        &self,
        py: Python<'_>,
        app_handlers: Option<&Py<PyAny>>,
    ) -> PyResult<Option<Py<PyAny>>> {
        combined_handlers(py, app_handlers, &self.shutdown_handlers.lock())
    }

    /// The lifespan that this router merged from the routers it includes, which the app's
    /// lifespan runs around.
    pub(crate) fn nested_lifespan(&self, py: Python<'_>) -> Option<Py<PyAny>> {
        self.lifespan
            .lock()
            .as_ref()
            .map(|lifespan| lifespan.clone_ref(py))
    }

    /// The frozen state, from which the routes of the router can no longer change.
    pub fn mark_frozen(&self) {
        self.frozen.store(true, Ordering::Release);
    }

    pub(crate) fn ensure_mutable(&self) -> PyResult<()> {
        ensure_unfrozen(&self.frozen)
    }
}

static PUBLIC_TYPE: NativeSubclass =
    NativeSubclass::new("starlette.routing", "Router", "fastrapi.routing");

pub(super) fn ensure_valid_prefix(prefix: &str) -> PyResult<()> {
    if !prefix.is_empty() && !prefix.starts_with('/') {
        return Err(PyAssertionError::new_err(
            "A path prefix must start with '/'",
        ));
    }
    if prefix.ends_with('/') {
        return Err(PyAssertionError::new_err(
            "A path prefix must not end with '/', as the routes will start with '/'",
        ));
    }
    Ok(())
}

/// The `APIRouter` class users see, which is also a Starlette `Router`.
/// An app that `mount()` or `host()` attaches: the path or the host, the app and the name.
pub(crate) type MountedApp = (String, Py<PyAny>, Option<String>);

pub(super) type EventHandlers = Arc<Mutex<Vec<Py<PyAny>>>>;

/// The two events of the deprecated `on_event` API.
#[derive(Clone, Copy)]
pub(crate) enum LifespanEvent {
    Startup,
    Shutdown,
}

impl TryFrom<&str> for LifespanEvent {
    type Error = PyErr;

    /// FastAPI asserts that the event type is `startup` or `shutdown`.
    fn try_from(event_type: &str) -> PyResult<Self> {
        match event_type {
            "startup" => Ok(Self::Startup),
            "shutdown" => Ok(Self::Shutdown),
            _ => Err(PyAssertionError::new_err(())),
        }
    }
}

pub(super) fn register_event_handler(
    startup: &EventHandlers,
    shutdown: &EventHandlers,
    event_type: &str,
    func: Py<PyAny>,
) -> PyResult<()> {
    match LifespanEvent::try_from(event_type)? {
        LifespanEvent::Startup => startup,
        LifespanEvent::Shutdown => shutdown,
    }
    .lock()
    .push(func);
    Ok(())
}

/// A host pattern must not start with `/`.
pub(crate) fn ensure_host_pattern(host: &str) -> PyResult<()> {
    if host.starts_with('/') {
        return Err(PyValueError::new_err("Host must not start with '/'"));
    }
    Ok(())
}

pub(crate) fn warn_on_event_deprecated(py: Python<'_>) -> PyResult<()> {
    PyErr::warn(
        py,
        &py.get_type::<PyDeprecationWarning>(),
        c"
        on_event is deprecated, use lifespan event handlers instead.

        Read more about it in the
        [FastAPI docs for Lifespan Events](https://fastapi.tiangolo.com/advanced/events/).
        ",
        1,
    )
}

pub(crate) fn api_router_type(py: Python<'_>) -> PyResult<&Bound<'_, PyType>> {
    PUBLIC_TYPE.get::<PyAPIRouter>(py)
}

/// Creates a public `APIRouter` with the constructor's keyword arguments.
pub(crate) fn new_api_router<'py>(
    py: Python<'py>,
    kwargs: Option<&Bound<'py, PyDict>>,
) -> PyResult<Bound<'py, PyAPIRouter>> {
    Ok(api_router_type(py)?
        .call((), kwargs)?
        .cast_into::<PyAPIRouter>()?)
}

impl Default for PyAPIRouter {
    fn default() -> Self {
        let (dependencies, responses, callbacks, low_priority_routes) = Python::attach(|py| {
            (
                PyList::empty(py).into_any().unbind(),
                PyDict::new(py).into_any().unbind(),
                PyList::empty(py).into_any().unbind(),
                PyList::empty(py).unbind(),
            )
        });
        Self {
            prefix: String::new(),
            tags: Vec::new(),
            responses: Some(responses),
            dependencies: Some(dependencies),
            deprecated: None,
            include_in_schema: true,
            default_response_class: None,
            generate_unique_id_function: None,
            route_class: None,

            route_entries: Arc::new(Mutex::new(Vec::new())),
            websocket_entries: Arc::new(Mutex::new(Vec::new())),
            sub_routers: Arc::new(Mutex::new(Vec::new())),
            frozen: Arc::new(AtomicBool::new(false)),
            cached_flat: Arc::new(Mutex::new(None)),
            startup_handlers: Arc::new(Mutex::new(Vec::new())),
            shutdown_handlers: Arc::new(Mutex::new(Vec::new())),
            lifespan: Arc::new(Mutex::new(None)),
            callbacks: Some(callbacks),
            redirect_slashes: true,
            default: None,
            dependency_overrides_provider: None,
            strict_content_type: None,
            mounts: Arc::new(Mutex::new(Vec::new())),
            hosts: Arc::new(Mutex::new(Vec::new())),
            frontends: Arc::new(Mutex::new(Vec::new())),
            low_priority_routes,
            asgi: Arc::new(PyOnceLock::new()),
        }
    }
}

impl PyAPIRouter {
    /// The router of an `include_router` argument. FastAPI reads `router._contains_router`
    /// first, so a non-router raises `AttributeError`.
    pub(super) fn from_argument<'py>(router: &Bound<'py, PyAny>) -> PyResult<Bound<'py, Self>> {
        router.cast::<Self>().cloned().map_err(|_| {
            PyAttributeError::new_err(format!(
                "'{}' object has no attribute '_contains_router'",
                router
                    .get_type()
                    .name()
                    .map_or_else(|_| "?".into(), |name| name.to_string())
            ))
        })
    }
}

/// A router that another router includes, with the settings of the include. `R` is the
/// included router: the router object, or the node that the flattening of the tree reads.
#[derive(Clone)]
pub struct SubRouterMount<R> {
    pub router: R,
    /// The number of HTTP routes of the parent router when it included this one. Like
    /// Starlette, which matches in order, the routes of the parent before them match first.
    pub routes_before: usize,
    /// The number of WebSocket routes of the parent router when it included this one.
    pub websockets_before: usize,
    pub prefix: String,
    pub tags: Vec<String>,
    pub dependencies: Vec<Py<PyAny>>,
    pub responses: Option<Py<PyAny>>,
    pub deprecated: Option<bool>,
    pub include_in_schema: bool,
    pub default_response_class: Option<Py<PyAny>>,
    pub generate_unique_id_function: Option<Py<PyAny>>,
    pub callbacks: Option<Py<PyAny>>,
}

impl<R> SubRouterMount<R> {
    /// The same include with another form of the included router.
    pub(super) fn with_router<T>(self, router: T) -> SubRouterMount<T> {
        SubRouterMount {
            router,
            routes_before: self.routes_before,
            websockets_before: self.websockets_before,
            prefix: self.prefix,
            tags: self.tags,
            dependencies: self.dependencies,
            responses: self.responses,
            deprecated: self.deprecated,
            include_in_schema: self.include_in_schema,
            default_response_class: self.default_response_class,
            generate_unique_id_function: self.generate_unique_id_function,
            callbacks: self.callbacks,
        }
    }
}

pub(crate) fn ensure_unfrozen(frozen: &AtomicBool) -> PyResult<()> {
    if frozen.load(Ordering::Acquire) {
        return Err(PyRuntimeError::new_err(
            "Cannot modify router after it has been frozen",
        ));
    }
    Ok(())
}

fn combined_handlers(
    py: Python<'_>,
    app_handlers: Option<&Py<PyAny>>,
    router_handlers: &[Py<PyAny>],
) -> PyResult<Option<Py<PyAny>>> {
    if router_handlers.is_empty() {
        return Ok(app_handlers.map(|handlers| handlers.clone_ref(py)));
    }
    let combined = PyList::empty(py);
    if let Some(handlers) = app_handlers {
        for handler in handlers.bind(py).try_iter()? {
            combined.append(handler?)?;
        }
    }
    for handler in router_handlers {
        combined.append(handler.bind(py))?;
    }
    Ok(Some(combined.into_any().unbind()))
}
