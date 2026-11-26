//! The classification of a Python value into the kind of JSON value it becomes.

use crate::cached_py_import;
use crate::lazy::LazyPyAttr;
use crate::type_cache::TypeCache;
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::PyMemoryView;
use pyo3::types::{
    PyAny, PyBool, PyByteArray, PyBytes, PyDict, PyFloat, PyFrozenSet, PyInt, PyList, PySet,
    PyString, PyTuple,
};
use pyo3::{Bound, intern};
use std::sync::LazyLock;

cached_py_import!(ENUM_TYPE, "enum", "Enum");
cached_py_import!(DATACLASSES_ASDICT, "dataclasses", "asdict");
cached_py_import!(GENERATOR_TYPE, "types", "GeneratorType");
cached_py_import!(DEQUE_TYPE, "collections", "deque");
cached_py_import!(DECIMAL_TYPE, "decimal", "Decimal");
cached_py_import!(UUID_TYPE, "uuid", "UUID");
cached_py_import!(PURE_PATH_TYPE, "pathlib", "PurePath");
cached_py_import!(IP_ADDRESS_BASE, "ipaddress", "_IPAddressBase");
cached_py_import!(VARS, "builtins", "vars");

static BY_ALIAS: PyOnceLock<Py<PyDict>> = PyOnceLock::new();

pub(super) fn by_alias(py: Python<'_>) -> Option<&Bound<'_, PyDict>> {
    BY_ALIAS
        .get_or_try_init(py, || {
            let options = PyDict::new(py);
            options.set_item(intern!(py, "by_alias"), true)?;
            Ok::<_, PyErr>(options.unbind())
        })
        .ok()
        .map(|options| options.bind(py))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SerializationHint {
    #[default]
    Unknown,
    PydanticModel,
    Dataclass,
    PlainDict,
}

#[inline]
pub fn is_enum_instance(py: Python<'_>, value: &Bound<'_, PyAny>) -> bool {
    ENUM_TYPE.is_instance(py, value)
}

#[inline]
pub fn dataclasses_asdict(py: Python<'_>) -> Option<&Bound<'_, PyAny>> {
    DATACLASSES_ASDICT.get(py).ok()
}

#[derive(Clone, Copy, Debug)]
pub enum PyJsonKind<'a, 'py> {
    None,
    Dict(&'a Bound<'py, PyDict>),
    List(&'a Bound<'py, PyList>),
    Tuple(&'a Bound<'py, PyTuple>),
    Set(&'a Bound<'py, PySet>),
    FrozenSet(&'a Bound<'py, PyFrozenSet>),
    Str(&'a Bound<'py, PyString>),
    Bool(&'a Bound<'py, PyBool>),
    Int(&'a Bound<'py, PyInt>),
    Float(&'a Bound<'py, PyFloat>),
    Bytes(&'a Bound<'py, PyBytes>),
    ByteArray(&'a Bound<'py, PyByteArray>),
    MemoryView,
    PydanticModel,
    Dataclass,
    HasIsoformat,
    Timedelta,
    UuidOrDecimal,
    Decimal,
    Path,
    IpAddress,
    Enum,
    Iterable,
    Object,
    FallbackStr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ObjKind {
    PydanticModel,
    Dataclass,
    HasIsoformat,
    Timedelta,
    Enum,
    UuidOrDecimal,
    Decimal,
    Path,
    IpAddress,
    Iterable,
    StrSubclass,
    IntSubclass,
    FloatSubclass,
    Object,
    FallbackStr,
}

static OBJ_KIND_CACHE: LazyLock<TypeCache<ObjKind>> = LazyLock::new(|| TypeCache::new(256, 1024));

#[inline]
fn classify_object_kind(py: Python<'_>, value: &Bound<'_, PyAny>) -> ObjKind {
    OBJ_KIND_CACHE.get_or_probe(value.get_type(), |_| probe_object_kind(py, value))
}

fn probe_object_kind(py: Python<'_>, value: &Bound<'_, PyAny>) -> ObjKind {
    let instance_of = |class: &LazyPyAttr| class.is_instance(py, value);
    if instance_of(&GENERATOR_TYPE) || instance_of(&DEQUE_TYPE) {
        return ObjKind::Iterable;
    }

    if let Ok(has_model_dump) = value.hasattr(intern!(py, "model_dump_json"))
        && has_model_dump
    {
        return ObjKind::PydanticModel;
    }

    if let Ok(has_dataclass) = value.hasattr(intern!(py, "__dataclass_fields__"))
        && has_dataclass
    {
        return ObjKind::Dataclass;
    }

    if let Ok(has_isoformat) = value.hasattr(intern!(py, "isoformat"))
        && has_isoformat
    {
        return ObjKind::HasIsoformat;
    }

    if let Ok(total_seconds) = value.hasattr(intern!(py, "total_seconds"))
        && total_seconds
    {
        return ObjKind::Timedelta;
    }

    if is_enum_instance(py, value) {
        return ObjKind::Enum;
    }
    if value.is_instance_of::<PyString>() {
        return ObjKind::StrSubclass;
    }
    if value.is_instance_of::<PyInt>() {
        return ObjKind::IntSubclass;
    }
    if value.is_instance_of::<PyFloat>() {
        return ObjKind::FloatSubclass;
    }

    if instance_of(&DECIMAL_TYPE) {
        return ObjKind::Decimal;
    }
    if instance_of(&UUID_TYPE) {
        return ObjKind::UuidOrDecimal;
    }
    if instance_of(&PURE_PATH_TYPE) {
        return ObjKind::Path;
    }
    if instance_of(&IP_ADDRESS_BASE) {
        return ObjKind::IpAddress;
    }

    let is_pydantic_type = value
        .get_type()
        .module()
        .is_ok_and(|module| module.to_str().unwrap_or_default().starts_with("pydantic"));
    if is_pydantic_type {
        ObjKind::FallbackStr
    } else {
        ObjKind::Object
    }
}

/// The fields of a plain object: `dict(value)`, else `vars(value)`.
/// like `jsonable_encoder`, the error is a `ValueError` that holds both errors.
pub fn object_fields<'py>(
    py: Python<'py>,
    value: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    py.get_type::<PyDict>()
        .call1((value,))
        .or_else(|dict_error| {
            VARS.get(py)?
                .call1((value,))
                .map_err(|vars_error| unencodable_error(py, dict_error, vars_error))
        })
}

#[cold]
fn unencodable_error(py: Python<'_>, dict_error: PyErr, vars_error: PyErr) -> PyErr {
    let error = PyList::new(
        py,
        [
            dict_error.into_value(py),
            vars_error.clone_ref(py).into_value(py),
        ],
    )
    .map_or_else(
        |error| error,
        |errors| PyValueError::new_err((errors.unbind(),)),
    );
    error.set_cause(py, Some(vars_error));
    error
}

pub(super) fn decimal_number<'py>(
    py: Python<'py>,
    value: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let exponent = value
        .call_method0(intern!(py, "as_tuple"))?
        .getattr(intern!(py, "exponent"))?;
    let builtins = py.import(intern!(py, "builtins"))?;
    let target = if exponent
        .extract::<i64>()
        .is_ok_and(|exponent| exponent >= 0)
    {
        "int"
    } else {
        "float"
    };
    builtins.getattr(target)?.call1((value,))
}

#[inline]
#[must_use]
pub fn classify_py_value<'a, 'py>(
    py: Python<'py>,
    value: &'a Bound<'py, PyAny>,
) -> PyJsonKind<'a, 'py> {
    if value.is_none() {
        return PyJsonKind::None;
    }

    if let Ok(s) = value.cast_exact::<PyString>() {
        return PyJsonKind::Str(s);
    }
    if let Ok(i) = value.cast_exact::<PyInt>() {
        return PyJsonKind::Int(i);
    }
    if let Ok(b) = value.cast_exact::<PyBool>() {
        return PyJsonKind::Bool(b);
    }
    if let Ok(f) = value.cast_exact::<PyFloat>() {
        return PyJsonKind::Float(f);
    }
    if let Ok(d) = value.cast::<PyDict>() {
        return PyJsonKind::Dict(d);
    }
    if let Ok(l) = value.cast::<PyList>() {
        return PyJsonKind::List(l);
    }
    if let Ok(t) = value.cast::<PyTuple>() {
        return PyJsonKind::Tuple(t);
    }
    if let Ok(s) = value.cast::<PySet>() {
        return PyJsonKind::Set(s);
    }
    if let Ok(fs) = value.cast::<PyFrozenSet>() {
        return PyJsonKind::FrozenSet(fs);
    }
    if let Ok(b) = value.cast::<PyBytes>() {
        return PyJsonKind::Bytes(b);
    }
    if let Ok(b) = value.cast::<PyByteArray>() {
        return PyJsonKind::ByteArray(b);
    }

    if value.is_instance_of::<PyMemoryView>() {
        return PyJsonKind::MemoryView;
    }

    match classify_object_kind(py, value) {
        ObjKind::PydanticModel => PyJsonKind::PydanticModel,
        ObjKind::Dataclass => PyJsonKind::Dataclass,
        ObjKind::HasIsoformat => PyJsonKind::HasIsoformat,
        ObjKind::Timedelta => PyJsonKind::Timedelta,
        ObjKind::Enum => PyJsonKind::Enum,
        ObjKind::UuidOrDecimal => PyJsonKind::UuidOrDecimal,
        ObjKind::Decimal => PyJsonKind::Decimal,
        ObjKind::Path => PyJsonKind::Path,
        ObjKind::IpAddress => PyJsonKind::IpAddress,
        ObjKind::Iterable => PyJsonKind::Iterable,
        ObjKind::StrSubclass => value
            .cast::<PyString>()
            .map_or(PyJsonKind::Object, PyJsonKind::Str),
        ObjKind::IntSubclass => value
            .cast::<PyInt>()
            .map_or(PyJsonKind::Object, PyJsonKind::Int),
        ObjKind::FloatSubclass => value
            .cast::<PyFloat>()
            .map_or(PyJsonKind::Object, PyJsonKind::Float),
        ObjKind::Object => PyJsonKind::Object,
        ObjKind::FallbackStr => PyJsonKind::FallbackStr,
    }
}
