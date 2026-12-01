//! The `FastrAPI` application class and its configuration data.
//! This module also contains the mount types for sub-apps, hosts, static files and frontends.

mod asgi;
mod mounts;
mod openapi;

use parking_lot::Mutex;
use pyo3::prelude::*;
use pyo3::types::{PyAny, PyDict, PyList};
use smart_default::SmartDefault;
use std::sync::Arc;

use crate::engine::server::files::StaticMount;
use crate::engine::server::lifecycle::{PreparedApp, stop_background_asyncio_loop};
use crate::ffi::decorators::PyAPIRouter;
use crate::ffi::frontend::FrontendMount;
use axum::Router;
use fastrapi_http::middleware::MiddlewareContainer;
use pyo3::sync::PyOnceLock;
use std::sync::OnceLock;

/// The schema URL in the bundled Scalar and Elements pages, which the app's URL replaces.
pub(crate) const DOCS_SPEC_URL: &str = "/api-docs/openapi.json";

/// Stands for the root path in a prepared docs page. It is plain ASCII that no URL has.
pub(crate) const ROOT_PATH_SLOT: &str = "{fastrapi-root-path}";

/// The documentation routes of each later `setup()` call, with the position in `app.routes`.
pub(crate) type SetupDocsRoutes = Arc<Mutex<Vec<(usize, Py<PyList>)>>>;

/// The documentation paths that FastAPI registers once, in `setup()` when the app is created.
#[derive(Clone, Debug, Default)]
pub struct DocsPaths {
    pub openapi: Option<String>,
    pub docs: Option<String>,
    pub oauth2_redirect: Option<String>,
    pub redoc: Option<String>,
}

impl DocsPaths {
    /// Like FastAPI, the pages need the schema, the redirect needs Swagger UI and empty paths are off.
    #[must_use]
    pub fn new(
        openapi: Option<&str>,
        docs: Option<&str>,
        oauth2_redirect: Option<&str>,
        redoc: Option<&str>,
    ) -> Self {
        let set = |path: Option<&str>| path.filter(|path| !path.is_empty()).map(str::to_owned);
        let openapi = set(openapi);
        let page = |path| openapi.as_ref().and_then(|_| set(path));
        let docs = page(docs);
        Self {
            oauth2_redirect: docs.as_ref().and_then(|_| set(oauth2_redirect)),
            redoc: page(redoc),
            docs,
            openapi,
        }
    }
}

/// A sub-`FastrAPI` app that `app.mount("/api", sub_api)` attaches at a path prefix.
#[derive(Clone)]
pub struct SubAppMount {
    pub path: String,
    pub app: Py<FastrAPI>,
    pub name: Option<String>,
}

pub struct AsgiMount {
    pub path: String,
    pub app: Arc<Py<PyAny>>,
    pub name: Option<String>,
}

/// A `FastrAPI` app that serves the requests for one host name, as `starlette.routing.Host` does.
pub struct HostMount {
    pub host: String,
    pub app: Py<FastrAPI>,
    pub name: Option<String>,
}

#[pyclass(frozen, new = "from_fields", get_all, from_py_object, eq)]
#[derive(SmartDefault, Clone, Debug, PartialEq, Eq)]
pub struct PrometheusConfig {
    #[default("/metrics".to_string())]
    pub metrics_path: String,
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
#[pyclass(name = "FastrAPI", dict)]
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
    pub middleware: Option<Py<PyAny>>,
    #[pyo3(get)]
    pub user_middleware: Py<PyList>,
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

    pub(crate) static_mounts: Vec<StaticMount>,
    pub(crate) frontend_mounts: Vec<FrontendMount>,
    pub(crate) app_mounts: Vec<SubAppMount>,
    pub(crate) asgi_mounts: Vec<AsgiMount>,
    pub(crate) host_mounts: Vec<HostMount>,
    pub(crate) prometheus_config: Option<PrometheusConfig>,
    pub(crate) middlewares: MiddlewareContainer,
    pub(crate) openapi_schema: parking_lot::Mutex<Option<Py<PyAny>>>,
    /// The routes version that `openapi_schema` was made for, like FastAPI's `_openapi_routes_version`.
    pub(crate) openapi_routes_version: parking_lot::Mutex<Option<usize>>,
    pub(crate) asgi: AsgiCell,
    pub(crate) stack_override: Option<Py<PyAny>>,
    pub(crate) docs_routes: pyo3::sync::PyOnceLock<Py<PyList>>,
    /// The number of route objects from the `routes` argument. Like FastAPI, they come
    /// before the documentation routes.
    pub(crate) routes_before_docs: usize,
    /// The documentation routes of each later `setup()` call, with the number of user routes
    /// at that time. Like the router of a FastAPI app, copies of the app share them.
    pub(crate) setup_docs_routes: SetupDocsRoutes,
    pub(crate) docs_paths: DocsPaths,
}

/// The ASGI app of a `FastrAPI` instance, built on its first ASGI call.
///
/// The cell sits behind an `Arc` so it can be initialized without holding a
/// borrow of the app (`prepare_app` borrows it mutably), and a reset swaps in a
/// fresh cell. `PyOnceLock` runs `prepare_app` once even when two threads make
/// the first call at the same time, and detaches while it waits.
pub(crate) type AsgiCell = Arc<PyOnceLock<Arc<AsgiApp>>>;

pub(crate) fn new_asgi_cell() -> AsgiCell {
    Arc::new(PyOnceLock::new())
}

pub(crate) struct AsgiApp {
    app: Py<FastrAPI>,
    prepared: PreparedApp,
    router: OnceLock<Router>,
}

impl AsgiApp {
    pub(crate) const fn new(app: Py<FastrAPI>, prepared: PreparedApp) -> Self {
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

impl FastrAPI {
    /// The ASGI app of this app, which `build` makes on the first ASGI call.
    #[inline]
    pub(crate) fn asgi_app(
        slf: &Bound<'_, Self>,
        build: impl FnOnce() -> PyResult<Arc<AsgiApp>>,
    ) -> PyResult<Arc<AsgiApp>> {
        let py = slf.py();
        let cell = Arc::clone(&slf.borrow().asgi);
        if let Some(app) = cell.get(py) {
            return Ok(Arc::clone(app));
        }
        cell.get_or_try_init(py, build).map(Arc::clone)
    }

    /// Serves the Prometheus metrics of the app at `metrics_path`.
    pub(crate) fn expose_metrics(&mut self, metrics_path: String) {
        self.prometheus_config = Some(PrometheusConfig { metrics_path });
    }
}
