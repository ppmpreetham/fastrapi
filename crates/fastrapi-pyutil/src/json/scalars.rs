//! Writers and texts of the JSON scalars: strings, numbers, keys, and the errors of the writers.

use super::classify::{PyJsonKind, classify_py_value, decimal_number};
use crate::config::MAX_JSON_DEPTH;
use pyo3::exceptions::PyRecursionError;
use pyo3::exceptions::PyTypeError;
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyAny, PyBytes, PyInt, PyString};
use pyo3::{Bound, intern};
use std::borrow::Cow;
use std::io::{self, Write};
use std::str::from_utf8;

pub(super) fn json_text<'a>(text: &'a Bound<'_, PyString>) -> PyResult<Cow<'a, str>> {
    text.to_cow().map_or_else(
        |_| {
            Err(text
                .call_method1(intern!(text.py(), "encode"), ("utf-8",))
                .err()
                .unwrap_or_else(|| PyValueError::new_err("surrogates not allowed")))
        },
        Ok,
    )
}

fn json_text_of(value: &Bound<'_, PyAny>) -> PyResult<String> {
    json_text(&value.str()?).map(Cow::into_owned)
}

pub(super) fn lossy_text(text: &Bound<'_, PyString>) -> String {
    json_text(text).map_or_else(|_| text.to_string_lossy().into_owned(), Cow::into_owned)
}

#[cold]
pub(super) fn json_depth_error() -> PyErr {
    PyRecursionError::new_err("maximum recursion depth exceeded while encoding a JSON object")
}

/// Writes a float the way Python's `float.__repr__` does, which is what `json.dumps` emits.
/// Non-finite values raise the `ValueError` that `json.dumps(allow_nan=False)` raises.
#[inline]
pub fn write_json_float<W: Write>(writer: &mut W, value: f64) -> PyResult<()> {
    if !value.is_finite() {
        return Err(non_finite_float_error(value));
    }
    write_float_digits(writer, value, Exponent::Python)
}

/// How a JSON library writes the exponent of a float. They all write the shortest digits
/// and use an exponent at the same sizes.
#[derive(Clone, Copy)]
pub(super) enum Exponent {
    /// Python's `float.__repr__`: `1e+16` and `1e-07`.
    Python,
    /// ryu, as orjson: `1e16` and `1e-7`, which is also how Rust prints a float.
    Shortest,
    /// double-conversion, as ujson: `1e+16` and `1e-7`.
    Signed,
}

/// Writes a finite float with the exponent of a JSON library.
pub(super) fn write_float_digits<W: Write>(
    writer: &mut W,
    value: f64,
    exponent: Exponent,
) -> PyResult<()> {
    let mut buf = [0u8; 40];
    let len = {
        let mut cursor = io::Cursor::new(&mut buf[..]);
        write!(cursor, "{value:?}").map_err(json_io_error)?;
        cursor.position() as usize
    };
    let text = &buf[..len];
    let Some(e) = text.iter().position(|&b| b == b'e') else {
        return writer.write_all(text).map_err(json_io_error);
    };
    let (sign, digits) = match text[e + 1..].split_first() {
        Some((b'-', digits)) => (b'-', digits),
        _ => (b'+', &text[e + 1..]),
    };
    let padding: &[u8] = match exponent {
        Exponent::Shortest => return writer.write_all(text).map_err(json_io_error),
        Exponent::Python if digits.len() < 2 => b"0",
        Exponent::Python | Exponent::Signed => b"",
    };
    writer
        .write_all(&text[..=e])
        .and_then(|()| writer.write_all(&[sign]))
        .and_then(|()| writer.write_all(padding))
        .and_then(|()| writer.write_all(digits))
        .map_err(json_io_error)
}

#[cold]
fn non_finite_float_error(value: f64) -> PyErr {
    let repr = if value.is_nan() {
        "nan"
    } else if value > 0.0 {
        "inf"
    } else {
        "-inf"
    };
    PyValueError::new_err(format!(
        "Out of range float values are not JSON compliant: {repr}"
    ))
}

fn float_text(value: f64) -> PyResult<String> {
    let mut out = Vec::with_capacity(24);
    write_json_float(&mut out, value)?;
    Ok(String::from_utf8(out).unwrap_or_default())
}

/// The digits `json.dumps` writes for an int: `int.__repr__`, so subclasses cannot override it.
fn int_text(py: Python<'_>, number: &Bound<'_, PyInt>) -> PyResult<String> {
    if let Ok(small) = number.extract::<i64>() {
        return Ok(itoa::Buffer::new().format(small).to_owned());
    }
    big_int_text(py, number)
}

#[cold]
fn big_int_text(py: Python<'_>, number: &Bound<'_, PyInt>) -> PyResult<String> {
    let repr = py
        .get_type::<PyInt>()
        .getattr(intern!(py, "__repr__"))?
        .call1((number,))?;
    Ok(json_text(repr.cast::<PyString>()?)?.into_owned())
}

/// The text of a dict key, as `jsonable_encoder` encodes the key and `json.dumps` then writes it.
pub(super) fn json_key_text(
    py: Python<'_>,
    key: &Bound<'_, PyAny>,
    depth: usize,
) -> PyResult<String> {
    if depth > MAX_JSON_DEPTH {
        return Err(json_depth_error());
    }
    match classify_py_value(py, key) {
        PyJsonKind::Str(text) => Ok(json_text(text)?.into_owned()),
        PyJsonKind::None => Ok("null".to_owned()),
        PyJsonKind::Bool(flag) => Ok(if flag.is_true() { "true" } else { "false" }.to_owned()),
        PyJsonKind::Int(number) => int_text(py, number),
        PyJsonKind::Float(number) => float_text(number.value()),
        PyJsonKind::Bytes(bytes) => py
            .get_type::<PyBytes>()
            .getattr(intern!(py, "decode"))?
            .call1((bytes,))
            .and_then(|text| Ok(json_text(text.cast::<PyString>()?)?.into_owned())),
        PyJsonKind::Enum => json_key_text(py, &key.getattr(intern!(py, "value"))?, depth + 1),
        PyJsonKind::Decimal => json_key_text(py, &decimal_number(py, key)?, depth + 1),
        PyJsonKind::Timedelta => float_text(
            key.call_method0(intern!(py, "total_seconds"))?
                .extract::<f64>()?,
        ),
        PyJsonKind::HasIsoformat => {
            let text = key.call_method0(intern!(py, "isoformat"))?;
            Ok(json_text(text.cast::<PyString>()?)?.into_owned())
        }
        PyJsonKind::UuidOrDecimal
        | PyJsonKind::Path
        | PyJsonKind::IpAddress
        | PyJsonKind::FallbackStr => json_text_of(key),
        _ => Err(PyTypeError::new_err(format!(
            "keys must be str, int, float, bool or None, not {}",
            key.get_type().name()?
        ))),
    }
}

#[inline]
pub(super) fn write_json_null<W: Write>(writer: &mut W) -> PyResult<()> {
    writer.write_all(b"null").map_err(json_io_error)
}

#[inline]
pub(super) fn write_json_bool<W: Write>(writer: &mut W, flag: bool) -> PyResult<()> {
    let literal: &[u8] = if flag { b"true" } else { b"false" };
    writer.write_all(literal).map_err(json_io_error)
}

#[inline]
pub(super) fn write_json_int<W: Write>(writer: &mut W, number: &Bound<'_, PyInt>) -> PyResult<()> {
    match number.extract::<i64>() {
        Ok(small) => writer
            .write_all(itoa::Buffer::new().format(small).as_bytes())
            .map_err(json_io_error),
        Err(_) => writer
            .write_all(big_int_text(number.py(), number)?.as_bytes())
            .map_err(json_io_error),
    }
}

/// Writes `str(value)`, or `null` when the value has no usable text.
pub(super) fn write_json_text_or_null<W: Write>(
    writer: &mut W,
    value: &Bound<'_, PyAny>,
) -> PyResult<()> {
    match json_text_of(value) {
        Ok(text) => write_json_string(writer, &text),
        Err(_) => write_json_null(writer),
    }
}

#[inline]
pub(super) fn write_json_key<W: Write>(
    py: Python<'_>,
    key: &Bound<'_, PyAny>,
    writer: &mut W,
    depth: usize,
) -> PyResult<()> {
    if let Ok(text) = key.cast_exact::<PyString>() {
        return write_json_string(writer, &json_text(text)?);
    }
    write_json_string(writer, &json_key_text(py, key, depth)?)
}

#[inline]
#[must_use]
#[expect(
    clippy::needless_pass_by_value,
    reason = "Used as function pointer in Result::map_err"
)]
pub fn json_io_error(err: io::Error) -> PyErr {
    PyValueError::new_err(err.to_string())
}

#[inline]
#[must_use]
#[expect(
    clippy::needless_pass_by_value,
    reason = "Used as function pointer in Result::map_err"
)]
pub fn json_ser_error(err: simd_json::Error) -> PyErr {
    PyValueError::new_err(err.to_string())
}

const ESCAPE: [u8; 256] = {
    let mut table = [0u8; 256];
    let mut byte = 0;
    while byte < 0x20 {
        table[byte] = b'u';
        byte += 1;
    }
    table[0x08] = b'b';
    table[0x09] = b't';
    table[0x0A] = b'n';
    table[0x0C] = b'f';
    table[0x0D] = b'r';
    table[b'"' as usize] = b'"';
    table[b'\\' as usize] = b'\\';
    table
};

/// The escapes of `json.dumps` with `ensure_ascii`: DEL and each character past ASCII
/// (marked `a`) become `\u` escapes.
pub(super) const ESCAPE_ASCII: [u8; 256] = {
    let mut table = ESCAPE;
    table[0x7F] = b'u';
    let mut byte = 0x80;
    while byte < 0x100 {
        table[byte] = b'a';
        byte += 1;
    }
    table
};

/// The escapes of ujson, which also escapes `/`.
pub(super) const ESCAPE_SLASH: [u8; 256] = {
    let mut table = ESCAPE;
    table[b'/' as usize] = b'/';
    table
};

#[inline]
pub fn write_json_string<W: Write>(writer: &mut W, value: &str) -> PyResult<()> {
    write_escaped_string(writer, value, &ESCAPE)
}

/// Writes a JSON string with the escapes of `table`.
#[inline]
pub(super) fn write_escaped_string<W: Write>(
    writer: &mut W,
    value: &str,
    table: &[u8; 256],
) -> PyResult<()> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    writer.write_all(b"\"").map_err(json_io_error)?;

    let bytes = value.as_bytes();
    let mut start = 0;

    for (i, &b) in bytes.iter().enumerate() {
        let code = table[b as usize];
        if code == 0 {
            continue;
        }
        if code == b'a' {
            start = write_char_escape(writer, value, i, start)?;
            continue;
        }
        let unicode;
        let escape: &[u8] = if code == b'u' {
            unicode = [
                b'\\',
                b'u',
                b'0',
                b'0',
                HEX[(b >> 4) as usize],
                HEX[(b & 0x0F) as usize],
            ];
            &unicode
        } else {
            &[b'\\', code]
        };
        writer
            .write_all(&bytes[start..i])
            .and_then(|()| writer.write_all(escape))
            .map_err(json_io_error)?;
        start = i + 1;
    }

    writer
        .write_all(&bytes[start..])
        .and_then(|()| writer.write_all(b"\""))
        .map_err(json_io_error)
}

/// Writes the text before `index` and then the character at `index` as `\u` escapes of its
/// UTF-16 units, like `json.dumps`. It gives where the text after the character starts. A
/// byte inside a character that is already written writes nothing.
#[cold]
fn write_char_escape<W: Write>(
    writer: &mut W,
    value: &str,
    index: usize,
    start: usize,
) -> PyResult<usize> {
    let Some(character) = value.get(index..).and_then(|rest| rest.chars().next()) else {
        return Ok(start);
    };
    writer
        .write_all(&value.as_bytes()[start..index])
        .map_err(json_io_error)?;
    character
        .encode_utf16(&mut [0; 2])
        .iter()
        .try_for_each(|unit| write!(writer, "\\u{unit:04x}"))
        .map_err(json_io_error)?;
    Ok(index + character.len_utf8())
}

#[inline]
pub fn write_json_bytes<W: Write>(writer: &mut W, bytes: &[u8]) -> PyResult<()> {
    if let Ok(s) = from_utf8(bytes) {
        write_json_string(writer, s)
    } else {
        let mut scratch = Vec::with_capacity(bytes.len() * 4 + 2);
        scratch.push(b'[');
        for (idx, byte) in bytes.iter().enumerate() {
            if idx > 0 {
                scratch.push(b',');
            }
            _ = write!(scratch, "{byte}");
        }
        scratch.push(b']');
        writer.write_all(&scratch).map_err(json_io_error)
    }
}
