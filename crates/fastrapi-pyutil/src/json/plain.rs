//! The writer of plain Python values as JSON bytes, in the text style of `json.dumps`.
//! A plain value is made only of exact `dict`, `list`, `tuple`, `str`, `int`, finite `float`,
//! `bool` and `None`. Any other value is left to Python.

use super::scalars::{
    ESCAPE_ASCII, json_io_error, write_escaped_string, write_json_bool, write_json_float,
    write_json_int, write_json_null, write_json_string,
};
use crate::config::PLAIN_JSON_MAX_DEPTH;
use pyo3::Bound;
use pyo3::prelude::*;
use pyo3::types::{PyAny, PyBool, PyBytes, PyDict, PyFloat, PyInt, PyList, PyString, PyTuple};
use std::io::Write;

/// The text style of a `json.dumps` call. Each style is its own type, so the writer of each
/// style is compiled apart and the compact style pays nothing for the others.
trait DumpsStyle {
    const ITEM_SEPARATOR: &'static [u8];
    const KEY_SEPARATOR: &'static [u8];
    fn write_text<W: Write>(writer: &mut W, text: &str) -> PyResult<()>;
}

/// `json.dumps(content, ensure_ascii=False, separators=(",", ":"))`, as Starlette's `JSONResponse`.
struct Compact;

impl DumpsStyle for Compact {
    const ITEM_SEPARATOR: &'static [u8] = b",";
    const KEY_SEPARATOR: &'static [u8] = b":";

    #[inline]
    fn write_text<W: Write>(writer: &mut W, text: &str) -> PyResult<()> {
        write_json_string(writer, text)
    }
}

/// `json.dumps(content)` with its defaults: `", "` and `": "` separators and ASCII text.
struct Defaults;

impl DumpsStyle for Defaults {
    const ITEM_SEPARATOR: &'static [u8] = b", ";
    const KEY_SEPARATOR: &'static [u8] = b": ";

    fn write_text<W: Write>(writer: &mut W, text: &str) -> PyResult<()> {
        write_escaped_string(writer, text, &ESCAPE_ASCII)
    }
}

/// Writes a plain value as compact UTF-8 JSON. `false` means another type was found and the
/// writer holds a partial value.
pub fn write_plain_json<W: Write>(value: &Bound<'_, PyAny>, writer: &mut W) -> PyResult<bool> {
    write_plain_at::<Compact, W>(value, writer, 0)
}

/// Writes a `dict`, or an instance of a subclass, made of plain values as `json.dumps` with its
/// defaults writes it. `false` means another type was found and the writer holds a partial value.
pub fn write_dumps_object<W: Write>(dict: &Bound<'_, PyDict>, writer: &mut W) -> PyResult<bool> {
    write_plain_object::<Defaults, W>(dict, writer, 0)
}

/// The compact JSON of a plain value as Python `bytes`, `None` when the value is not plain.
pub fn plain_json_bytes<'py>(value: &Bound<'py, PyAny>) -> PyResult<Option<Bound<'py, PyBytes>>> {
    let mut supported = false;
    let rendered = PyBytes::new_with_writer(value.py(), 64, |mut writer| {
        supported = write_plain_json(value, &mut writer)?;
        Ok(())
    })?;
    Ok(supported.then_some(rendered))
}

fn write_plain_at<S: DumpsStyle, W: Write>(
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
        S::write_text(writer, text)?;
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
        return write_plain_object::<S, W>(dict, writer, depth);
    } else if let Ok(list) = value.cast_exact::<PyList>() {
        return write_plain_array::<S, W>(list.iter(), writer, depth);
    } else if let Ok(tuple) = value.cast_exact::<PyTuple>() {
        return write_plain_array::<S, W>(tuple.iter(), writer, depth);
    } else {
        return Ok(false);
    }
    Ok(true)
}

fn write_plain_object<S: DumpsStyle, W: Write>(
    dict: &Bound<'_, PyDict>,
    writer: &mut W,
    depth: usize,
) -> PyResult<bool> {
    writer.write_all(b"{").map_err(json_io_error)?;
    for (index, (key, item)) in dict.iter().enumerate() {
        let Ok(key) = key.cast_exact::<PyString>() else {
            return Ok(false);
        };
        let Ok(key) = key.to_str() else {
            return Ok(false);
        };
        if index > 0 {
            writer.write_all(S::ITEM_SEPARATOR).map_err(json_io_error)?;
        }
        S::write_text(writer, key)?;
        writer.write_all(S::KEY_SEPARATOR).map_err(json_io_error)?;
        if !write_plain_at::<S, W>(&item, writer, depth + 1)? {
            return Ok(false);
        }
    }
    writer.write_all(b"}").map_err(json_io_error)?;
    Ok(true)
}

fn write_plain_array<'py, S: DumpsStyle, W: Write>(
    items: impl Iterator<Item = Bound<'py, PyAny>>,
    writer: &mut W,
    depth: usize,
) -> PyResult<bool> {
    writer.write_all(b"[").map_err(json_io_error)?;
    for (index, item) in items.enumerate() {
        if index > 0 {
            writer.write_all(S::ITEM_SEPARATOR).map_err(json_io_error)?;
        }
        if !write_plain_at::<S, W>(&item, writer, depth + 1)? {
            return Ok(false);
        }
    }
    writer.write_all(b"]").map_err(json_io_error)?;
    Ok(true)
}
