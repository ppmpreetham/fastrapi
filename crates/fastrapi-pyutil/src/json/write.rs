//! The writer of Python values as JSON bytes.

use super::classify::{
    PyJsonKind, by_alias, classify_py_value, dataclasses_asdict, decimal_number, object_fields,
};
use super::scalars::{
    json_depth_error, json_io_error, json_text, write_json_bool, write_json_bytes,
    write_json_float, write_json_int, write_json_key, write_json_null, write_json_string,
    write_json_text_or_null,
};
use crate::config::{MAX_JSON_DEPTH, PLAIN_JSON_MAX_DEPTH};
use pyo3::exceptions::PyAttributeError;
use pyo3::prelude::*;
use pyo3::types::{PyAny, PyBool, PyBytes, PyDict, PyFloat, PyInt, PyList, PyString, PyTuple};
use pyo3::{Bound, intern};
use std::io::Write;

#[inline]
pub fn write_pydantic_model_json<W: Write>(
    py: Python<'_>,
    value: &Bound<'_, PyAny>,
    writer: &mut W,
) -> PyResult<bool> {
    write_pydantic_model_json_opts(py, value, writer, by_alias(py))
}

#[inline]
pub fn write_pydantic_model_json_opts<W: Write>(
    py: Python<'_>,
    value: &Bound<'_, PyAny>,
    writer: &mut W,
    options: Option<&Bound<'_, PyDict>>,
) -> PyResult<bool> {
    let json = options.map_or_else(
        || value.call_method0(intern!(py, "model_dump_json")),
        |opts| value.call_method(intern!(py, "model_dump_json"), (), Some(opts)),
    );

    let json = match json {
        Ok(json) => json,
        // A route hinted as a model can still return a plain value; that is a fast-path miss.
        Err(err)
            if err.is_instance_of::<PyAttributeError>(py)
                && !value
                    .hasattr(intern!(py, "model_dump_json"))
                    .unwrap_or(false) =>
        {
            return Ok(false);
        }
        Err(err) => return Err(err),
    };

    if let Ok(s) = json.cast::<PyString>() {
        writer
            .write_all(json_text(s)?.as_bytes())
            .map_err(json_io_error)?;
        return Ok(true);
    }

    if let Ok(bytes) = json.cast::<PyBytes>() {
        writer.write_all(bytes.as_bytes()).map_err(json_io_error)?;
        return Ok(true);
    }

    Ok(false)
}

#[inline]
pub fn write_dataclass_json<W: Write>(
    py: Python<'_>,
    value: &Bound<'_, PyAny>,
    writer: &mut W,
) -> PyResult<bool> {
    let Some(asdict) = dataclasses_asdict(py) else {
        return Ok(false);
    };
    let Ok(asdict) = asdict.call1((value,)) else {
        return Ok(false);
    };
    write_py_json_at(py, &asdict, writer, 0)?;
    Ok(true)
}

#[inline]
pub fn write_json_array<'py, W, I>(py: Python<'py>, writer: &mut W, items: I) -> PyResult<()>
where
    W: Write,
    I: IntoIterator<Item = Bound<'py, PyAny>>,
{
    write_json_array_at(py, writer, items, 0)
}

fn write_json_array_at<'py, W, I>(
    py: Python<'py>,
    writer: &mut W,
    items: I,
    depth: usize,
) -> PyResult<()>
where
    W: Write,
    I: IntoIterator<Item = Bound<'py, PyAny>>,
{
    writer.write_all(b"[").map_err(json_io_error)?;
    for (index, item) in items.into_iter().enumerate() {
        if index > 0 {
            writer.write_all(b",").map_err(json_io_error)?;
        }
        write_py_json_at(py, &item, writer, depth + 1)?;
    }
    writer.write_all(b"]").map_err(json_io_error)
}

fn write_json_object_at<W: Write>(
    py: Python<'_>,
    dict: &Bound<'_, PyDict>,
    writer: &mut W,
    depth: usize,
) -> PyResult<()> {
    writer.write_all(b"{").map_err(json_io_error)?;
    for (index, (key, item)) in dict.iter().enumerate() {
        if index > 0 {
            writer.write_all(b",").map_err(json_io_error)?;
        }
        write_json_key(py, &key, writer, depth + 1)?;
        writer.write_all(b":").map_err(json_io_error)?;
        write_py_json_at(py, &item, writer, depth + 1)?;
    }
    writer.write_all(b"}").map_err(json_io_error)
}

fn write_plain_json<W: Write>(
    value: &Bound<'_, PyAny>,
    writer: &mut W,
    depth: usize,
) -> PyResult<bool> {
    if depth > PLAIN_JSON_MAX_DEPTH {
        return Ok(false);
    }
    if value.is_none() {
        write_json_null(writer)?;
    } else if let Ok(text) = value.cast_exact::<PyString>() {
        let Ok(text) = text.to_str() else {
            return Ok(false);
        };
        write_json_string(writer, text)?;
    } else if let Ok(flag) = value.cast_exact::<PyBool>() {
        write_json_bool(writer, flag.is_true())?;
    } else if let Ok(number) = value.cast_exact::<PyInt>() {
        write_json_int(writer, number)?;
    } else if let Ok(number) = value.cast_exact::<PyFloat>() {
        if !number.value().is_finite() {
            return Ok(false);
        }
        write_json_float(writer, number.value())?;
    } else if let Ok(dict) = value.cast_exact::<PyDict>() {
        writer.write_all(b"{").map_err(json_io_error)?;
        for (index, (key, item)) in dict.iter().enumerate() {
            let Ok(key) = key.cast_exact::<PyString>() else {
                return Ok(false);
            };
            let Ok(key) = key.to_str() else {
                return Ok(false);
            };
            if index > 0 {
                writer.write_all(b",").map_err(json_io_error)?;
            }
            write_json_string(writer, key)?;
            writer.write_all(b":").map_err(json_io_error)?;
            if !write_plain_json(&item, writer, depth + 1)? {
                return Ok(false);
            }
        }
        writer.write_all(b"}").map_err(json_io_error)?;
    } else if let Ok(list) = value.cast_exact::<PyList>() {
        return write_plain_array(list.iter(), writer, depth);
    } else if let Ok(tuple) = value.cast_exact::<PyTuple>() {
        return write_plain_array(tuple.iter(), writer, depth);
    } else {
        return Ok(false);
    }
    Ok(true)
}

fn write_plain_array<'py, W: Write>(
    items: impl Iterator<Item = Bound<'py, PyAny>>,
    writer: &mut W,
    depth: usize,
) -> PyResult<bool> {
    writer.write_all(b"[").map_err(json_io_error)?;
    for (index, item) in items.enumerate() {
        if index > 0 {
            writer.write_all(b",").map_err(json_io_error)?;
        }
        if !write_plain_json(&item, writer, depth + 1)? {
            return Ok(false);
        }
    }
    writer.write_all(b"]").map_err(json_io_error)?;
    Ok(true)
}

pub fn plain_json_bytes<'py>(value: &Bound<'py, PyAny>) -> PyResult<Option<Bound<'py, PyBytes>>> {
    let mut supported = false;
    let rendered = PyBytes::new_with_writer(value.py(), 64, |mut writer| {
        supported = write_plain_json(value, &mut writer, 0)?;
        Ok(())
    })?;
    Ok(supported.then_some(rendered))
}

#[inline]
pub fn write_py_json<W: Write>(
    py: Python<'_>,
    value: &Bound<'_, PyAny>,
    writer: &mut W,
) -> PyResult<()> {
    write_py_json_at(py, value, writer, 0)
}

/// Writes one value. The containers stay in this small function, so a deep value uses
/// little native stack per level; the other kinds go to `write_json_leaf`.
fn write_py_json_at<W: Write>(
    py: Python<'_>,
    value: &Bound<'_, PyAny>,
    writer: &mut W,
    depth: usize,
) -> PyResult<()> {
    if depth > MAX_JSON_DEPTH {
        return Err(json_depth_error());
    }
    match classify_py_value(py, value) {
        PyJsonKind::Dict(dict) => write_json_object_at(py, dict, writer, depth),
        PyJsonKind::List(list) => write_json_array_at(py, writer, list.iter(), depth),
        PyJsonKind::Tuple(tuple) => write_json_array_at(py, writer, tuple.iter(), depth),
        kind => write_json_leaf(py, value, kind, writer, depth),
    }
}

fn write_json_leaf<W: Write>(
    py: Python<'_>,
    value: &Bound<'_, PyAny>,
    kind: PyJsonKind<'_, '_>,
    writer: &mut W,
    depth: usize,
) -> PyResult<()> {
    match kind {
        PyJsonKind::None => write_json_null(writer),

        PyJsonKind::Dict(dict) => write_json_object_at(py, dict, writer, depth),

        PyJsonKind::List(list) => write_json_array_at(py, writer, list.iter(), depth),

        PyJsonKind::Tuple(tuple) => write_json_array_at(py, writer, tuple.iter(), depth),

        PyJsonKind::Set(set) => write_json_array_at(py, writer, set.iter(), depth),

        PyJsonKind::FrozenSet(fset) => write_json_array_at(py, writer, fset.iter(), depth),

        PyJsonKind::Str(s) => write_json_string(writer, &json_text(s)?),

        PyJsonKind::Bool(b) => write_json_bool(writer, b.is_true()),

        PyJsonKind::Int(i) => write_json_int(writer, i),

        PyJsonKind::Float(f) => write_json_float(writer, f.value()),

        PyJsonKind::Bytes(b) => write_json_bytes(writer, b.as_bytes()),

        PyJsonKind::ByteArray(b) => {
            let bytes = b.to_vec();
            write_json_bytes(writer, &bytes)
        }

        PyJsonKind::MemoryView => {
            if let Ok(b) = value.call_method0(intern!(py, "tobytes"))
                && let Ok(bytes) = b.cast::<PyBytes>()
            {
                return write_json_bytes(writer, bytes.as_bytes());
            }
            write_json_null(writer)
        }

        PyJsonKind::PydanticModel => {
            if write_pydantic_model_json(py, value, writer)? {
                return Ok(());
            }

            // `model_dump_json` returned something other than text; dump to Python and encode that.
            let dumped = value.call_method(intern!(py, "model_dump"), (), by_alias(py))?;
            write_py_json_at(py, &dumped, writer, depth + 1)
        }

        PyJsonKind::Dataclass => {
            let Some(asdict) = dataclasses_asdict(py) else {
                return write_json_null(writer);
            };
            write_py_json_at(py, &asdict.call1((value,))?, writer, depth + 1)
        }

        PyJsonKind::HasIsoformat => {
            if let Ok(obj) = value.call_method0(intern!(py, "isoformat"))
                && let Ok(s) = obj.cast::<PyString>()
            {
                return write_json_string(writer, &json_text(s)?);
            }

            write_json_null(writer)
        }

        PyJsonKind::Timedelta => {
            if let Ok(total) = value.call_method0(intern!(py, "total_seconds"))
                && let Ok(f) = total.extract::<f64>()
            {
                return write_json_float(writer, f);
            }

            write_json_text_or_null(writer, value)
        }

        PyJsonKind::Iterable => {
            let items = value
                .try_iter()?
                .collect::<PyResult<Vec<Bound<'_, PyAny>>>>()?;
            write_json_array_at(py, writer, items, depth)
        }

        PyJsonKind::Object => match object_fields(py, value) {
            Some(fields) => write_py_json_at(py, &fields, writer, depth + 1),
            None => write_json_text_or_null(writer, value),
        },

        PyJsonKind::Decimal => match decimal_number(py, value) {
            Ok(number) => write_py_json_at(py, &number, writer, depth + 1),
            Err(_) => write_json_null(writer),
        },

        PyJsonKind::UuidOrDecimal
        | PyJsonKind::Path
        | PyJsonKind::IpAddress
        | PyJsonKind::FallbackStr => write_json_text_or_null(writer, value),

        PyJsonKind::Enum => {
            if let Ok(inner) = value.getattr(intern!(py, "value")) {
                write_py_json_at(py, &inner, writer, depth + 1)
            } else {
                write_json_null(writer)
            }
        }
    }
}
