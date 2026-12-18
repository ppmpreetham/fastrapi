//! This module converts a `FileResponse` into an axum response.
//! It finds the MIME type, sets the stat headers, and streams the file or the requested byte ranges.

use super::file_range::{RangeError, parse_range_header};
use super::md5::md5_hex;
use super::object::{RawHeaders, apply_raw_headers, response_status};
use crate::config::{FILE_CHUNK_SIZE, FILE_MAX_RANGES};
use crate::form::text::latin1;
use axum::body::Body;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use fastrapi_pyutil::cached_py_import;
use futures_util::StreamExt;
use pyo3::exceptions::PyRuntimeError;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyDict, PyFloat};
use pyo3::{Bound, PyAny, intern};
use std::borrow::Cow;
use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::fs;
use std::fs::Metadata;
use std::hash::BuildHasher;
use std::io;
use std::ops::Range;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncSeekExt, SeekFrom};
use tokio_util::io::ReaderStream;
use tracing::error;

cached_py_import!(FORMATDATE, "email.utils", "formatdate");

struct MimeTables {
    suffixes: HashMap<String, String>,
    encodings: HashMap<String, String>,
    types: HashMap<String, String>,
}

static MIME_TABLES: PyOnceLock<MimeTables> = PyOnceLock::new();

fn mime_tables(py: Python<'_>) -> PyResult<&'static MimeTables> {
    MIME_TABLES.get_or_try_init(py, || {
        let mimetypes = py.import(intern!(py, "mimetypes"))?;
        if mimetypes.getattr(intern!(py, "_db"))?.is_none() {
            mimetypes.call_method0(intern!(py, "init"))?;
        }
        let db = mimetypes.getattr(intern!(py, "_db"))?;
        Ok(MimeTables {
            suffixes: db.getattr(intern!(py, "suffix_map"))?.extract()?,
            encodings: db.getattr(intern!(py, "encodings_map"))?.extract()?,
            types: db
                .getattr(intern!(py, "types_map"))?
                .get_item(1)?
                .extract()?,
        })
    })
}

const fn is_separator(byte: u8) -> bool {
    byte == b'/' || (cfg!(windows) && byte == b'\\')
}

fn splitext(path: &str) -> (&str, &str) {
    let bytes = path.as_bytes();
    let filename_start = bytes
        .iter()
        .rposition(|&byte| is_separator(byte))
        .map_or(0, |index| index + 1);
    match path[filename_start..].rfind('.') {
        Some(dot)
            if path[filename_start..filename_start + dot]
                .bytes()
                .any(|byte| byte != b'.') =>
        {
            path.split_at(filename_start + dot)
        }
        _ => (path, ""),
    }
}

fn has_url_scheme(path: &str) -> bool {
    path.find(':').is_some_and(|colon| {
        colon > 1
            && path.as_bytes()[0].is_ascii_alphabetic()
            && path.as_bytes()[..colon]
                .iter()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
    })
}

pub(crate) fn guess_media_type(py: Python<'_>, path: &str) -> PyResult<Option<Cow<'static, str>>> {
    if has_url_scheme(path) {
        return py
            .import(intern!(py, "mimetypes"))?
            .call_method1(intern!(py, "guess_type"), (path,))?
            .get_item(0)?
            .extract::<Option<String>>()
            .map(|media_type| media_type.map(Cow::Owned));
    }
    let tables = mime_tables(py)?;
    let (base, ext) = splitext(path);
    if !tables.suffixes.contains_key(&ext.to_lowercase()) {
        return Ok(lookup(tables, base, ext).map(Cow::Borrowed));
    }
    let (mut base, mut ext) = (base.to_owned(), ext.to_owned());
    while let Some(suffix) = tables.suffixes.get(&ext.to_lowercase()) {
        let joined = format!("{base}{suffix}");
        let (next_base, next_ext) = splitext(&joined);
        (base, ext) = (next_base.to_owned(), next_ext.to_owned());
    }
    Ok(lookup(tables, &base, &ext).map(Cow::Borrowed))
}

fn lookup(tables: &'static MimeTables, base: &str, ext: &str) -> Option<&'static str> {
    let ext = if tables.encodings.contains_key(ext) {
        splitext(base).1
    } else {
        ext
    };
    tables.types.get(&ext.to_lowercase()).map(String::as_str)
}

/// A random 26-hex-digit boundary, the size of Starlette's `token_hex(13)`.
fn random_boundary() -> String {
    let high = RandomState::new().hash_one(0_u8);
    let low = RandomState::new().hash_one(1_u8) & 0xff_ffff_ffff;
    format!("{high:016x}{low:010x}")
}

/// Formats a float like Python's `repr` in the plain (not exponent) range that file times use.
fn py_float_repr(value: f64) -> String {
    let text = value.to_string();
    if value.is_finite() && !text.contains('.') {
        text + ".0"
    } else {
        text
    }
}

/// The `st_mtime` float of Python's `os.stat`: whole seconds (rounded down) plus
/// `nanoseconds * 1e-9`, the way CPython computes it.
fn stat_mtime(modified: SystemTime) -> f64 {
    let (secs, nanos, negative) = match modified.duration_since(UNIX_EPOCH) {
        Ok(after) => (after.as_secs(), after.subsec_nanos(), false),
        Err(err) if err.duration().subsec_nanos() == 0 => (err.duration().as_secs(), 0, true),
        Err(err) => (
            err.duration().as_secs().saturating_add(1),
            1_000_000_000 - err.duration().subsec_nanos(),
            true,
        ),
    };
    let high = u32::try_from(secs >> 32).unwrap_or(u32::MAX);
    let low = u32::try_from(secs & 0xffff_ffff).unwrap_or(u32::MAX);
    let whole = f64::from(high) * 4_294_967_296.0 + f64::from(low);
    let whole = if negative { -whole } else { whole };
    whole + f64::from(nanos) * 1e-9
}

/// The quoted ETag of Starlette's `set_stat_headers`: the md5 hex digest of `"{mtime}-{size}"`.
fn stat_etag(mtime: &str, size: &str) -> String {
    format!("\"{}\"", md5_hex(format!("{mtime}-{size}").as_bytes()))
}

/// Python's `email.utils.formatdate(mtime, usegmt=True)`, which Starlette uses for `last-modified`.
fn formatdate<'py>(mtime: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let py = mtime.py();
    let kwargs = PyDict::new(py);
    kwargs.set_item(intern!(py, "usegmt"), true)?;
    FORMATDATE.get(py)?.call((mtime,), Some(&kwargs))
}

/// The `last-modified` of a time before 1970, which httpdate cannot format. Like Starlette, it
/// comes from Python's `formatdate`, which fails where the platform has no such time.
#[cold]
fn pre_epoch_date(py: Python<'_>, mtime: f64) -> PyResult<Option<HeaderValue>> {
    Ok(HeaderValue::from_str(formatdate(PyFloat::new(py, mtime).as_any())?.extract()?).ok())
}

/// The headers of Starlette's `set_stat_headers` for a file that the server stats itself.
fn stat_headers(py: Python<'_>, metadata: &Metadata) -> PyResult<HeaderMap> {
    let size = metadata.len();
    let mut headers = HeaderMap::with_capacity(3);
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(size));
    if let Ok(modified) = metadata.modified() {
        let mtime = stat_mtime(modified);
        let last_modified = if modified >= UNIX_EPOCH {
            HeaderValue::try_from(httpdate::fmt_http_date(modified)).ok()
        } else {
            pre_epoch_date(py, mtime)?
        };
        if let Some(value) = last_modified {
            headers.insert(header::LAST_MODIFIED, value);
        }
        let etag = stat_etag(&py_float_repr(mtime), &size.to_string());
        if let Ok(value) = HeaderValue::try_from(etag) {
            headers.insert(header::ETAG, value);
        }
    }
    Ok(headers)
}

/// Starlette's `FileResponse.set_stat_headers` for a given `stat_result`. It runs once when
/// the response is made, and it uses Python's own `str` of the values so the ETag is the same.
pub(crate) fn set_stat_headers(
    headers: &Bound<'_, PyAny>,
    stat_result: &Bound<'_, PyAny>,
) -> PyResult<()> {
    let py = headers.py();
    let size = stat_result.getattr(intern!(py, "st_size"))?.str()?;
    let mtime = stat_result.getattr(intern!(py, "st_mtime"))?;
    let modified = formatdate(&mtime)?;
    let etag = stat_etag(mtime.str()?.to_str()?, size.to_str()?);
    let setdefault = intern!(py, "setdefault");
    headers.call_method1(setdefault, ("content-length", size))?;
    headers.call_method1(setdefault, ("last-modified", modified))?;
    headers.call_method1(setdefault, ("etag", etag))?;
    Ok(())
}

/// The file size and the stat headers to use when the response does not set them. A
/// `stat_result` given to the response is used as it is, without a look at the file.
fn file_stat(py: Python<'_>, result: &Bound<'_, PyAny>, path: &str) -> PyResult<(u64, HeaderMap)> {
    if let Some(stat_result) = result
        .getattr_opt(intern!(py, "stat_result"))?
        .filter(|value| !value.is_none())
    {
        let size = stat_result.getattr(intern!(py, "st_size"))?.extract()?;
        return Ok((size, HeaderMap::new()));
    }
    match py.detach(|| fs::metadata(path)) {
        Ok(metadata) if metadata.is_file() => Ok((metadata.len(), stat_headers(py, &metadata)?)),
        Ok(_) => Err(PyRuntimeError::new_err(format!(
            "File at path {path} is not a file."
        ))),
        Err(_) => Err(PyRuntimeError::new_err(format!(
            "File at path {path} does not exist."
        ))),
    }
}

/// The byte ranges to send, like Starlette's `FileResponse.__call__`. An empty list means the
/// whole file: there is no `Range`, an `If-Range` does not match, or there are too many ranges.
#[cold]
fn requested_ranges(
    result: &Bound<'_, PyAny>,
    request: &HeaderMap,
    response: &HeaderMap,
    size: u64,
) -> Result<Vec<Range<u64>>, RangeError> {
    let Some(range) = request.get(header::RANGE) else {
        return Ok(Vec::new());
    };
    if let Some(if_range) = request.get(header::IF_RANGE)
        && ![header::LAST_MODIFIED, header::ETAG]
            .iter()
            .any(|name| response.get(name) == Some(if_range))
    {
        return Ok(Vec::new());
    }
    // `_parse_range_header` is a classmethod, so `max_ranges` comes from the class.
    let max_ranges = result
        .get_type()
        .getattr(intern!(result.py(), "max_ranges"))
        .and_then(|value| value.extract::<i64>())
        .map_or(FILE_MAX_RANGES, |value| usize::try_from(value).unwrap_or(0));
    parse_range_header(&latin1(range.as_bytes()), size, max_ranges)
}

/// One byte range of the body, with its multipart header when there are several ranges.
struct FilePart {
    range: Range<u64>,
    header: Option<Bytes>,
}

/// A byte count as a `u64`.
#[inline]
fn byte_count(len: usize) -> u64 {
    u64::try_from(len).unwrap_or(u64::MAX)
}

fn file_stream(
    path: String,
    parts: Vec<FilePart>,
    closing: Option<Bytes>,
    chunk_size: usize,
) -> Body {
    Body::from_stream(async_stream::stream! {
        // The headers are already sent, so a failure aborts the connection instead of
        // ending a body shorter than its declared length.
        let mut file = match File::open(&path).await {
            Ok(file) => file,
            Err(err) => {
                error!("FileResponse could not open {path}: {err}");
                yield Err(err);
                return;
            }
        };
        for part in parts {
            let multipart = part.header.is_some();
            if let Some(header) = part.header {
                yield Ok::<Bytes, io::Error>(header);
            }
            if let Err(err) = file.seek(SeekFrom::Start(part.range.start)).await {
                error!("FileResponse could not seek in {path}: {err}");
                yield Err(err);
                return;
            }
            let length = part.range.end - part.range.start;
            let mut sent = 0_u64;
            let mut chunks = ReaderStream::with_capacity((&mut file).take(length), chunk_size);
            while let Some(chunk) = chunks.next().await {
                let chunk = match chunk {
                    Ok(chunk) => chunk,
                    Err(err) => {
                        error!("FileResponse could not read {path}: {err}");
                        yield Err(err);
                        return;
                    }
                };
                sent += byte_count(chunk.len());
                yield Ok(chunk);
            }
            if sent < length {
                error!("FileResponse: {path} became shorter while it was sent");
                yield Err(io::Error::from(io::ErrorKind::UnexpectedEof));
                return;
            }
            if multipart {
                yield Ok(Bytes::from_static(b"\r\n"));
            }
        }
        if let Some(closing) = closing {
            yield Ok(closing);
        }
    })
}

/// Sets a header from a value that is always valid header text.
fn set_header(response: &mut Response, name: HeaderName, value: String) {
    if let Ok(value) = HeaderValue::try_from(value) {
        response.headers_mut().insert(name, value);
    }
}

/// The parts of a `multipart/byteranges` body and its exact length, like Starlette's
/// `generate_multipart`.
fn multipart_parts(
    ranges: Vec<Range<u64>>,
    boundary: &str,
    content_type: &[u8],
    size: u64,
) -> (Vec<FilePart>, Bytes, u64) {
    let closing = Bytes::from(format!("--{boundary}--"));
    let mut length = byte_count(closing.len());
    let parts = ranges
        .into_iter()
        .map(|range| {
            let mut header = format!("--{boundary}\r\nContent-Type: ").into_bytes();
            header.extend_from_slice(content_type);
            header.extend_from_slice(
                format!(
                    "\r\nContent-Range: bytes {}-{}/{size}\r\n\r\n",
                    range.start,
                    range.end - 1
                )
                .as_bytes(),
            );
            length += byte_count(header.len()) + (range.end - range.start) + 2;
            FilePart {
                range,
                header: Some(Bytes::from(header)),
            }
        })
        .collect();
    (parts, closing, length)
}

/// The body and headers of a 206 response, like Starlette's `_handle_single_range` and
/// `_handle_multiple_ranges`.
#[cold]
fn partial_body(
    response: &mut Response,
    mut ranges: Vec<Range<u64>>,
    size: u64,
) -> (Vec<FilePart>, Option<Bytes>) {
    *response.status_mut() = StatusCode::PARTIAL_CONTENT;
    if ranges.len() == 1
        && let Some(range) = ranges.pop()
    {
        set_header(
            response,
            header::CONTENT_RANGE,
            format!("bytes {}-{}/{size}", range.start, range.end - 1),
        );
        set_header(
            response,
            header::CONTENT_LENGTH,
            (range.end - range.start).to_string(),
        );
        return (
            vec![FilePart {
                range,
                header: None,
            }],
            None,
        );
    }
    let boundary = random_boundary();
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .map_or(&[][..], HeaderValue::as_bytes)
        .to_vec();
    let (parts, closing, length) = multipart_parts(ranges, &boundary, &content_type, size);
    set_header(
        response,
        header::CONTENT_TYPE,
        format!("multipart/byteranges; boundary={boundary}"),
    );
    set_header(response, header::CONTENT_LENGTH, length.to_string());
    (parts, Some(closing))
}

/// Marks the 400 or 416 answer to a bad `Range` header. Like Starlette, the background task of
/// the `FileResponse` does not run after it.
#[derive(Clone, Copy)]
pub(crate) struct RangeRejected;

/// Marks a whole file shorter than one chunk, which Starlette sends in one body message.
#[derive(Clone, Copy)]
pub(crate) struct OneMessage;

/// The plain text 400 or 416 response that Starlette gives for a bad `Range` header.
#[cold]
fn range_error_response(err: RangeError, size: u64) -> Response {
    let mut response = match err {
        RangeError::Malformed(text) => (StatusCode::BAD_REQUEST, text).into_response(),
        RangeError::NotSatisfiable => (
            StatusCode::RANGE_NOT_SATISFIABLE,
            [(header::CONTENT_RANGE, format!("bytes */{size}"))],
            "",
        )
            .into_response(),
    };
    response.extensions_mut().insert(RangeRejected);
    response
}

pub fn convert_file_response(
    py: Python<'_>,
    result: &Bound<'_, PyAny>,
    request_headers: Option<&HeaderMap>,
) -> PyResult<Response> {
    let Some(path) = result
        .getattr_opt(intern!(py, "path"))
        .ok()
        .flatten()
        .filter(|value| !value.is_none())
        .and_then(|value| value.extract::<String>().ok())
    else {
        return Ok(StatusCode::INTERNAL_SERVER_ERROR.into_response());
    };
    let (size, defaults) = file_stat(py, result, &path)?;
    let mut response = Response::new(Body::empty());
    *response.status_mut() = response_status(result, StatusCode::OK);
    let mut response = apply_raw_headers(response, result, RawHeaders::All);
    // Like Starlette's `setdefault`: a stat header the response did not set goes after its own.
    let headers = response.headers_mut();
    for (name, value) in defaults {
        if let Some(name) = name
            && !headers.contains_key(&name)
        {
            headers.insert(name, value);
        }
    }
    let ranges = match request_headers {
        Some(request) => requested_ranges(result, request, response.headers(), size),
        None => Ok(Vec::new()),
    };
    let (parts, closing) = match ranges {
        Ok(ranges) if ranges.is_empty() => (
            vec![FilePart {
                range: 0..size,
                header: None,
            }],
            None,
        ),
        Ok(ranges) => partial_body(&mut response, ranges, size),
        Err(err) => return Ok(range_error_response(err, size)),
    };
    let chunk_size = result
        .getattr(intern!(py, "chunk_size"))
        .and_then(|value| value.extract::<usize>())
        .unwrap_or(FILE_CHUNK_SIZE)
        .max(1);
    if closing.is_none() && size < byte_count(chunk_size) {
        response.extensions_mut().insert(OneMessage);
    }
    *response.body_mut() = file_stream(path, parts, closing, chunk_size);
    Ok(response)
}
