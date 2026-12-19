//! The `FastrAPI` application class: its data and its Python methods.
//! The methods add routes, mounts, middleware, exception handlers and routers to the app.
//! They also make the OpenAPI schema and the blueprint that the server is built from.

mod constructor;
mod copy;
mod docs;
mod gc;
mod handlers;
mod http_methods;
mod middleware;
mod mounts;
mod openapi;
mod routes;
mod server;
mod url_path;

use super::build::blueprint::DocsPaths;
use super::server::asgi_app::AsgiApp;
use crate::ffi::decorators::PyAPIRouter;
use crate::ffi::frontend::FrontendMount;
use fastrapi_http::staticfiles::PyStaticFiles;
use parking_lot::Mutex;
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyAny, PyDict, PyList};
use std::sync::{Arc, OnceLock};

/// The documentation routes of each later `setup()` call, with the position in `app.routes`.
type SetupDocsRoutes = Arc<Mutex<Vec<(usize, Py<PyList>)>>>;

/// The ASGI app of a `FastrAPI` instance, built on its first ASGI call.
///
/// The cell sits behind an `Arc` so it can be initialized without holding a
/// borrow of the app (the blueprint borrows it mutably), and a reset swaps in a
/// fresh cell. `PyOnceLock` builds the app once even when two threads make
/// the first call at the same time, and detaches while it waits.
type AsgiCell = Arc<PyOnceLock<Arc<AsgiApp>>>;

fn new_asgi_cell() -> AsgiCell {
    Arc::new(PyOnceLock::new())
}

/// An app that `app.mount()` attaches at a path prefix: a `FastrAPI` app or any ASGI app.
#[derive(Clone)]
struct Mount<A> {
    path: String,
    app: A,
    name: Option<String>,
}

/// An app that serves the requests for one host name, as `starlette.routing.Host` does.
#[derive(Clone)]
struct HostMount<A> {
    host: String,
    app: A,
    name: Option<String>,
}

/// `FastAPI` app class, the main entrypoint to use FastAPI.
///
/// Read more in the
/// [FastAPI docs for First Steps](https://fastapi.tiangolo.com/tutorial/first-steps/).
///
/// ## Example
///
/// ```python
/// from fastrapi import FastAPI
///
/// app = FastAPI()
/// ```
#[expect(
    clippy::struct_excessive_bools,
    reason = "FastAPI application options require multiple boolean configuration flags"
)]
#[pyclass(name = "FastrAPI", subclass, dict, weakref)]
pub struct FastrAPI {
    #[pyo3(get, set)]
    pub debug: bool,
    #[pyo3(get)]
    pub state: Py<PyAny>,
    #[pyo3(set)]
    pub routes: Option<Py<PyAny>>,
    #[pyo3(get, set)]
    pub title: String,
    #[pyo3(get, set)]
    pub summary: Option<String>,
    #[pyo3(get, set)]
    pub description: String,
    #[pyo3(get, set)]
    pub version: String,
    #[pyo3(get, set)]
    pub openapi_url: Option<String>,
    #[pyo3(get, set)]
    pub openapi_tags: Option<Py<PyAny>>,
    #[pyo3(get, set)]
    pub servers: Option<Py<PyAny>>,
    #[pyo3(get, set)]
    pub dependencies: Option<Py<PyAny>>,
    #[pyo3(get, set)]
    pub default_response_class: Py<PyAny>,
    #[pyo3(get, set)]
    pub redirect_slashes: bool,
    #[pyo3(get, set)]
    pub docs_url: Option<String>,
    #[pyo3(get, set)]
    pub redoc_url: Option<String>,
    #[pyo3(get, set)]
    pub scalar_url: Option<String>,
    #[pyo3(get, set)]
    pub elements_url: Option<String>,
    #[pyo3(get, set)]
    pub swagger_ui_oauth2_redirect_url: Option<String>,
    #[pyo3(get, set)]
    pub swagger_ui_init_oauth: Option<Py<PyAny>>,
    #[pyo3(get, set)]
    pub user_middleware: Py<PyAny>,
    #[pyo3(get, set)]
    pub dependency_overrides: Option<Py<PyAny>>,
    #[pyo3(get, set)]
    pub exception_handlers: Option<Py<PyAny>>,
    #[pyo3(get, set)]
    pub on_startup: Option<Py<PyAny>>,
    #[pyo3(get, set)]
    pub on_shutdown: Option<Py<PyAny>>,
    #[pyo3(get, set)]
    pub lifespan: Option<Py<PyAny>>,
    #[pyo3(get, set)]
    pub terms_of_service: Option<String>,
    #[pyo3(get, set)]
    pub contact: Option<Py<PyAny>>,
    #[pyo3(get, set)]
    pub license_info: Option<Py<PyAny>>,
    #[pyo3(get, set)]
    pub root_path: String,
    #[pyo3(get, set)]
    pub root_path_in_servers: bool,
    #[pyo3(get, set)]
    pub responses: Option<Py<PyAny>>,
    #[pyo3(get, set)]
    pub callbacks: Option<Py<PyAny>>,
    #[pyo3(get, set)]
    pub webhooks: Option<Py<PyAny>>,
    #[pyo3(get, set)]
    pub deprecated: Option<bool>,
    #[pyo3(get, set)]
    pub include_in_schema: bool,
    #[pyo3(get, set)]
    pub swagger_ui_parameters: Option<Py<PyAny>>,
    #[pyo3(get, set)]
    pub generate_unique_id_function: Option<Py<PyAny>>,
    #[pyo3(get, set)]
    pub separate_input_output_schemas: bool,
    #[pyo3(get, set)]
    pub openapi_external_docs: Option<Py<PyAny>>,
    #[pyo3(get, set)]
    pub sync_to_threadpool: bool,
    #[pyo3(get, set)]
    pub max_body_size: Option<usize>,
    #[pyo3(get, set)]
    pub max_field_size: Option<usize>,
    #[pyo3(get, set)]
    pub max_file_size: Option<usize>,
    #[pyo3(get, set)]
    pub reject_unknown_multipart_fields: bool,
    #[pyo3(get, set)]
    pub trace_requests: bool,
    #[pyo3(get, set)]
    pub catch_panics: bool,
    #[pyo3(get, set)]
    pub request_timeout: Option<u64>,
    #[pyo3(get, set)]
    pub request_id_header: Option<String>,
    #[pyo3(get, set)]
    pub powered_by_header: Option<String>,
    #[pyo3(get, set)]
    pub openapi_version: String,
    #[pyo3(get, name = "_telemetry")]
    pub telemetry: Py<PyDict>,
    #[pyo3(get, set)]
    pub router: Py<PyAPIRouter>,

    /// FastAPI's `_native_telemetry`, made on first use. A `OnceLock` and not a
    /// `PyOnceLock`, because the garbage collector reads it without a `Python` token.
    native_telemetry: OnceLock<Py<PyAny>>,

    static_mounts: Vec<Mount<Py<PyStaticFiles>>>,
    frontend_mounts: Vec<FrontendMount>,
    app_mounts: Vec<Mount<Py<Self>>>,
    asgi_mounts: Vec<Mount<Arc<Py<PyAny>>>>,
    host_mounts: Vec<HostMount<Py<PyAny>>>,
    /// The path of the Prometheus metrics page, which `Instrumentator.expose()` sets.
    metrics_path: Option<String>,
    openapi_schema: Mutex<Option<Py<PyAny>>>,
    /// The routes version that `openapi_schema` was made for, like FastAPI's `_openapi_routes_version`.
    openapi_routes_version: Mutex<Option<usize>>,
    asgi: AsgiCell,
    stack_override: Option<Py<PyAny>>,
    /// The built-in documentation routes. A `OnceLock` and not a `PyOnceLock`, because the
    /// garbage collector reads them without a `Python` token.
    docs_routes: OnceLock<Py<PyList>>,
    /// The number of route objects from the `routes` argument. Like FastAPI, they come
    /// before the documentation routes.
    routes_before_docs: usize,
    /// The documentation routes of each later `setup()` call, with the number of user routes
    /// at that time. Like the router of a FastAPI app, copies of the app share them.
    setup_docs_routes: SetupDocsRoutes,
    docs_paths: DocsPaths,
}

impl FastrAPI {
    /// Serves the Prometheus metrics of the app at `endpoint`, which must start with `/`.
    /// The endpoint is checked before the app is borrowed, so a bad endpoint always gives
    /// a `ValueError`.
    pub(crate) fn expose_metrics(slf: &Bound<'_, Self>, endpoint: &str) -> PyResult<()> {
        if !endpoint.starts_with('/') {
            return Err(PyValueError::new_err(
                "Prometheus metrics endpoint must start with '/'",
            ));
        }
        slf.borrow_mut().metrics_path = Some(endpoint.to_owned());
        Ok(())
    }
}
