//! Converts values between Python objects and the values of the `pydantic-core-kernel` crate.
//! The kernel modules share these conversions in both directions.

use fastrapi_pyutil::cached_py_import;
use fastrapi_pyutil::json::cached_key;
use pydantic_core_kernel::{Int, Value};
use pyo3::prelude::*;
use pyo3::types::{
    PyBool, PyBytes, PyDate, PyDateTime, PyDelta, PyDict, PyFloat, PyInt, PyList, PyString, PyTime,
    PyTuple, PyTzInfo,
};
use serde_json::{Number, Value as Json};

/// A plain Python value (`None`, `bool`, `int`, `float`, `str`, or a list or tuple of them) as JSON.
pub(crate) fn plain_json(obj: &Bound<'_, PyAny>) -> Option<Json> {
    if obj.is_none() {
        return Some(Json::Null);
    }
    if let Ok(flag) = obj.cast::<PyBool>() {
        return Some(flag.is_true().into());
    }
    if let Ok(number) = obj.cast::<PyInt>() {
        return number
            .extract::<i64>()
            .map(Into::into)
            .or_else(|_| number.extract::<u64>().map(Into::into))
            .ok();
    }
    if let Ok(number) = obj.cast::<PyFloat>() {
        return Number::from_f64(number.value()).map(Json::Number);
    }
    if let Ok(text) = obj.cast::<PyString>() {
        return Some(text.to_str().ok()?.into());
    }
    let items = obj
        .cast::<PyList>()
        .map(|list| list.iter().collect::<Vec<_>>())
        .or_else(|_| obj.cast::<PyTuple>().map(|tuple| tuple.iter().collect()))
        .ok()?;
    items
        .iter()
        .map(plain_json)
        .collect::<Option<_>>()
        .map(Json::Array)
}

/// A kernel value as the Python object that pydantic gives for it.
pub(crate) fn value_to_py(py: Python<'_>, value: &Value) -> Option<Py<PyAny>> {
    Some(match value {
        Value::Null => py.None(),
        Value::Bool(b) => PyBool::new(py, *b).to_owned().unbind().into_any(),
        Value::Int(i) => match i {
            Int::I64(v) => PyInt::new(py, *v).unbind().into_any(),
            Int::Big(big) => py
                .import("builtins")
                .ok()?
                .call_method1(pyo3::intern!(py, "int"), (big.to_string(),))
                .ok()?
                .unbind(),
        },
        Value::Float(f) => PyFloat::new(py, *f).unbind().into_any(),
        Value::Str(s) => PyString::new(py, s).unbind().into_any(),
        Value::Bytes(b) => PyBytes::new(py, b).unbind().into_any(),
        Value::Array(items) => {
            let mut converted = Vec::with_capacity(items.len());
            for item in items {
                converted.push(value_to_py(py, item)?);
            }
            PyList::new(py, converted).ok()?.unbind().into_any()
        }
        Value::Object(entries) => {
            let dict = PyDict::new(py);
            for (key, item) in entries {
                dict.set_item(cached_key(py, key), value_to_py(py, item)?)
                    .ok()?;
            }
            dict.unbind().into_any()
        }
        Value::Date(d) => PyDate::new(py, i32::from(d.year), d.month, d.day)
            .ok()?
            .unbind()
            .into_any(),
        Value::DateTime(dt) => {
            let tz = match dt.time.tz_offset {
                None => None,
                Some(offset) => Some(py_tz(py, offset)?),
            };
            PyDateTime::new(
                py,
                i32::from(dt.date.year),
                dt.date.month,
                dt.date.day,
                dt.time.hour,
                dt.time.minute,
                dt.time.second,
                dt.time.microsecond,
                tz.as_ref(),
            )
            .ok()?
            .unbind()
            .into_any()
        }
        Value::Time(t) => {
            let tz = match t.tz_offset {
                None => None,
                Some(offset) => Some(py_tz(py, offset)?),
            };
            PyTime::new(py, t.hour, t.minute, t.second, t.microsecond, tz.as_ref())
                .ok()?
                .unbind()
                .into_any()
        }
        Value::Duration(d) => {
            let sign = if d.positive { 1 } else { -1 };
            PyDelta::new(
                py,
                sign * i32::try_from(d.day).ok()?,
                sign * i32::try_from(d.second).ok()?,
                sign * i32::try_from(d.microsecond).ok()?,
                true,
            )
            .ok()?
            .unbind()
            .into_any()
        }
    })
}

cached_py_import!(TZ_INFO, "pydantic_core", "TzInfo");

fn py_tz(py: Python<'_>, offset_seconds: i32) -> Option<Bound<'_, PyTzInfo>> {
    TZ_INFO
        .get(py)
        .ok()?
        .call1((offset_seconds,))
        .ok()?
        .cast_into::<PyTzInfo>()
        .ok()
}
