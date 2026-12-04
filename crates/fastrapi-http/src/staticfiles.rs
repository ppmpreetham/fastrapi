//! This module contains the `StaticFiles` class.
//! The class sends files from a directory or from Python packages.
//! The methods are the starlette `StaticFiles` methods, which read the attributes that
//! `__init__` sets on the instance.

use fastrapi_pyutil::arguments::ensure_positional_count;
use fastrapi_pyutil::cached_py_import;
use pyo3::exceptions::{PyAssertionError, PyRuntimeError};
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyString, PyTuple};
use std::path::{Path, PathBuf};

cached_py_import!(
    STARLETTE_STATIC_FILES,
    "starlette.staticfiles",
    "StaticFiles"
);

/// The `StaticFiles` class. Like Starlette's, the instance keeps its settings in the attributes
/// that `__init__` sets, and the native file server reads them when the server starts.
#[pyclass(frozen, subclass, dict, name = "StaticFiles")]
pub struct PyStaticFiles;

/// The settings of a native static file mount, read from a `StaticFiles` instance.
pub struct StaticSettings {
    pub directories: Vec<String>,
    pub html: bool,
    pub follow_symlink: bool,
}

impl PyStaticFiles {
    /// Reads the settings from the instance attributes, so that the changes made to them before
    /// the server starts are used. A later change has no effect. It gives `None` for an instance
    /// without a directory, which then runs Starlette's code.
    pub fn settings(slf: &Bound<'_, Self>) -> PyResult<Option<StaticSettings>> {
        let py = slf.py();
        if slf.getattr(intern!(py, "directory"))?.is_none() {
            return Ok(None);
        }
        let directories = slf
            .getattr(intern!(py, "all_directories"))?
            .extract::<Vec<PathBuf>>()?
            .into_iter()
            .map(|directory| directory.to_string_lossy().into_owned())
            .collect();
        Ok(Some(StaticSettings {
            directories,
            html: slf.getattr(intern!(py, "html"))?.is_truthy()?,
            follow_symlink: slf.getattr(intern!(py, "follow_symlink"))?.is_truthy()?,
        }))
    }
}

/// Runs Starlette's `StaticFiles` method `name` on the instance, so that the methods a
/// subclass overrides are called.
fn call_starlette<'py>(
    slf: &Bound<'py, PyStaticFiles>,
    name: &Bound<'py, PyString>,
    args: &Bound<'py, PyTuple>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = slf.py();
    STARLETTE_STATIC_FILES
        .get(py)?
        .getattr(name)?
        .call_method1(intern!(py, "__get__"), (slf,))?
        .call1(args)
}

#[pymethods]
impl PyStaticFiles {
    // `__new__` takes any arguments, so that `__init__` rejects them with Starlette's message
    // and a subclass `__init__` can take its own.
    #[new]
    #[pyo3(
        signature = (*_args, **_kwargs),
        text_signature = "(*, directory=None, packages=None, html=False, check_dir=True, follow_symlink=False)"
    )]
    const fn new(_args: &Bound<'_, PyTuple>, _kwargs: Option<&Bound<'_, PyDict>>) -> Self {
        Self
    }

    /// Like Starlette's `__init__`, sets the attributes that the methods read.
    #[pyo3(signature = (*args, directory=None, packages=None, html=None, check_dir=None, follow_symlink=None))]
    fn __init__(
        slf: &Bound<'_, Self>,
        args: &Bound<'_, PyTuple>,
        directory: Option<PathBuf>,
        packages: Option<Bound<'_, PyAny>>,
        html: Option<bool>,
        check_dir: Option<bool>,
        follow_symlink: Option<bool>,
    ) -> PyResult<()> {
        let py = slf.py();
        let keywords = [
            directory.is_some(),
            packages.is_some(),
            html.is_some(),
            check_dir.is_some(),
            follow_symlink.is_some(),
        ]
        .into_iter()
        .filter(|given| *given)
        .count();
        ensure_positional_count("StaticFiles.__init__", (1, 1), 1 + args.len(), keywords)?;
        // like Starlette, the directory is any `os.PathLike` or `str`, and it is optional.
        let directory = directory.map(|directory| directory.to_string_lossy().into_owned());
        slf.setattr(intern!(py, "directory"), &directory)?;
        slf.setattr(intern!(py, "packages"), &packages)?;
        slf.setattr(
            intern!(py, "all_directories"),
            slf.call_method1(intern!(py, "get_directories"), (&directory, packages))?,
        )?;
        slf.setattr(intern!(py, "html"), html.unwrap_or_default())?;
        slf.setattr(intern!(py, "config_checked"), false)?;
        slf.setattr(
            intern!(py, "follow_symlink"),
            follow_symlink.unwrap_or_default(),
        )?;
        if check_dir.unwrap_or(true)
            && let Some(directory) = directory
            && !Path::new(&directory).is_dir()
        {
            return Err(PyRuntimeError::new_err(format!(
                "Directory '{directory}' does not exist"
            )));
        }
        Ok(())
    }

    fn __call__<'py>(
        slf: &Bound<'py, Self>,
        scope: &Bound<'py, PyAny>,
        receive: &Bound<'py, PyAny>,
        send: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = slf.py();
        call_starlette(
            slf,
            intern!(py, "__call__"),
            &PyTuple::new(py, [scope, receive, send])?,
        )
    }

    /// Given `directory` and `packages` arguments, return a list of all the
    /// directories that should be used for serving static files from.
    #[pyo3(signature = (directory=None, packages=None))]
    fn get_directories(
        &self,
        directory: Option<String>,
        packages: Option<Py<PyAny>>,
    ) -> PyResult<Vec<String>> {
        resolve_directories(directory, packages)
    }

    /// Given the ASGI scope, return the `path` string to serve up,
    /// with OS specific path separators, and any '..', '.' components removed.
    fn get_path<'py>(
        slf: &Bound<'py, Self>,
        scope: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = slf.py();
        call_starlette(slf, intern!(py, "get_path"), &PyTuple::new(py, [scope])?)
    }

    fn lookup_path<'py>(
        slf: &Bound<'py, Self>,
        path: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = slf.py();
        call_starlette(slf, intern!(py, "lookup_path"), &PyTuple::new(py, [path])?)
    }

    /// Returns an HTTP response, given the incoming path, method and request headers.
    fn get_response<'py>(
        slf: &Bound<'py, Self>,
        path: &Bound<'py, PyAny>,
        scope: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = slf.py();
        call_starlette(
            slf,
            intern!(py, "get_response"),
            &PyTuple::new(py, [path, scope])?,
        )
    }

    #[pyo3(signature = (full_path, stat_result, scope, status_code=200))]
    fn file_response<'py>(
        slf: &Bound<'py, Self>,
        full_path: &Bound<'py, PyAny>,
        stat_result: &Bound<'py, PyAny>,
        scope: &Bound<'py, PyAny>,
        status_code: u16,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = slf.py();
        let status_code = status_code.into_pyobject(py)?.into_any();
        call_starlette(
            slf,
            intern!(py, "file_response"),
            &PyTuple::new(py, [full_path, stat_result, scope, &status_code])?,
        )
    }

    /// Perform a one-off configuration check that StaticFiles is actually
    /// pointed at a directory, so that we can raise loud errors rather than
    /// just returning 404 responses.
    fn check_config<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        let py = slf.py();
        call_starlette(slf, intern!(py, "check_config"), &PyTuple::empty(py))
    }

    /// Given the request and response headers, return `True` if an HTTP
    /// "Not Modified" response could be returned instead.
    fn is_not_modified<'py>(
        slf: &Bound<'py, Self>,
        response_headers: &Bound<'py, PyAny>,
        request_headers: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = slf.py();
        call_starlette(
            slf,
            intern!(py, "is_not_modified"),
            &PyTuple::new(py, [response_headers, request_headers])?,
        )
    }
}

fn resolve_directories(
    directory: Option<String>,
    packages: Option<Py<PyAny>>,
) -> PyResult<Vec<String>> {
    let mut directories = directory.into_iter().collect::<Vec<_>>();
    let Some(packages) = packages else {
        return Ok(directories);
    };
    Python::attach(|py| {
        for item in packages.bind(py).try_iter()? {
            let item = item?;
            let (package, statics_dir) = match item.cast::<PyTuple>() {
                Ok(pair) => (
                    pair.get_item(0)?.extract::<String>()?,
                    pair.get_item(1)?.extract::<String>()?,
                ),
                Err(_) => (item.extract::<String>()?, "statics".to_owned()),
            };
            let origin = py
                .import("importlib.util")?
                .call_method1(intern!(py, "find_spec"), (&package,))?
                .getattr(intern!(py, "origin"))
                .ok()
                .filter(|origin| !origin.is_none())
                .ok_or_else(|| {
                    PyAssertionError::new_err(format!("Package '{package}' could not be found."))
                })?;
            let os_path = py.import("os.path")?;
            let joined = os_path.call_method1(intern!(py, "join"), (origin, "..", &statics_dir))?;
            let package_directory: String = os_path
                .call_method1(intern!(py, "normpath"), (joined,))?
                .extract()?;
            if !Path::new(&package_directory).is_dir() {
                return Err(PyAssertionError::new_err(format!(
                    "Directory ''{statics_dir}'' in package '{package}' could not be found."
                )));
            }
            directories.push(package_directory);
        }
        Ok(directories)
    })
}
