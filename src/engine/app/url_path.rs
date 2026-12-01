//! The URL paths of the names that the mounts of the `FastrAPI` application class serve.

use crate::engine::config::FastrAPI;
use fastrapi_pyutil::cached_py_import;
use pyo3::prelude::*;
use pyo3::types::{PyAny, PyDict};
use pyo3::{Bound, intern};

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
