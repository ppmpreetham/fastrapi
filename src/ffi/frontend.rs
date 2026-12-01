//! The frontend mounts of `app.frontend()` and `router.frontend()`: a static frontend build
//! that is served after the other routes.

use pyo3::exceptions::{PyRuntimeError, PyUserWarning, PyValueError};
use pyo3::intern;
use pyo3::prelude::*;
use smart_default::SmartDefault;
use std::env::var_os;
use std::ffi::CString;
use std::path::{Path, PathBuf};

#[pyclass(frozen, new = "from_fields", get_all, from_py_object, eq)]
#[derive(SmartDefault, Clone, Debug, PartialEq, Eq)]
pub struct FrontendMount {
    pub path: String,
    pub directory: PathBuf,
    #[default(Some("auto".to_string()))]
    pub fallback: Option<String>,
    #[default(true)]
    pub check_dir: bool,
}

impl FrontendMount {
    /// A frontend mount at `path`. Like FastAPI, it checks the directory and the fallback file.
    pub(crate) fn new(
        py: Python<'_>,
        mut path: String,
        directory: PathBuf,
        fallback: Option<String>,
        check_dir: CheckDir,
    ) -> PyResult<Self> {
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
        Ok(Self {
            path,
            directory,
            fallback,
            check_dir,
        })
    }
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

/// The real path of `path`, as Python's `os.path.realpath` gives it.
fn realpath(py: Python<'_>, path: &Path) -> PyResult<String> {
    py.import(intern!(py, "os.path"))?
        .call_method1(intern!(py, "realpath"), (path,))?
        .extract()
}
