//! The Python classes `Depends` and `Security`.
//! An endpoint uses these markers to declare a dependency callable.
//! A `Security` marker can also declare OAuth2 scopes.

use fastrapi_pyutil::cached_py_import;
use pyo3::PyClassInitializer;
use pyo3::basic::CompareOp;
use pyo3::exceptions::PyTypeError;
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{IntoPyDict, PyBool, PyString, PyTuple, PyType};

cached_py_import!(DATACLASSES, "dataclasses");
cached_py_import!(FROZEN_INSTANCE_ERROR, "dataclasses", "FrozenInstanceError");

/// The field names of `Depends`, in the order of FastAPI's dataclass.
const DEPENDS_FIELDS: [&str; 3] = ["dependency", "use_cache", "scope"];
/// The field names of `Security`, in the order of FastAPI's dataclass.
const SECURITY_FIELDS: [&str; 4] = ["dependency", "use_cache", "scope", "scopes"];

static DEPENDS_SHIM: PyOnceLock<Py<PyType>> = PyOnceLock::new();
static SECURITY_SHIM: PyOnceLock<Py<PyType>> = PyOnceLock::new();

/// A frozen Python dataclass with the fields of FastAPI's marker.
/// the native class copies its `__dataclass_fields__` and `__dataclass_params__`,
/// so the `dataclasses` functions accept the native markers.
fn dataclass_shim<'py>(
    py: Python<'py>,
    cell: &'static PyOnceLock<Py<PyType>>,
    name: &str,
    fields: &[&str],
) -> PyResult<&'py Bound<'py, PyType>> {
    cell.get_or_try_init(py, || {
        let dataclasses = DATACLASSES.get(py)?;
        let field = dataclasses.getattr(intern!(py, "field"))?;
        let annotation = py.get_type::<PyAny>().into_any();
        let specs = fields
            .iter()
            .map(|&field_name| {
                let default = if field_name == "use_cache" {
                    PyBool::new(py, true).to_owned().into_any()
                } else {
                    py.None().into_bound(py)
                };
                let spec = field.call((), Some(&[("default", default)].into_py_dict(py)?))?;
                PyTuple::new(
                    py,
                    [
                        PyString::new(py, field_name).into_any(),
                        annotation.clone(),
                        spec,
                    ],
                )
            })
            .collect::<PyResult<Vec<_>>>()?;
        dataclasses
            .getattr(intern!(py, "make_dataclass"))?
            .call((name, specs), Some(&[("frozen", true)].into_py_dict(py)?))?
            .cast_into::<PyType>()
            .map(Bound::unbind)
            .map_err(PyErr::from)
    })
    .map(|shim| shim.bind(py))
}

/// The `FrozenInstanceError` a frozen dataclass raises on assignment or deletion.
#[cold]
fn frozen_error(py: Python<'_>, verb: &str, name: &str) -> PyErr {
    FROZEN_INSTANCE_ERROR
        .get(py)
        .and_then(|class| class.call1((format!("cannot {verb} field '{name}'"),)))
        .map_or_else(|error| error, PyErr::from_value)
}

/// like FastAPI's `Depends()` and `Security()` functions, only `dependency` is positional.
fn check_positional(name: &str, extra: &Bound<'_, PyTuple>) -> PyResult<()> {
    if extra.is_empty() {
        return Ok(());
    }
    Err(PyTypeError::new_err(format!(
        "{name}() takes from 0 to 1 positional arguments but {} were given",
        extra.len() + 1
    )))
}

/// `True`, the default of `use_cache`.
fn default_use_cache() -> Py<PyAny> {
    Python::attach(|py| PyBool::new(py, true).to_owned().into_any().unbind())
}

/// Declare a FastAPI dependency.
///
/// It takes a single "dependable" callable (like a function).
///
/// Don't call it directly, FastAPI will call it for you.
///
/// Read more about it in the
/// [FastAPI docs for Dependencies](https://fastapi.tiangolo.com/tutorial/dependencies/).
///
/// **Example**
///
/// ```python
/// from typing import Annotated
///
/// from fastrapi import Depends, FastAPI
///
/// app = FastAPI()
///
///
/// async def common_parameters(q: str | None = None, skip: int = 0, limit: int = 100):
///     return {"q": q, "skip": skip, "limit": limit}
///
///
/// @app.get("/items/")
/// async def read_items(commons: Annotated[dict, Depends(common_parameters)]):
///     return commons
/// ```
#[pyclass(name = "Depends", subclass, get_all, from_py_object)]
#[derive(Clone)]
pub struct PyDepends {
    pub dependency: Option<Py<PyAny>>,
    pub use_cache: Py<PyAny>,
    pub scope: Option<Py<PyAny>>,
}

impl PyDepends {
    #[must_use]
    pub const fn new(
        dependency: Option<Py<PyAny>>,
        use_cache: Py<PyAny>,
        scope: Option<Py<PyAny>>,
    ) -> Self {
        Self {
            dependency,
            use_cache,
            scope,
        }
    }

    fn fields<'py>(&self, py: Python<'py>) -> [Bound<'py, PyAny>; 3] {
        [
            optional(py, self.dependency.as_ref()),
            self.use_cache.bind(py).clone(),
            optional(py, self.scope.as_ref()),
        ]
    }
}

fn optional<'py>(py: Python<'py>, value: Option<&Py<PyAny>>) -> Bound<'py, PyAny> {
    value.map_or_else(|| py.None().into_bound(py), |value| value.bind(py).clone())
}

fn fields_repr(name: &str, names: &[&str], values: &[Bound<'_, PyAny>]) -> PyResult<String> {
    let mut out = format!("{name}(");
    for (index, (field, value)) in names.iter().zip(values).enumerate() {
        if index > 0 {
            out.push_str(", ");
        }
        out.push_str(field);
        out.push('=');
        out.push_str(value.repr()?.to_str()?);
    }
    out.push(')');
    Ok(out)
}

fn fields_eq<'py>(
    slf: &Bound<'py, PyAny>,
    other: &Bound<'py, PyAny>,
    op: CompareOp,
    fields: impl Fn(&Bound<'py, PyAny>) -> PyResult<Bound<'py, PyTuple>>,
) -> PyResult<Py<PyAny>> {
    let py = slf.py();
    if !matches!(op, CompareOp::Eq | CompareOp::Ne) || !other.get_type().is(slf.get_type()) {
        return Ok(py.NotImplemented());
    }
    let equal = fields(slf)?.eq(fields(other)?)?;
    Ok(PyBool::new(py, equal == matches!(op, CompareOp::Eq))
        .to_owned()
        .into_any()
        .unbind())
}

fn depends_tuple<'py>(value: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyTuple>> {
    let depends = value.cast::<PyDepends>()?.borrow();
    PyTuple::new(value.py(), depends.fields(value.py()))
}

fn security_fields<'py>(value: &Bound<'py, PyAny>) -> PyResult<[Bound<'py, PyAny>; 4]> {
    let py = value.py();
    let security = value.cast::<PySecurity>()?;
    let [dependency, use_cache, scope] = security.as_super().borrow().fields(py);
    let scopes = optional(py, security.borrow().scopes.as_ref());
    Ok([dependency, use_cache, scope, scopes])
}

fn security_tuple<'py>(value: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyTuple>> {
    PyTuple::new(value.py(), security_fields(value)?)
}

#[pymethods]
impl PyDepends {
    #[new]
    #[pyo3(
        signature = (dependency=None, *extra, use_cache=default_use_cache(), scope=None),
        text_signature = "(dependency=None, *, use_cache=True, scope=None)"
    )]
    fn py_new(
        dependency: Option<Py<PyAny>>,
        extra: &Bound<'_, PyTuple>,
        use_cache: Py<PyAny>,
        scope: Option<Py<PyAny>>,
    ) -> PyResult<Self> {
        check_positional("Depends", extra)?;
        Ok(Self::new(dependency, use_cache, scope))
    }

    #[classattr]
    fn __dataclass_fields__(py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
        dataclass_shim(py, &DEPENDS_SHIM, "Depends", &DEPENDS_FIELDS)?
            .getattr(intern!(py, "__dataclass_fields__"))
    }

    #[classattr]
    fn __dataclass_params__(py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
        dataclass_shim(py, &DEPENDS_SHIM, "Depends", &DEPENDS_FIELDS)?
            .getattr(intern!(py, "__dataclass_params__"))
    }

    #[classattr]
    fn __match_args__(py: Python<'_>) -> PyResult<Bound<'_, PyTuple>> {
        PyTuple::new(py, DEPENDS_FIELDS)
    }

    fn __setattr__(&self, py: Python<'_>, name: &str, _value: &Bound<'_, PyAny>) -> PyResult<()> {
        Err(frozen_error(py, "assign to", name))
    }

    fn __delattr__(&self, py: Python<'_>, name: &str) -> PyResult<()> {
        Err(frozen_error(py, "delete", name))
    }

    fn __repr__(slf: &Bound<'_, Self>) -> PyResult<String> {
        let name = slf.get_type().qualname()?;
        let values = slf.borrow().fields(slf.py());
        fields_repr(name.to_str()?, &DEPENDS_FIELDS, &values)
    }

    fn __richcmp__(
        slf: &Bound<'_, Self>,
        other: &Bound<'_, PyAny>,
        op: CompareOp,
    ) -> PyResult<Py<PyAny>> {
        fields_eq(slf.as_any(), other, op, depends_tuple)
    }

    fn __hash__(slf: &Bound<'_, Self>) -> PyResult<isize> {
        depends_tuple(slf.as_any())?.hash()
    }

    const fn __copy__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    #[pyo3(signature = (_memo))]
    const fn __deepcopy__<'py>(
        slf: PyRef<'py, Self>,
        _memo: &Bound<'py, PyAny>,
    ) -> PyRef<'py, Self> {
        slf
    }
}

/// Declare a FastAPI Security dependency.
///
/// The only difference with a regular dependency is that it can declare OAuth2
/// scopes that will be integrated with OpenAPI and the automatic UI docs (by default
/// at `/docs`).
///
/// It takes a single "dependable" callable (like a function).
///
/// Don't call it directly, FastAPI will call it for you.
///
/// Read more about it in the
/// [FastAPI docs for Security](https://fastapi.tiangolo.com/tutorial/security/) and
/// in the
/// [FastAPI docs for OAuth2 scopes](https://fastapi.tiangolo.com/advanced/security/oauth2-scopes/).
///
/// **Example**
///
/// ```python
/// from typing import Annotated
///
/// from fastrapi import Security, FastAPI
///
/// from .db import User
/// from .security import get_current_active_user
///
/// app = FastAPI()
///
/// @app.get("/users/me/items/")
/// async def read_own_items(
///     current_user: Annotated[User, Security(get_current_active_user, scopes=["items"])]
/// ):
///     return [{"item_id": "Foo", "owner": current_user.username}]
/// ```
#[pyclass(name = "Security", extends = PyDepends, get_all, from_py_object)]
#[derive(Clone)]
pub struct PySecurity {
    pub scopes: Option<Py<PyAny>>,
}

#[pymethods]
impl PySecurity {
    #[new]
    #[pyo3(
        signature = (dependency=None, *extra, scopes=None, use_cache=default_use_cache(), scope=None),
        text_signature = "(dependency=None, *, scopes=None, use_cache=True)"
    )]
    fn new(
        dependency: Option<Py<PyAny>>,
        extra: &Bound<'_, PyTuple>,
        scopes: Option<Py<PyAny>>,
        use_cache: Py<PyAny>,
        scope: Option<Py<PyAny>>,
    ) -> PyResult<PyClassInitializer<Self>> {
        check_positional("Security", extra)?;
        Ok(
            PyClassInitializer::from(PyDepends::new(dependency, use_cache, scope))
                .add_subclass(Self { scopes }),
        )
    }

    #[classattr]
    fn __dataclass_fields__(py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
        dataclass_shim(py, &SECURITY_SHIM, "Security", &SECURITY_FIELDS)?
            .getattr(intern!(py, "__dataclass_fields__"))
    }

    #[classattr]
    fn __dataclass_params__(py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
        dataclass_shim(py, &SECURITY_SHIM, "Security", &SECURITY_FIELDS)?
            .getattr(intern!(py, "__dataclass_params__"))
    }

    #[classattr]
    fn __match_args__(py: Python<'_>) -> PyResult<Bound<'_, PyTuple>> {
        PyTuple::new(py, SECURITY_FIELDS)
    }

    fn __repr__(slf: &Bound<'_, Self>) -> PyResult<String> {
        let name = slf.get_type().qualname()?;
        let values = security_fields(slf.as_any())?;
        fields_repr(name.to_str()?, &SECURITY_FIELDS, &values)
    }

    fn __richcmp__(
        slf: &Bound<'_, Self>,
        other: &Bound<'_, PyAny>,
        op: CompareOp,
    ) -> PyResult<Py<PyAny>> {
        fields_eq(slf.as_any(), other, op, security_tuple)
    }

    fn __hash__(slf: &Bound<'_, Self>) -> PyResult<isize> {
        security_tuple(slf.as_any())?.hash()
    }
}
