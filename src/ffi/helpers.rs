//! The Python helper modules that fastrapi embeds: `fastrapi._helpers` and the dependant
//! module, and the lazy attributes that `fastrapi._helpers` installs.

use fastrapi_pyutil::imports::python_source_module;
use fastrapi_routing::dependencies::register_shared_rules;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{IntoPyDict, PyModule};

const PY_HELPERS: &str = include_str!("py/helpers.py");
const PY_DEPENDANT: &str = include_str!("py/dependant.py");
static PY_DEPENDANT_MODULE: PyOnceLock<Py<PyModule>> = PyOnceLock::new();

pub(crate) fn py_dependant(py: Python<'_>) -> PyResult<Bound<'_, PyModule>> {
    PY_DEPENDANT_MODULE
        .get_or_try_init(py, || {
            let module = python_source_module(
                py,
                PY_DEPENDANT,
                c"fastrapi/dependencies/_dependant.py",
                c"fastrapi.dependencies._dependant",
            )?;
            register_shared_rules(&module)?;
            Ok::<_, PyErr>(module.unbind())
        })
        .map(|module| module.bind(py).clone())
}

static PY_HELPERS_MODULE: PyOnceLock<Py<PyModule>> = PyOnceLock::new();

pub(crate) fn py_helpers(py: Python<'_>) -> PyResult<Bound<'_, PyModule>> {
    PY_HELPERS_MODULE
        .get_or_try_init(py, || {
            python_source_module(
                py,
                PY_HELPERS,
                c"fastrapi/_helpers.py",
                c"fastrapi._helpers",
            )
            .map(Bound::unbind)
        })
        .map(|module| module.bind(py).clone())
}

/// Starlette's `WSGIMiddleware`, whose module warns on import.
pub(crate) const WSGI_MIDDLEWARE: (&str, &str) = ("WSGIMiddleware", "starlette.middleware.wsgi");
/// Starlette's `TestClient`, whose module warns on import when only `httpx` is installed.
pub(crate) const TEST_CLIENT: (&str, &str) = ("TestClient", "starlette.testclient");

/// Whether `dir()` of a module lists its lazy attributes.
#[derive(Clone, Copy)]
pub(crate) enum Listing {
    Listed,
    /// for names that FastAPI does not have, which stay importable.
    Hidden,
}

/// Adds the `(name, source module)` attributes to `module`, imported on first use.
pub(crate) fn add_lazy_attributes(
    module: &Bound<'_, PyModule>,
    sources: &[(&str, &str)],
    listing: Listing,
) -> PyResult<()> {
    let py = module.py();
    py_helpers(py)?.getattr("install_lazy_attributes")?.call1((
        module,
        sources.iter().copied().into_py_dict(py)?,
        matches!(listing, Listing::Listed),
    ))?;
    Ok(())
}
