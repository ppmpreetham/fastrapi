//! This module contains the `StaticFiles` class.
//! The class sends files from a directory or from Python packages.
//! Some methods send the call to the starlette `StaticFiles` class.

use fastrapi_pyutil::cached_py_import;
use pyo3::exceptions::{PyAssertionError, PyRuntimeError};
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyDict, PyString, PyTuple};
use std::path::{Path, PathBuf};

cached_py_import!(
    STARLETTE_STATIC_FILES,
    "starlette.staticfiles",
    "StaticFiles"
);

#[pyclass(frozen, subclass, name = "StaticFiles", from_py_object, eq)]
pub struct PyStaticFiles {
    #[pyo3(get)]
    pub directory: Option<String>,
    #[pyo3(get)]
    pub directories: Vec<String>,
    #[pyo3(get)]
    pub html: bool,
    #[pyo3(get)]
    pub check_dir: bool,
    #[pyo3(get)]
    pub follow_symlink: bool,
    /// The Starlette `StaticFiles` the methods are sent to, built on first use.
    delegate: PyOnceLock<Py<PyAny>>,
}

impl Clone for PyStaticFiles {
    fn clone(&self) -> Self {
        Self {
            directory: self.directory.clone(),
            directories: self.directories.clone(),
            html: self.html,
            check_dir: self.check_dir,
            follow_symlink: self.follow_symlink,
            delegate: PyOnceLock::new(),
        }
    }
}

impl PartialEq for PyStaticFiles {
    fn eq(&self, other: &Self) -> bool {
        self.directory == other.directory
            && self.directories == other.directories
            && self.html == other.html
            && self.check_dir == other.check_dir
            && self.follow_symlink == other.follow_symlink
    }
}

impl Eq for PyStaticFiles {}

impl PyStaticFiles {
    fn delegate<'py>(&self, py: Python<'py>) -> PyResult<&Bound<'py, PyAny>> {
        self.delegate
            .get_or_try_init(py, || {
                let kwargs = PyDict::new(py);
                kwargs.set_item(intern!(py, "directory"), &self.directory)?;
                kwargs.set_item(intern!(py, "html"), self.html)?;
                kwargs.set_item(intern!(py, "check_dir"), self.check_dir)?;
                kwargs.set_item(intern!(py, "follow_symlink"), self.follow_symlink)?;
                let delegate = STARLETTE_STATIC_FILES.get(py)?.call((), Some(&kwargs))?;
                delegate.setattr(intern!(py, "all_directories"), &self.directories)?;
                Ok(delegate.unbind())
            })
            .map(|delegate| delegate.bind(py))
    }
}

/// Runs Starlette's `StaticFiles` method `name`: on the delegate for a `StaticFiles`, and on
/// the instance itself for a subclass, so that the methods it overrides are called.
fn call_starlette<'py>(
    slf: &Bound<'py, PyStaticFiles>,
    name: &Bound<'py, PyString>,
    args: &Bound<'py, PyTuple>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = slf.py();
    if slf.is_exact_instance_of::<PyStaticFiles>() {
        return slf.get().delegate(py)?.call_method1(name, args);
    }
    // like Starlette's `__init__`, the instance gets the attributes that its methods read.
    if !slf.hasattr(intern!(py, "all_directories"))? {
        slf.setattr(intern!(py, "all_directories"), &slf.get().directories)?;
        slf.setattr(intern!(py, "config_checked"), false)?;
    }
    STARLETTE_STATIC_FILES
        .get(py)?
        .getattr(name)?
        .call_method1(intern!(py, "__get__"), (slf,))?
        .call1(args)
}

#[pymethods]
impl PyStaticFiles {
    #[new]
    #[pyo3(signature = (*, directory=None, packages=None, html=false, check_dir=true, follow_symlink=false))]
    fn new(
        directory: Option<PathBuf>,
        packages: Option<Py<PyAny>>,
        html: bool,
        check_dir: bool,
        follow_symlink: bool,
    ) -> PyResult<Self> {
        // like Starlette, the directory is any `os.PathLike` or `str`, and it is optional.
        let directory = directory.map(|directory| directory.to_string_lossy().into_owned());
        let directories = resolve_directories(directory.clone(), packages)?;
        if check_dir
            && let Some(directory) = &directory
            && !Path::new(directory).is_dir()
        {
            return Err(PyRuntimeError::new_err(format!(
                "Directory '{directory}' does not exist"
            )));
        }
        Ok(Self {
            directory,
            directories,
            html,
            check_dir,
            follow_symlink,
            delegate: PyOnceLock::new(),
        })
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
