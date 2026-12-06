//! The JSON text of the libraries behind FastAPI's deprecated response classes: orjson for
//! `ORJSONResponse` and ujson for `UJSONResponse`. The text is written here, so neither
//! library has to be installed. numpy values are not written, as numpy is not a dependency.

use super::classify::{PyJsonKind, classify_py_value, dataclasses_asdict};
use super::scalars::{
    ESCAPE_SLASH, Exponent, json_depth_error, json_io_error, json_text, write_escaped_string,
    write_float_digits, write_json_bool, write_json_null, write_json_string,
};
use crate::config::MAX_JSON_DEPTH;
use pyo3::exceptions::{PyOverflowError, PyTypeError};
use pyo3::prelude::*;
use pyo3::types::{PyAny, PyBool, PyBytes, PyDict, PyFloat, PyInt, PyList, PyString, PyTuple};
use pyo3::{Bound, intern};
use std::borrow::Cow;
use std::io::Write;

/// A JSON library, called as FastAPI calls it in its response class.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JsonLibrary {
    /// `orjson.dumps(content, option=OPT_NON_STR_KEYS | OPT_SERIALIZE_NUMPY)`.
    Orjson,
    /// `ujson.dumps(content, ensure_ascii=False)`.
    Ujson,
}

impl JsonLibrary {
    fn write_text<W: Write>(self, writer: &mut W, text: &str) -> PyResult<()> {
        match self {
            Self::Orjson => write_json_string(writer, text),
            Self::Ujson => write_escaped_string(writer, text, &ESCAPE_SLASH),
        }
    }

    /// An int of 64 bits, the largest that either library writes.
    fn int_text(self, number: &Bound<'_, PyInt>) -> PyResult<String> {
        number
            .extract::<i64>()
            .map(|number| number.to_string())
            .or_else(|_| number.extract::<u64>().map(|number| number.to_string()))
            .map_err(|_| match self {
                Self::Orjson => PyTypeError::new_err("Integer exceeds 64-bit range"),
                Self::Ujson => PyOverflowError::new_err("int too big to convert"),
            })
    }

    /// orjson writes a float that is not finite as `null`; ujson raises.
    fn write_float<W: Write>(self, writer: &mut W, value: f64) -> PyResult<()> {
        match self {
            _ if value.is_finite() => write_float_digits(writer, value, self.exponent()),
            Self::Orjson => write_json_null(writer),
            Self::Ujson => Err(PyOverflowError::new_err(if value.is_nan() {
                "Invalid Nan value when encoding double"
            } else {
                "Invalid Inf value when encoding double"
            })),
        }
    }

    const fn exponent(self) -> Exponent {
        match self {
            Self::Orjson => Exponent::Shortest,
            Self::Ujson => Exponent::Signed,
        }
    }
}

/// The JSON of a value as the library writes it, as Python `bytes`.
pub fn library_json_bytes<'py>(
    value: &Bound<'py, PyAny>,
    library: JsonLibrary,
) -> PyResult<Bound<'py, PyBytes>> {
    PyBytes::new_with_writer(value.py(), 64, |mut writer| {
        write_library_at(value, &mut writer, library, 0)
    })
}

/// Writes one value. Like both libraries, a subclass of a JSON type is written as that type.
fn write_library_at<W: Write>(
    value: &Bound<'_, PyAny>,
    writer: &mut W,
    library: JsonLibrary,
    depth: usize,
) -> PyResult<()> {
    if depth > MAX_JSON_DEPTH {
        return Err(json_depth_error());
    }
    if value.is_none() {
        write_json_null(writer)
    } else if let Ok(flag) = value.cast::<PyBool>() {
        write_json_bool(writer, flag.is_true())
    } else if let Ok(number) = value.cast::<PyInt>() {
        writer
            .write_all(library.int_text(number)?.as_bytes())
            .map_err(json_io_error)
    } else if let Ok(number) = value.cast::<PyFloat>() {
        library.write_float(writer, number.value())
    } else if let Ok(text) = value.cast::<PyString>() {
        library.write_text(writer, &json_text(text)?)
    } else if let Ok(dict) = value.cast::<PyDict>() {
        write_library_object(dict, writer, library, depth)
    } else if let Ok(list) = value.cast::<PyList>() {
        write_library_array(list.iter(), writer, library, depth)
    } else if let Ok(tuple) = value.cast::<PyTuple>() {
        write_library_array(tuple.iter(), writer, library, depth)
    } else {
        match library {
            JsonLibrary::Orjson => write_orjson_object(value, writer, depth),
            JsonLibrary::Ujson => Err(PyTypeError::new_err(format!(
                "{} is not JSON serializable",
                value.repr()?
            ))),
        }
    }
}

fn write_library_object<W: Write>(
    dict: &Bound<'_, PyDict>,
    writer: &mut W,
    library: JsonLibrary,
    depth: usize,
) -> PyResult<()> {
    writer.write_all(b"{").map_err(json_io_error)?;
    for (index, (key, item)) in dict.iter().enumerate() {
        if index > 0 {
            writer.write_all(b",").map_err(json_io_error)?;
        }
        library.write_text(writer, &key_text(&key, library, depth + 1)?)?;
        writer.write_all(b":").map_err(json_io_error)?;
        write_library_at(&item, writer, library, depth + 1)?;
    }
    writer.write_all(b"}").map_err(json_io_error)
}

fn write_library_array<'py, W: Write>(
    items: impl Iterator<Item = Bound<'py, PyAny>>,
    writer: &mut W,
    library: JsonLibrary,
    depth: usize,
) -> PyResult<()> {
    writer.write_all(b"[").map_err(json_io_error)?;
    for (index, item) in items.enumerate() {
        if index > 0 {
            writer.write_all(b",").map_err(json_io_error)?;
        }
        write_library_at(&item, writer, library, depth + 1)?;
    }
    writer.write_all(b"]").map_err(json_io_error)
}

/// The types that orjson writes beyond the JSON types: dataclasses, enums, `datetime`,
/// `date`, `time` and `UUID`.
fn write_orjson_object<W: Write>(
    value: &Bound<'_, PyAny>,
    writer: &mut W,
    depth: usize,
) -> PyResult<()> {
    let py = value.py();
    match classify_py_value(py, value) {
        PyJsonKind::Dataclass => {
            let fields = dataclasses_asdict(py)
                .ok_or_else(|| unserializable(value))?
                .call1((value,))?;
            write_library_at(&fields, writer, JsonLibrary::Orjson, depth + 1)
        }
        PyJsonKind::Enum => write_library_at(
            &value.getattr(intern!(py, "value"))?,
            writer,
            JsonLibrary::Orjson,
            depth + 1,
        ),
        PyJsonKind::HasIsoformat | PyJsonKind::UuidOrDecimal => {
            write_json_string(writer, &orjson_text(value)?)
        }
        _ => Err(unserializable(value)),
    }
}

/// The text of a `datetime`, `date`, `time` or `UUID`, as orjson writes it.
fn orjson_text(value: &Bound<'_, PyAny>) -> PyResult<String> {
    let py = value.py();
    let text = match classify_py_value(py, value) {
        PyJsonKind::HasIsoformat => value.call_method0(intern!(py, "isoformat"))?,
        _ => value.str()?.into_any(),
    };
    Ok(json_text(text.cast::<PyString>()?)?.into_owned())
}

#[cold]
fn unserializable(value: &Bound<'_, PyAny>) -> PyErr {
    let name = value
        .get_type()
        .name()
        .map_or_else(|_| "object".to_owned(), |name| name.to_string());
    PyTypeError::new_err(format!("Type is not JSON serializable: {name}"))
}

/// The text of a dict key. orjson, with `OPT_NON_STR_KEYS`, writes the JSON of the key's
/// value as text; ujson writes `str(key)`, and `null` for `None`.
fn key_text<'a>(
    key: &'a Bound<'_, PyAny>,
    library: JsonLibrary,
    depth: usize,
) -> PyResult<Cow<'a, str>> {
    if depth > MAX_JSON_DEPTH {
        return Err(json_depth_error());
    }
    if let Ok(text) = key.cast::<PyString>() {
        return json_text(text);
    }
    if key.is_none() {
        return Ok(Cow::Borrowed("null"));
    }
    match library {
        JsonLibrary::Ujson => Ok(Cow::Owned(json_text(&key.str()?)?.into_owned())),
        JsonLibrary::Orjson => orjson_key_text(key, depth).map(Cow::Owned),
    }
}

fn orjson_key_text(key: &Bound<'_, PyAny>, depth: usize) -> PyResult<String> {
    let py = key.py();
    if let Ok(flag) = key.cast::<PyBool>() {
        return Ok(flag.is_true().to_string());
    }
    if let Ok(number) = key.cast::<PyInt>() {
        return JsonLibrary::Orjson.int_text(number);
    }
    if let Ok(number) = key.cast::<PyFloat>() {
        let mut text = Vec::new();
        JsonLibrary::Orjson.write_float(&mut text, number.value())?;
        return Ok(String::from_utf8_lossy(&text).into_owned());
    }
    match classify_py_value(py, key) {
        PyJsonKind::Enum => key_text(
            &key.getattr(intern!(py, "value"))?,
            JsonLibrary::Orjson,
            depth + 1,
        )
        .map(Cow::into_owned),
        PyJsonKind::HasIsoformat | PyJsonKind::UuidOrDecimal => orjson_text(key),
        _ => Err(PyTypeError::new_err(
            "Dict key must a type serializable with OPT_NON_STR_KEYS",
        )),
    }
}
