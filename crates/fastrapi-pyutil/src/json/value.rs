//! The conversion between Python objects and JSON values.

use super::classify::{
    PyJsonKind, by_alias, classify_py_value, dataclasses_asdict, decimal_number, object_fields,
};
use super::keys::cached_key;
use super::scalars::{json_key_text, lossy_text};
use crate::config::MAX_JSON_DEPTH;
use pyo3::prelude::*;
use pyo3::types::{PyAny, PyBool, PyBytes, PyDict, PyFloat, PyList, PyString};
use pyo3::{Bound, intern};
use simd_json::owned::Object;
use simd_json::{OwnedValue as Value, StaticNode, owned};
use std::str::from_utf8;

/// Converts a JSON value into a Python object.
#[inline]
#[must_use]
pub fn json_to_py_object(py: Python<'_>, value: &Value) -> Py<PyAny> {
    json_value_to_py(py, value).map_or_else(|_| py.None(), Bound::unbind)
}

pub fn json_value_to_py<'py>(py: Python<'py>, value: &Value) -> PyResult<Bound<'py, PyAny>> {
    Ok(match value {
        Value::Static(StaticNode::Null) => py.None().into_bound(py),
        Value::Static(StaticNode::Bool(flag)) => PyBool::new(py, *flag).to_owned().into_any(),
        Value::Static(StaticNode::I64(number)) => number.into_pyobject(py)?.into_any(),
        Value::Static(StaticNode::U64(number)) => number.into_pyobject(py)?.into_any(),
        Value::Static(StaticNode::F64(number)) => PyFloat::new(py, *number).into_any(),
        Value::String(text) => PyString::new(py, text).into_any(),
        Value::Array(items) => {
            let list = PyList::empty(py);
            for item in items.iter() {
                list.append(json_value_to_py(py, item)?)?;
            }
            list.into_any()
        }
        Value::Object(entries) => {
            let dict = PyDict::new(py);
            for (key, item) in entries.iter() {
                dict.set_item(cached_key(py, key), json_value_to_py(py, item)?)?;
            }
            dict.into_any()
        }
    })
}

#[inline]
#[must_use]
pub fn py_dict_to_json(py: Python<'_>, dict: &Bound<'_, PyDict>) -> Value {
    py_dict_to_json_at(py, dict, 0)
}

fn py_dict_to_json_at(py: Python<'_>, dict: &Bound<'_, PyDict>, depth: usize) -> Value {
    let mut map = Object::new();

    for (key, value) in dict.iter() {
        map.insert(json_key_for(&key), py_any_to_json_at(py, &value, depth + 1));
    }

    owned::Value::Object(Box::new(map))
}

#[inline]
#[must_use]
pub fn py_list_to_json(py: Python<'_>, list: &Bound<'_, PyList>) -> Value {
    json_array_at(py, list.iter(), list.len(), 0)
}

fn json_array_at<'py>(
    py: Python<'py>,
    items: impl Iterator<Item = Bound<'py, PyAny>>,
    len: usize,
    depth: usize,
) -> Value {
    let mut vec = Vec::with_capacity(len);
    for item in items {
        vec.push(py_any_to_json_at(py, &item, depth + 1));
    }
    Value::Array(Box::new(vec))
}

/// The key text `jsonable_encoder` plus `json.dumps` would write. A key they would reject
/// falls back to its `str()` here, since this conversion cannot fail.
#[inline]
#[must_use]
pub fn json_key_for(key: &Bound<'_, PyAny>) -> String {
    if let Ok(text) = key.cast_exact::<PyString>()
        && let Ok(text) = text.to_str()
    {
        return text.to_owned();
    }
    json_key_text(key.py(), key, 0).unwrap_or_else(|_| {
        key.str()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default()
    })
}

/// Converts a Python value into a JSON value. Values nested deeper than the depth limit
/// (a cyclic container, for one) become `null`, since this conversion cannot fail.
#[inline]
#[must_use]
pub fn py_any_to_json(py: Python<'_>, value: &Bound<'_, PyAny>) -> Value {
    py_any_to_json_at(py, value, 0)
}

/// `str(value)` as a JSON string, or `null` when the value has no text.
fn text_or_null(value: &Bound<'_, PyAny>) -> Value {
    value.str().map_or_else(
        |_| simd_json::json!(null),
        |text| simd_json::json!(lossy_text(&text)),
    )
}

/// Converts one value. The containers stay in this small function, so a deep value uses
/// little native stack per level; the other kinds go to `leaf_to_json`.
fn py_any_to_json_at(py: Python<'_>, value: &Bound<'_, PyAny>, depth: usize) -> Value {
    if depth > MAX_JSON_DEPTH {
        return simd_json::json!(null);
    }
    match classify_py_value(py, value) {
        PyJsonKind::Dict(dict) => py_dict_to_json_at(py, dict, depth),
        PyJsonKind::List(list) => json_array_at(py, list.iter(), list.len(), depth),
        PyJsonKind::Tuple(tuple) => json_array_at(py, tuple.iter(), tuple.len(), depth),
        kind => leaf_to_json(py, value, kind, depth),
    }
}

fn leaf_to_json(
    py: Python<'_>,
    value: &Bound<'_, PyAny>,
    kind: PyJsonKind<'_, '_>,
    depth: usize,
) -> Value {
    let next = depth + 1;
    match kind {
        PyJsonKind::None => simd_json::json!(null),
        PyJsonKind::Dict(dict) => py_dict_to_json_at(py, dict, depth),
        PyJsonKind::List(list) => json_array_at(py, list.iter(), list.len(), depth),
        PyJsonKind::Str(s) => simd_json::json!(lossy_text(s)),
        PyJsonKind::Bool(b) => simd_json::json!(b.is_true()),
        PyJsonKind::Int(i) => i
            .extract::<i64>()
            .map_or_else(|_| text_or_null(value), |v| simd_json::json!(v)),

        PyJsonKind::Float(f) => match f.extract::<f64>() {
            Ok(v) if v.is_finite() => simd_json::json!(v),
            _ => simd_json::json!(null),
        },

        PyJsonKind::Tuple(tuple) => json_array_at(py, tuple.iter(), tuple.len(), depth),
        PyJsonKind::Set(set) => json_array_at(py, set.iter(), set.len(), depth),
        PyJsonKind::FrozenSet(fset) => json_array_at(py, fset.iter(), fset.len(), depth),

        PyJsonKind::Bytes(b) => bytes_to_json(b.as_bytes()),
        PyJsonKind::ByteArray(b) => {
            let bytes = b.to_vec();
            bytes_to_json(&bytes)
        }
        PyJsonKind::MemoryView => {
            if let Ok(b) = value.call_method0(intern!(py, "tobytes"))
                && let Ok(bytes) = b.cast::<PyBytes>()
            {
                return bytes_to_json(bytes.as_bytes());
            }
            simd_json::json!(null)
        }

        PyJsonKind::PydanticModel => {
            // JSON mode can reject a field that Python mode still dumps, so an error falls through.
            if let Ok(json) = value.call_method(intern!(py, "model_dump_json"), (), by_alias(py))
                && let Ok(s) = json.cast::<PyString>()
            {
                let mut json_buf = lossy_text(s).into_bytes();
                return simd_json::to_owned_value(&mut json_buf)
                    .unwrap_or_else(|_| simd_json::json!(null));
            }
            value
                .call_method(intern!(py, "model_dump"), (), by_alias(py))
                .map_or_else(
                    |_| simd_json::json!(null),
                    |dumped| py_any_to_json_at(py, &dumped, next),
                )
        }

        PyJsonKind::Dataclass => {
            if let Some(asdict) = dataclasses_asdict(py)
                && let Ok(d) = asdict.call1((value,))
            {
                return py_any_to_json_at(py, &d, next);
            }
            simd_json::json!(null)
        }

        PyJsonKind::HasIsoformat => {
            if let Ok(obj) = value.call_method0(intern!(py, "isoformat"))
                && let Ok(s) = obj.cast::<PyString>()
            {
                return simd_json::json!(lossy_text(s));
            }

            simd_json::json!(null)
        }

        PyJsonKind::Timedelta => {
            if let Ok(total) = value.call_method0(intern!(py, "total_seconds"))
                && let Ok(f) = total.extract::<f64>()
            {
                return simd_json::json!(f);
            }
            text_or_null(value)
        }

        PyJsonKind::Iterable => value.try_iter().map_or_else(
            |_| simd_json::json!(null),
            |iter| {
                Value::Array(Box::new(
                    iter.filter_map(Result::ok)
                        .map(|item| py_any_to_json_at(py, &item, next))
                        .collect(),
                ))
            },
        ),

        PyJsonKind::Object => object_fields(py, value).map_or_else(
            |_| text_or_null(value),
            |fields| py_any_to_json_at(py, &fields, next),
        ),

        PyJsonKind::Decimal => decimal_number(py, value).map_or_else(
            |_| simd_json::json!(null),
            |number| py_any_to_json_at(py, &number, next),
        ),

        PyJsonKind::UuidOrDecimal
        | PyJsonKind::Path
        | PyJsonKind::IpAddress
        | PyJsonKind::FallbackStr => text_or_null(value),

        PyJsonKind::Enum => {
            if let Ok(inner) = value.getattr(intern!(py, "value")) {
                py_any_to_json_at(py, &inner, next)
            } else {
                simd_json::json!(null)
            }
        }
    }
}

#[inline]
#[must_use]
pub fn bytes_to_json(b: &[u8]) -> Value {
    from_utf8(b).map_or_else(
        |_| {
            Value::Array(Box::new(
                b.iter().map(|&x| simd_json::json!(x)).collect::<Vec<_>>(),
            ))
        },
        |s| simd_json::json!(s.to_owned()),
    )
}
