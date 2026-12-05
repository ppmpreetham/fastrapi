//! The server of the `FastrAPI` application class: the blueprint that the server is built
//! from, `serve()` and the ASGI app.

use super::FastrAPI;
use crate::engine::build::blueprint::{
    AppBlueprint, AppEvents, DocsSettings, HostTarget, HostedApp, MiddlewareSettings, MountedApp,
    MountedAsgi, Mounts, ServedOpenapi, ServerSettings,
};
use crate::engine::build::serve::{prepare_app, serve, serve_with_reload};
use crate::engine::handler_errors::log_python_error;
use crate::engine::server::asgi_app::AsgiApp;
use fastrapi_runtime::tokio_runtime::set_threads;
use pyo3::exceptions::{PyRuntimeError, PyValueError};
use pyo3::intern;
use pyo3::prelude::*;
use std::env::var_os;
use std::num::NonZero;
use std::sync::Arc;

impl FastrAPI {
    /// The ASGI app of this app, which is built on the first ASGI call.
    #[inline]
    pub(super) fn asgi_app(slf: &Bound<'_, Self>) -> PyResult<Arc<AsgiApp>> {
        let py = slf.py();
        let cell = Arc::clone(&slf.borrow().asgi);
        if let Some(app) = cell.get(py) {
            return Ok(Arc::clone(app));
        }
        cell.get_or_try_init(py, || {
            let blueprint = Self::blueprint(slf)?;
            let prepared = prepare_app(py, &blueprint)?;
            Ok(Arc::new(AsgiApp::new(blueprint.app, prepared)))
        })
        .map(Arc::clone)
    }

    /// What the server of this app is built from. The mounts of the included routers become
    /// mounts of the app first, and each mounted app gives its own blueprint.
    fn blueprint(slf: &Bound<'_, Self>) -> PyResult<AppBlueprint> {
        let py = slf.py();
        slf.borrow_mut().apply_router_mounts(py)?;
        let openapi = Self::served_openapi(slf);
        let mounts = Self::mount_blueprints(slf)?;
        let app = slf.borrow();
        Ok(AppBlueprint {
            app: slf.clone().into_any().unbind(),
            debug: app.debug,
            router: app.router.clone_ref(py),
            settings: app.server_settings(),
            docs: app.docs_settings(openapi),
            middleware: app.middleware_settings(py),
            mounts,
            events: AppEvents {
                lifespan: app.lifespan.clone(),
                on_startup: app.on_startup.clone(),
                on_shutdown: app.on_shutdown.clone(),
            },
            exception_handlers: app.exception_handlers.clone(),
            dependency_overrides: app.dependency_overrides.clone(),
            metrics_path: app.metrics_path.clone(),
            telemetry: app.telemetry.clone_ref(py),
        })
    }

    /// The document that `/openapi.json` serves: like FastAPI, the result of `app.openapi()`,
    /// which also fills `app.openapi_schema`. A failing replacement of `openapi` is logged and
    /// the built-in document is served.
    fn served_openapi(slf: &Bound<'_, Self>) -> ServedOpenapi {
        let py = slf.py();
        if slf.borrow().docs_paths.openapi.is_none() {
            return ServedOpenapi::Off;
        }
        let replaced = slf
            .getattr(intern!(py, "__dict__"))
            .and_then(|attributes| attributes.get_item(intern!(py, "openapi")))
            .is_ok();
        let document = slf
            .call_method0(intern!(py, "openapi"))
            .map(Bound::unbind)
            .or_else(|err| {
                if !replaced {
                    return Err(err);
                }
                log_python_error(py, "Custom openapi() failed", &err);
                slf.borrow().openapi(py)
            });
        match document {
            Ok(document) => ServedOpenapi::Document(document),
            Err(err) => ServedOpenapi::Failed(Arc::new(err)),
        }
    }

    fn server_settings(&self) -> ServerSettings {
        ServerSettings {
            sync_to_threadpool: self.sync_to_threadpool,
            max_body_size: self.max_body_size,
            max_field_size: self.max_field_size,
            max_file_size: self.max_file_size,
            reject_unknown_multipart_fields: self.reject_unknown_multipart_fields,
            root_path: self.root_path.clone(),
            redirect_slashes: self.redirect_slashes,
        }
    }

    /// Like FastAPI, the paths are the ones of `setup()` and the pages read the current settings.
    fn docs_settings(&self, openapi: ServedOpenapi) -> DocsSettings {
        DocsSettings {
            paths: self.docs_paths.clone(),
            openapi,
            openapi_url: self.openapi_url.clone(),
            title: self.title.clone(),
            scalar_url: self.scalar_url.clone(),
            elements_url: self.elements_url.clone(),
            swagger_ui_oauth2_redirect_url: self.swagger_ui_oauth2_redirect_url.clone(),
            swagger_ui_init_oauth: self.swagger_ui_init_oauth.clone(),
            swagger_ui_parameters: self.swagger_ui_parameters.clone(),
            root_path_in_servers: self.root_path_in_servers,
        }
    }

    fn middleware_settings(&self, py: Python<'_>) -> MiddlewareSettings {
        MiddlewareSettings {
            user_middleware: self.user_middleware.clone_ref(py),
            trace_requests: self.trace_requests,
            request_id_header: self.request_id_header.clone(),
            powered_by_header: self.powered_by_header.clone(),
            request_timeout: self.request_timeout,
            catch_panics: self.catch_panics,
        }
    }

    /// The mounts of the app. The host apps come first, as the server builds them first.
    /// The app is not borrowed while the mounted apps give their blueprints, because a
    /// mounted app runs Python code that can change this app.
    fn mount_blueprints(slf: &Bound<'_, Self>) -> PyResult<Mounts> {
        let py = slf.py();
        let (host_mounts, app_mounts) = {
            let app = slf.borrow();
            (app.host_mounts.clone(), app.app_mounts.clone())
        };
        let hosts = host_mounts
            .into_iter()
            .map(|mount| {
                let app = match mount.app.bind(py).cast::<Self>() {
                    Ok(app) => HostTarget::App(Box::new(Self::blueprint(app)?)),
                    Err(_) => HostTarget::Asgi(MountedAsgi {
                        path: "/".to_owned(),
                        app: Arc::new(mount.app),
                    }),
                };
                Ok(HostedApp {
                    host: mount.host,
                    app,
                })
            })
            .collect::<PyResult<_>>()?;
        let apps = app_mounts
            .into_iter()
            .map(|mount| {
                Ok(MountedApp {
                    path: mount.path,
                    app: Self::blueprint(mount.app.bind(py))?,
                })
            })
            .collect::<PyResult<_>>()?;
        let app = slf.borrow();
        let (static_files, static_asgi_apps) = app.static_blueprints(py)?;
        Ok(Mounts {
            static_files,
            frontends: app.frontend_mounts.clone(),
            asgi_apps: app
                .asgi_mounts
                .iter()
                .map(|mount| MountedAsgi {
                    path: mount.path.clone(),
                    app: Arc::clone(&mount.app),
                })
                .chain(static_asgi_apps)
                .collect(),
            apps,
            hosts,
        })
    }
}

#[pymethods]
impl FastrAPI {
    #[pyo3(signature = (host=None, port=None, *, threads=None, reload=false, reload_dirs=None, reload_ignore_dirs=None, reload_ignore_patterns=None, reload_ignore_paths=None, reload_tick=750, reload_ignore_worker_failure=false))]
    fn serve(
        slf: &Bound<'_, Self>,
        host: Option<String>,
        port: Option<u16>,
        threads: Option<usize>,
        reload: bool,
        reload_dirs: Option<Vec<String>>,
        reload_ignore_dirs: Option<Vec<String>>,
        reload_ignore_patterns: Option<Vec<String>>,
        reload_ignore_paths: Option<Vec<String>>,
        reload_tick: u64,
        reload_ignore_worker_failure: bool,
    ) -> PyResult<()> {
        if let Some(threads) = threads {
            let threads = NonZero::new(threads)
                .ok_or_else(|| PyValueError::new_err("threads must be at least 1"))?;
            set_threads(threads).map_err(PyRuntimeError::new_err)?;
        }

        if reload && var_os("FASTRAPI_RELOAD_CHILD").is_none() {
            serve_with_reload(
                slf.py(),
                reload_dirs,
                reload_ignore_dirs,
                reload_ignore_patterns,
                reload_ignore_paths,
                reload_tick,
                reload_ignore_worker_failure,
            )
        } else {
            serve(slf.py(), host, port, &Self::blueprint(slf)?)
        }
    }
}
