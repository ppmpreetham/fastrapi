//! What the server of one app is built from. The `FastrAPI` class makes the blueprint, so
//! the build code reads only the settings, routes and mounts that it needs, never the class.

use crate::engine::server::files::StaticMount;
use crate::ffi::decorators::PyAPIRouter;
use crate::ffi::frontend::FrontendMount;
use pyo3::prelude::*;
use pyo3::types::PyDict;
use std::sync::Arc;

/// The server of one app: its settings, its routes, its mounts and its events.
pub(crate) struct AppBlueprint {
    /// The app object, which the lifespan and the handlers get.
    pub(crate) app: Py<PyAny>,
    pub(crate) debug: bool,
    pub(crate) router: Py<PyAPIRouter>,
    pub(crate) settings: ServerSettings,
    pub(crate) docs: DocsSettings,
    pub(crate) middleware: MiddlewareSettings,
    pub(crate) mounts: Mounts,
    pub(crate) events: AppEvents,
    pub(crate) exception_handlers: Option<Py<PyAny>>,
    pub(crate) dependency_overrides: Option<Py<PyAny>>,
    /// The path of the Prometheus metrics page, when the app has one.
    pub(crate) metrics_path: Option<String>,
    pub(crate) telemetry: Py<PyDict>,
}

/// The request settings of the server.
pub(crate) struct ServerSettings {
    pub(crate) sync_to_threadpool: bool,
    pub(crate) max_body_size: Option<usize>,
    pub(crate) max_field_size: Option<usize>,
    pub(crate) max_file_size: Option<usize>,
    pub(crate) reject_unknown_multipart_fields: bool,
    pub(crate) root_path: String,
    pub(crate) redirect_slashes: bool,
}

/// The documentation routes and pages, with the current settings of the app.
pub(crate) struct DocsSettings {
    /// The paths of `setup()`, which FastAPI reads once when the app is created.
    pub(crate) paths: DocsPaths,
    pub(crate) openapi: ServedOpenapi,
    pub(crate) openapi_url: Option<String>,
    pub(crate) title: String,
    pub(crate) scalar_url: Option<String>,
    pub(crate) elements_url: Option<String>,
    pub(crate) swagger_ui_oauth2_redirect_url: Option<String>,
    pub(crate) swagger_ui_init_oauth: Option<Py<PyAny>>,
    pub(crate) swagger_ui_parameters: Option<Py<PyAny>>,
    pub(crate) root_path_in_servers: bool,
}

/// The middleware of the app and the built-in layers of fastrapi.
pub(crate) struct MiddlewareSettings {
    /// The app's `user_middleware` list, outermost first, which the stack reads when it is built.
    pub(crate) user_middleware: Py<PyAny>,
    pub(crate) trace_requests: bool,
    pub(crate) request_id_header: Option<String>,
    pub(crate) powered_by_header: Option<String>,
    pub(crate) request_timeout: Option<u64>,
    pub(crate) catch_panics: bool,
}

/// The apps, static directories and frontend builds that the app mounts.
pub(crate) struct Mounts {
    pub(crate) static_files: Vec<StaticMount>,
    pub(crate) frontends: Vec<FrontendMount>,
    pub(crate) asgi_apps: Vec<MountedAsgi>,
    pub(crate) apps: Vec<MountedApp>,
    pub(crate) hosts: Vec<HostedApp>,
}

/// An ASGI app at a path prefix.
pub(crate) struct MountedAsgi {
    pub(crate) path: String,
    pub(crate) app: Arc<Py<PyAny>>,
}

/// A `FastrAPI` app at a path prefix.
pub(crate) struct MountedApp {
    pub(crate) path: String,
    pub(crate) app: AppBlueprint,
}

/// An app that serves the requests for one host name.
pub(crate) struct HostedApp {
    pub(crate) host: String,
    pub(crate) app: HostTarget,
}

/// The app behind a host name: a `FastrAPI` app or any ASGI app.
pub(crate) enum HostTarget {
    App(Box<AppBlueprint>),
    Asgi(MountedAsgi),
}

/// The lifespan and the deprecated startup and shutdown handlers of the app.
pub(crate) struct AppEvents {
    pub(crate) lifespan: Option<Py<PyAny>>,
    pub(crate) on_startup: Option<Py<PyAny>>,
    pub(crate) on_shutdown: Option<Py<PyAny>>,
}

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

    /// The number of documentation routes, which FastAPI adds to its router one by one.
    #[must_use]
    pub fn route_count(&self) -> usize {
        [
            &self.openapi,
            &self.docs,
            &self.oauth2_redirect,
            &self.redoc,
        ]
        .into_iter()
        .filter(|path| path.is_some())
        .count()
    }
}

/// What the `/openapi.json` route serves.
pub(crate) enum ServedOpenapi {
    /// The app has no `openapi_url`, so there is no route.
    Off,
    /// The document, made once at startup.
    Document(Py<PyAny>),
    /// Like FastAPI, where `app.openapi()` raises on each request, a document that cannot be
    /// made gives a 500 response.
    Failed(Arc<PyErr>),
}
