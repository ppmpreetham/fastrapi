//! The mounts of the `FastrAPI` application class: sub-apps, ASGI apps, static directories,
//! frontend builds and hosts, also the ones of its included routers.

use super::{FastrAPI, HostMount, Mount};
use crate::engine::build::blueprint::MountedAsgi;
use crate::engine::server::files::StaticMount;
use crate::ffi::decorators::{ensure_host_pattern, mount_path};
use crate::ffi::frontend::{CheckDir, FrontendMount};
use fastrapi_http::staticfiles::{PyStaticFiles, StaticSettings};
use pyo3::prelude::*;
use std::path::PathBuf;
use std::sync::Arc;

impl FastrAPI {
    pub(crate) fn apply_router_mounts(&mut self, py: Python<'_>) -> PyResult<()> {
        let mut mounts = Vec::new();
        let mut hosts = Vec::new();
        let frontend_mounts = &mut self.frontend_mounts;
        self.router
            .bind(py)
            .borrow()
            .walk(py, |router, full_prefix| {
                router.drain_mounts(full_prefix, &mut mounts, &mut hosts, frontend_mounts);
                Ok(None::<()>)
            })?;
        for (path, app, name) in mounts {
            self.mount(path, app.bind(py), name)?;
        }
        for (host, app, name) in hosts {
            self.host(py, host, app.bind(py), name)?;
        }
        Ok(())
    }

    /// The native file servers of the `StaticFiles` mounts, built from the attributes the
    /// instances have now. A `StaticFiles` without a directory is an ASGI mount, which runs
    /// Starlette's code.
    pub(super) fn static_blueprints(
        &self,
        py: Python<'_>,
    ) -> PyResult<(Vec<StaticMount>, Vec<MountedAsgi>)> {
        let mut files = Vec::new();
        let mut asgi_apps = Vec::new();
        for Mount { path, app, name } in &self.static_mounts {
            let app = app.bind(py);
            match PyStaticFiles::settings(app)? {
                Some(StaticSettings {
                    directories,
                    html,
                    follow_symlink,
                }) => files.push(StaticMount {
                    path: path.clone(),
                    directories,
                    html,
                    follow_symlink,
                    name: name.clone(),
                }),
                None => asgi_apps.push(MountedAsgi {
                    path: path.clone(),
                    app: Arc::new(app.clone().into_any().unbind()),
                }),
            }
        }
        Ok((files, asgi_apps))
    }
}

#[pymethods]
impl FastrAPI {
    #[pyo3(signature = (path, app, name=None))]
    fn mount(
        &mut self,
        path: String,
        app: &Bound<'_, PyAny>,
        name: Option<String>,
    ) -> PyResult<()> {
        let path = mount_path(path)?;

        let normalized_path = if path.len() > 1 {
            path.trim_end_matches('/').to_string()
        } else {
            path
        };

        if app.extract::<PyRef<'_, Self>>().is_ok() {
            let owned = app
                .clone()
                .into_any()
                .cast_into::<Self>()
                .map_err(PyErr::from)?
                .unbind();
            self.app_mounts.push(Mount {
                path: normalized_path,
                app: owned,
                name,
            });
            return Ok(());
        }

        // the server sends the files of a `StaticFiles`, with the settings it has when the
        // server starts. a subclass runs Starlette's code as an ASGI app, so that the methods
        // it overrides are used.
        if app.is_exact_instance_of::<PyStaticFiles>()
            && let Ok(static_files) = app.cast::<PyStaticFiles>()
        {
            self.static_mounts.push(Mount {
                path: normalized_path,
                app: static_files.clone().unbind(),
                name,
            });
            return Ok(());
        }
        // like Starlette, any object mounts and a request fails if it is not an ASGI app.
        self.asgi_mounts.push(Mount {
            path: normalized_path,
            app: Arc::new(app.clone().unbind()),
            name,
        });
        Ok(())
    }

    #[pyo3(signature = (host, app, *, name=None))]
    fn host(
        &mut self,
        _py: Python<'_>,
        host: String,
        app: &Bound<'_, PyAny>,
        name: Option<String>,
    ) -> PyResult<()> {
        ensure_host_pattern(&host)?;
        // like Starlette's `Host`, any object mounts and a request fails if it is not an ASGI app.
        self.host_mounts.push(HostMount {
            host,
            app: app.clone().unbind(),
            name,
        });
        Ok(())
    }

    /// Serve a static frontend build as low-priority routes.
    ///
    /// Use this for frontend tools that build static files into a directory,
    /// such as `dist`. **FastAPI** path operations are checked first, and
    /// the frontend files are checked only if no normal route matched.
    ///
    /// A typical project could look like this:
    ///
    /// ```text
    /// .
    /// ├── pyproject.toml
    /// ├── app
    /// │   ├── __init__.py
    /// │   └── main.py
    /// └── dist
    ///     ├── index.html
    ///     └── assets
    ///         └── app.js
    /// ```
    ///
    /// Then in `app/main.py`:
    ///
    /// ```python
    /// from fastrapi import FastAPI
    ///
    /// app = FastAPI()
    /// app.frontend("/", directory="dist")
    /// ```
    #[pyo3(
        signature = (path, *, directory, fallback=Some("auto".to_string()), check_dir=CheckDir::Mode("auto".to_owned())),
        text_signature = "(self, path, *, directory, fallback='auto', check_dir='auto')"
    )]
    fn frontend(
        &mut self,
        py: Python<'_>,
        path: String,
        directory: PathBuf,
        fallback: Option<String>,
        check_dir: CheckDir,
    ) -> PyResult<()> {
        self.frontend_mounts.push(FrontendMount::new(
            py, path, directory, fallback, check_dir,
        )?);
        Ok(())
    }
}
