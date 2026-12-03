//! The URL paths of the route names of the `FastrAPI` application class: the names of its
//! routes, of its mounts and of its documentation routes.

use super::{FastrAPI, HostMount};
use crate::ffi::routing::COMPILE_PATH;
use fastrapi_pyutil::cached_py_import;
use pyo3::prelude::*;
use pyo3::types::{PyAny, PyDict};
use pyo3::{Bound, intern};

cached_py_import!(URL_PATH, "starlette.datastructures", "URLPath");
cached_py_import!(REPLACE_PARAMS, "starlette.routing", "replace_params");
cached_py_import!(NO_MATCH_FOUND, "starlette.routing", "NoMatchFound");

/// Like Starlette's `Host`, the parameters of the host pattern fill the host name, and the
/// other parameters of `params` go to the app.
fn fill_host<'py>(
    py: Python<'py>,
    host: &str,
    params: Bound<'py, PyDict>,
) -> PyResult<(Bound<'py, PyAny>, Bound<'py, PyDict>)> {
    let (_, host_format, convertors) = COMPILE_PATH.get(py)?.call1((host,))?.extract::<(
        Bound<'py, PyAny>,
        Bound<'py, PyAny>,
        Bound<'py, PyAny>,
    )>()?;
    REPLACE_PARAMS
        .get(py)?
        .call1((host_format, convertors, params))?
        .extract()
}

/// Like Starlette's `Host`, the name of the host with a `path` parameter gives that path on
/// the host, when the other parameters fill the host name exactly.
fn named_host_path<'py>(
    py: Python<'py>,
    mount: &HostMount<Py<PyAny>>,
    name: &str,
    path_params: Option<&Bound<'py, PyDict>>,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    let Some(params) = path_params.filter(|_| mount.name.as_deref() == Some(name)) else {
        return Ok(None);
    };
    let Some(path) = params.get_item("path")? else {
        return Ok(None);
    };
    let params = params.copy()?;
    params.del_item("path")?;
    let (host, remaining) = fill_host(py, &mount.host, params)?;
    if !remaining.is_empty() {
        return Ok(None);
    }
    URL_PATH.get(py)?.call1((path, "", host)).map(Some)
}

/// The URL path of a mounted app, or `None` when the app raises `NoMatchFound`.
/// like Starlette, the other errors of the app are raised.
fn matched<'py>(
    py: Python<'py>,
    found: PyResult<Bound<'py, PyAny>>,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    match found {
        Ok(found) => Ok(Some(found)),
        Err(error) if error.is_instance(py, NO_MATCH_FOUND.get(py)?) => Ok(None),
        Err(error) => Err(error),
    }
}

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

impl FastrAPI {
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
            let found = Self::url_path_for(mount.app.bind(py), child, path_params)
                .map(|found| found.into_bound(py));
            if let Some(found) = matched(py, found)? {
                let path = format!("{}{}", mount.path.trim_end_matches('/'), found.str()?);
                return url_path.call1((path, found.getattr(protocol)?)).map(Some);
            }
        }
        for mount in &self.host_mounts {
            if let Some(found) = named_host_path(py, mount, name, path_params)? {
                return Ok(Some(found));
            }
            let Some(child) = child_name(mount.name.as_deref(), name) else {
                continue;
            };
            // like Starlette's `Host`, a host app of any class gives its own URL paths.
            let params = path_params.map_or_else(|| Ok(PyDict::new(py)), PyDictMethods::copy)?;
            let (host, app_params) = fill_host(py, &mount.host, params)?;
            let found = mount.app.bind(py).call_method(
                intern!(py, "url_path_for"),
                (child,),
                Some(&app_params),
            );
            if let Some(found) = matched(py, found)? {
                return url_path
                    .call1((found.str()?, found.getattr(protocol)?, host))
                    .map(Some);
            }
        }
        Ok(None)
    }
}

#[pymethods]
impl FastrAPI {
    #[pyo3(signature = (name, /, **path_params))]
    fn url_path_for(
        slf: &Bound<'_, Self>,
        name: &str,
        path_params: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let app = slf.borrow();
        let routed = app
            .router
            .bind(py)
            .borrow()
            .url_path_for_name(py, name, path_params);
        let Err(err) = routed else {
            return routed;
        };
        if let Some(found) = app.mounted_url_path(py, name, path_params)? {
            return Ok(found.unbind());
        }
        for route in Self::docs_routes(slf)?.iter() {
            if route.getattr(intern!(py, "name"))?.eq(name)? {
                return Ok(route
                    .call_method(intern!(py, "url_path_for"), (name,), path_params)?
                    .unbind());
            }
        }
        Err(err)
    }
}
