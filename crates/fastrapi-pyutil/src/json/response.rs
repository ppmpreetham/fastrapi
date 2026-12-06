//! The axum JSON responses.

use super::classify::SerializationHint;
use super::plain::write_plain_json;
use super::write::{write_dataclass_json, write_py_json, write_pydantic_model_json_opts};
use axum::body::Body;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response as AxumResponse;
use bytes::buf::Writer;
use bytes::{BufMut, Bytes, BytesMut};
use pyo3::Bound;
use pyo3::prelude::*;
use pyo3::types::{PyAny, PyDict};
use simd_json::OwnedValue as Value;
use std::cell::RefCell;

thread_local! {
    static RESPONSE_BUF: RefCell<BytesMut> = RefCell::new(BytesMut::with_capacity(1024));
}

#[inline]
#[must_use]
pub fn json_response(py: Python<'_>, value: &Value) -> AxumResponse {
    json_response_with_status(py, StatusCode::OK, value)
}

#[inline]
pub fn json_response_with_status(
    py: Python<'_>,
    status: StatusCode,
    value: &Value,
) -> AxumResponse {
    let json_bytes = py.detach(|| simd_json::to_vec(value).unwrap_or_default());

    AxumResponse::builder()
        .status(status)
        .header(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        )
        .body(Body::from(json_bytes))
        .expect("Failed to build validation response")
}

#[inline]
pub fn py_json_response_with_status(
    py: Python<'_>,
    status: StatusCode,
    value: &Bound<'_, PyAny>,
) -> PyResult<AxumResponse> {
    py_json_response_with_status_hint(py, status, value, SerializationHint::Unknown)
}

#[inline]
pub fn py_json_response_with_status_hint(
    py: Python<'_>,
    status: StatusCode,
    value: &Bound<'_, PyAny>,
    hint: SerializationHint,
) -> PyResult<AxumResponse> {
    py_json_response_with_dump_options(py, status, value, hint, None)
}

#[inline]
pub fn py_json_response_with_dump_options(
    py: Python<'_>,
    status: StatusCode,
    value: &Bound<'_, PyAny>,
    hint: SerializationHint,
    dump_options: Option<&Bound<'_, PyDict>>,
) -> PyResult<AxumResponse> {
    let bytes = buffered_json(|writer| {
        let written = match hint {
            SerializationHint::PydanticModel => {
                write_pydantic_model_json_opts(py, value, writer, dump_options)?
            }
            SerializationHint::Dataclass => write_dataclass_json(py, value, writer)?,
            SerializationHint::PlainDict | SerializationHint::Unknown => false,
        };
        if !written {
            write_py_json(py, value, writer)?;
        }
        Ok(true)
    })?;
    Ok(json_body_response(status, bytes.unwrap_or_default()))
}

/// The JSON response of `value` as `json.dumps` writes it, or `None` when `value` is not
/// made of exact JSON types.
#[inline]
pub fn plain_json_response_with_status(
    status: StatusCode,
    value: &Bound<'_, PyAny>,
) -> PyResult<Option<AxumResponse>> {
    let bytes = buffered_json(|writer| write_plain_json(value, writer))?;
    Ok(bytes.map(|bytes| json_body_response(status, bytes)))
}

/// Runs `write` on the reused buffer of this thread. it gives the bytes when `write` returns `true`.
#[inline]
fn buffered_json(
    write: impl FnOnce(&mut Writer<&mut BytesMut>) -> PyResult<bool>,
) -> PyResult<Option<Bytes>> {
    RESPONSE_BUF.with(|cell| {
        let mut buf = cell.take();
        buf.clear();
        let written = write(&mut (&mut buf).writer());
        let bytes = matches!(written, Ok(true)).then(|| buf.split().freeze());
        cell.replace(buf);
        written.map(|_| bytes)
    })
}

#[inline]
fn json_body_response(status: StatusCode, bytes: Bytes) -> AxumResponse {
    AxumResponse::builder()
        .status(status)
        .header(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        )
        .body(Body::from(bytes))
        .expect("Failed to build response")
}

#[inline]
pub fn py_json_response(py: Python<'_>, value: &Bound<'_, PyAny>) -> PyResult<AxumResponse> {
    py_json_response_with_status(py, StatusCode::OK, value)
}
