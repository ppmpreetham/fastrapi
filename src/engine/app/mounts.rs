//! The mounts of the `FastrAPI` application class.
//! A mount is a sub-application, a static directory, a frontend build or a host route.

use crate::engine::config::{
    AsgiMount, FastrAPI, FrontendMount, HostMount, StaticMount, SubAppMount,
};
use crate::ffi::decorators::{ensure_host_pattern, mount_path, walk_routers};
use fastrapi_core::path::join_path;
use fastrapi_http::staticfiles::PyStaticFiles;
use fastrapi_pyutil::cached_py_import;
use pyo3::exceptions::{PyRuntimeError, PyUserWarning, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyAny, PyDict};
use pyo3::{Bound, intern};
use std::env::var_os;
use std::ffi::CString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

cached_py_import!(URL_PATH, "starlette.datastructures", "URLPath");

fn child_name<'a>(mount_name: Option<&str>, name: &'a str) -> Option<&'a str> {
    match mount_name {
        None => Some(name),
        Some(mount_name) => name
            .strip_prefix(mount_name)
            .and_then(|rest| rest.strip_prefix(':')),
    }
}

fn mounted_file(
    mount_name: Option<&str>,
    name: &str,
    path_params: Option<&Bound<'_, PyDict>>,
) -> PyResult<Option<String>> {
    let Some(params) = path_params.filter(|params| params.len() == 1) else {
        return Ok(None);
    };
    if mount_name != Some(name) {
        return Ok(None);
    }
    params
        .get_item("path")?
        .map(|path| Ok(path.str()?.to_str()?.trim_start_matches('/').to_owned()))
        .transpose()
}

/// The real path of `path`, as Python's `os.path.realpath` gives it.
fn realpath(py: Python<'_>, path: &Path) -> PyResult<String> {
    py.import(intern!(py, "os.path"))?
        .call_method1(intern!(py, "realpath"), (path,))?
        .extract()
}

impl FastrAPI {
    pub(crate) fn apply_router_mounts(&mut self, py: Python<'_>) -> PyResult<()> {
        let mut mounts = Vec::new();
        let mut hosts = Vec::new();
        let frontend_mounts = &mut self.frontend_mounts;
        walk_routers(py, &self.router.bind(py).borrow(), |router, full_prefix| {
            for (path, app, name) in router.mounts.lock().drain(..) {
                let path = if full_prefix.is_empty() || full_prefix == "/" {
                    path
                } else {
                    join_path(full_prefix, &path)
                };
                mounts.push((path, app, name));
            }
            hosts.extend(router.hosts.lock().drain(..));
            for mut frontend in router.frontends.lock().drain(..) {
                frontend.path = join_path(full_prefix, &frontend.path);
                frontend_mounts.push(frontend);
            }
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

    pub(super) fn mounted_url_path<'py>(
        &self,
        py: Python<'py>,
        name: &str,
        path_params: Option<&Bound<'py, PyDict>>,
    ) -> PyResult<Option<Bound<'py, PyAny>>> {
        let url_path = URL_PATH.get(py)?;
        let prefixes = self
            .static_mounts
            .iter()
            .map(|mount| (mount.path.as_str(), mount.name.as_deref()))
            .chain(
                self.app_mounts
                    .iter()
                    .map(|mount| (mount.path.as_str(), mount.name.as_deref())),
            )
            .chain(
                self.asgi_mounts
                    .iter()
                    .map(|mount| (mount.path.as_str(), mount.name.as_deref())),
            );
        for (prefix, mount_name) in prefixes {
            if let Some(file) = mounted_file(mount_name, name, path_params)? {
                let path = format!("{}/{file}", prefix.trim_end_matches('/'));
                return url_path.call1((path,)).map(Some);
            }
        }
        let protocol = intern!(py, "protocol");
        for mount in &self.app_mounts {
            let Some(child) = child_name(mount.name.as_deref(), name) else {
                continue;
            };
            if let Ok(found) = Self::url_path_for(mount.app.bind(py), child, path_params) {
                let found = found.into_bound(py);
                let path = format!("{}{}", mount.path.trim_end_matches('/'), found.str()?);
                return url_path.call1((path, found.getattr(protocol)?)).map(Some);
            }
        }
        for mount in &self.host_mounts {
            let Some(child) = child_name(mount.name.as_deref(), name) else {
                continue;
            };
            if let Ok(found) = Self::url_path_for(mount.app.bind(py), child, path_params) {
                let found = found.into_bound(py);
                return url_path
                    .call1((found.str()?, found.getattr(protocol)?, &mount.host))
                    .map(Some);
            }
        }
        Ok(None)
    }
}

pub(crate) fn frontend_mount(
    py: Python<'_>,
    mut path: String,
    directory: PathBuf,
    fallback: Option<String>,
    check_dir: CheckDir,
) -> PyResult<FrontendMount> {
    if !path.starts_with('/') {
        return Err(PyValueError::new_err("Frontend path must start with '/'"));
    }
    let check_dir = check_dir.resolve(py, &directory)?;
    if check_dir {
        if !directory.is_dir() {
            return Err(PyRuntimeError::new_err(format!(
                "Frontend directory '{}' does not exist. Resolved absolute path: '{}'",
                directory.display(),
                realpath(py, &directory)?
            )));
        }
        if let Some(file) = fallback
            .as_deref()
            .filter(|file| matches!(*file, "index.html" | "404.html"))
            && !directory.join(file).is_file()
        {
            return Err(PyRuntimeError::new_err(format!(
                "Frontend fallback file '{file}' does not exist in directory '{}'. Resolved absolute directory: '{}'",
                directory.display(),
                realpath(py, &directory)?
            )));
        }
    }
    if path.len() > 1 && path.ends_with('/') {
        path.truncate(path.trim_end_matches('/').len());
    }
    Ok(FrontendMount {
        path,
        directory,
        fallback,
        check_dir,
    })
}

#[derive(FromPyObject)]
pub(crate) enum CheckDir {
    Flag(bool),
    Mode(String),
    #[pyo3(transparent)]
    Other(Py<PyAny>),
}

impl CheckDir {
    fn resolve(self, py: Python<'_>, directory: &Path) -> PyResult<bool> {
        let mode = match self {
            Self::Flag(flag) => return Ok(flag),
            Self::Other(value) => return value.bind(py).is_truthy(),
            Self::Mode(mode) => mode,
        };
        if mode != "auto" {
            return Ok(!mode.is_empty());
        }
        if var_os("FASTAPI_ENV").is_none_or(|env| env != "development") {
            return Ok(true);
        }
        if !directory.is_dir() {
            let realpath = realpath(py, directory)?;
            PyErr::warn(
                py,
                &py.get_type::<PyUserWarning>(),
                &CString::new(format!(
                    "Frontend directory '{}' does not exist. Resolved absolute path: '{realpath}'",
                    directory.display()
                ))?,
                2,
            )?;
        }
        Ok(false)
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
            self.app_mounts.push(SubAppMount {
                path: normalized_path,
                app: owned,
                name,
            });
            return Ok(());
        }

        // the server sends the files of a `StaticFiles` with a directory. a subclass runs
        // Starlette's code as an ASGI app, so that the methods it overrides are used.
        if app.is_exact_instance_of::<PyStaticFiles>()
            && let Ok(static_files) = app.extract::<PyRef<'_, PyStaticFiles>>()
            && let Some(directory) = &static_files.directory
        {
            self.static_mounts.push(StaticMount {
                path: normalized_path,
                directory: directory.clone(),
                directories: static_files.directories.clone(),
                html: static_files.html,
                follow_symlink: static_files.follow_symlink,
                name,
            });
            return Ok(());
        }
        // like Starlette, any object mounts and a request fails if it is not an ASGI app.
        self.asgi_mounts.push(AsgiMount {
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
        let owned = app
            .clone()
            .into_any()
            .cast_into::<Self>()
            .map_err(PyErr::from)?
            .unbind();
        self.host_mounts.push(HostMount {
            host,
            app: owned,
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
        self.frontend_mounts
            .push(frontend_mount(py, path, directory, fallback, check_dir)?);
        Ok(())
    }
}
