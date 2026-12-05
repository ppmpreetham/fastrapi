//! The `Cookie` header of a request, read like Starlette's `cookie_parser`.

use pyo3::prelude::*;
use pyo3::types::PyDict;
use std::borrow::Cow;

/// The value of a cookie without its quotes, like Python's `http.cookies._unquote`.
#[must_use]
pub fn unquote_cookie(value: &str) -> Cow<'_, str> {
    let Some(inner) = value
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
    else {
        return Cow::Borrowed(value);
    };
    if !inner.contains('\\') {
        return Cow::Borrowed(inner);
    }
    let bytes = inner.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while let Some(&byte) = bytes.get(index) {
        let Some(&next) = bytes.get(index + 1).filter(|_| byte == b'\\') else {
            decoded.push(byte);
            index += 1;
            continue;
        };
        let octal = bytes
            .get(index + 1..index + 4)
            .filter(|digits| digits.iter().all(|digit| (b'0'..=b'7').contains(digit)));
        if let Some(digits) = octal {
            decoded.push(digits.iter().fold(0u8, |acc, digit| {
                acc.wrapping_mul(8).wrapping_add(digit - b'0')
            }));
            index += 4;
        } else {
            decoded.push(next);
            index += 2;
        }
    }
    Cow::Owned(String::from_utf8_lossy(&decoded).into_owned())
}

/// The name and the value of each cookie in `header`. Like Starlette, a chunk without `=` is a
/// value with an empty name, and a chunk that is empty after the strip is skipped.
fn parse_cookies(header: &str) -> impl Iterator<Item = (&str, Cow<'_, str>)> {
    header
        .split(';')
        .map(|chunk| chunk.split_once('=').unwrap_or(("", chunk)))
        .map(|(name, value)| (name.trim(), value.trim()))
        .filter(|(name, value)| !name.is_empty() || !value.is_empty())
        .map(|(name, value)| (name, unquote_cookie(value)))
}

/// The `request.cookies` dict of the `Cookie` header values in `headers`.
pub(crate) fn cookie_dict<'a, 'py>(
    py: Python<'py>,
    headers: impl IntoIterator<Item = &'a str>,
) -> PyResult<Bound<'py, PyDict>> {
    let dict = PyDict::new(py);
    headers
        .into_iter()
        .flat_map(parse_cookies)
        .try_for_each(|(name, value)| dict.set_item(name, value))?;
    Ok(dict)
}
