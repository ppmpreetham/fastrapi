//! This module contains `ResponseType` and `ResponseFormatter`, which tell the server how to
//! serialize the return value of a route and which status code to use.
//! It also builds the response model codec of a route and validates the items of a stream.

use crate::exceptions::PyFastAPIError;
use axum::http::StatusCode;
use bytes::Bytes;
use fastrapi_pyutil::body::bytes_body;
use fastrapi_pyutil::cached_py_import;
use fastrapi_pyutil::imports::python_source_module;
use fastrapi_pyutil::json::SerializationHint;
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyBytes, PyDict, PyModule};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResponseType {
    Json,
    Html,
    PlainText,
    Redirect,
    File,
    Auto,
    /// A `response_class` other than the five built-ins: a plain return value
    /// becomes an instance of it, so its own `render` and `media_type` apply.
    Custom,
}

/// The validator and serializer of a route's response model, taken from its `TypeAdapter`
/// when the route is defined so a request calls them without a Python frame in between.
pub struct ResponseModelCodec {
    /// `validator.validate_python`.
    pub validate: Py<PyAny>,
    /// `serializer.to_json`.
    pub to_json: Py<PyAny>,
    /// `serializer.to_python`.
    pub to_python: Py<PyAny>,
    /// `from_attributes=True`.
    pub validate_options: Py<PyDict>,
    /// The `response_model_*` options.
    pub json_options: Py<PyDict>,
    /// The `response_model_*` options with `mode="json"`.
    pub python_options: Py<PyDict>,
}

#[derive(Clone)]
pub struct ResponseFormatter {
    pub response_type: ResponseType,
    pub serialization_hint: SerializationHint,
    pub default_status: Option<StatusCode>,
    pub response_model: Option<Py<PyAny>>,
    pub response_class: Option<Py<PyAny>>,
    pub dump_options: Option<Py<PyDict>>,
    pub response_adapter: Arc<PyOnceLock<ResponseModelCodec>>,
    pub stream_factory: Option<Py<PyAny>>,
}

const RESPONSE_HELPERS: &str = include_str!("../py/responses.py");

static RESPONSE_HELPERS_MODULE: PyOnceLock<Py<PyModule>> = PyOnceLock::new();

fn response_helpers(py: Python<'_>) -> PyResult<&Bound<'_, PyModule>> {
    RESPONSE_HELPERS_MODULE
        .get_or_try_init(py, || {
            python_source_module(
                py,
                RESPONSE_HELPERS,
                c"fastrapi/_responses.py",
                c"fastrapi._responses",
            )
            .map(Bound::unbind)
        })
        .map(|module| module.bind(py))
}

pub(crate) fn validate_stream_item<'py>(
    py: Python<'py>,
    adapter: &Bound<'py, PyAny>,
    item: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    response_helpers(py)?
        .getattr(intern!(py, "_validate_response"))?
        .call1((adapter, item))
}

cached_py_import!(TYPE_ADAPTER, "pydantic", "TypeAdapter");
cached_py_import!(
    SCHEMA_GENERATION_ERROR,
    "pydantic.errors",
    "PydanticSchemaGenerationError"
);

/// The `TypeAdapter` of a response model. Like FastAPI's `create_model_field`, a type
/// pydantic can't build a schema for raises `FastAPIError`.
pub fn response_type_adapter<'py>(model: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let py = model.py();
    let kwargs = PyDict::new(py);
    kwargs.set_item(intern!(py, "_parent_depth"), 0)?;
    TYPE_ADAPTER
        .get(py)?
        .call((model,), Some(&kwargs))
        .map_err(|err| {
            if !SCHEMA_GENERATION_ERROR
                .get(py)
                .is_ok_and(|class| err.is_instance(py, class))
            {
                return err;
            }
            let type_name = model.str().map_or_else(|_| "?".into(), |name| name.to_string());
            PyErr::from_type(
                py.get_type::<PyFastAPIError>(),
                format!(
                    "Invalid args for response field! Hint: check that {type_name} is a valid Pydantic field type. If you are using a return type annotation that is not a valid Pydantic field (e.g. Union[Response, dict, None]) you can disable generating the response model from the type annotation with the path operation decorator parameter response_model=None. Read more: https://fastapi.tiangolo.com/tutorial/response-model/"
                ),
            )
        })
}

/// Takes the validator and serializer out of the model's `TypeAdapter`. An adapter whose
/// schema is not built yet (an unresolved forward reference) keeps its own lazy methods.
fn response_model_codec(
    py: Python<'_>,
    formatter: &ResponseFormatter,
    model: &Py<PyAny>,
) -> PyResult<ResponseModelCodec> {
    let adapter = response_type_adapter(model.bind(py))?;
    let complete = adapter
        .getattr(intern!(py, "pydantic_complete"))
        .and_then(|complete| complete.is_truthy())
        .unwrap_or(false);
    let (validate, to_json, to_python) = if complete {
        let validator = adapter.getattr(intern!(py, "validator"))?;
        let serializer = adapter.getattr(intern!(py, "serializer"))?;
        (
            validator.getattr(intern!(py, "validate_python"))?,
            serializer.getattr(intern!(py, "to_json"))?,
            serializer.getattr(intern!(py, "to_python"))?,
        )
    } else {
        response_helpers(py)?
            .getattr(intern!(py, "lazy_codec"))?
            .call1((&adapter,))?
            .extract()?
    };
    let validate_options = PyDict::new(py);
    validate_options.set_item(intern!(py, "from_attributes"), true)?;
    let json_options = match &formatter.dump_options {
        Some(options) => options.bind(py).copy()?,
        None => PyDict::new(py),
    };
    // FastAPI always passes `by_alias`, so `False` overrides the model's `serialize_by_alias`.
    if !json_options.contains(intern!(py, "by_alias"))? {
        json_options.set_item(intern!(py, "by_alias"), false)?;
    }
    let python_options = json_options.copy()?;
    python_options.set_item(intern!(py, "mode"), intern!(py, "json"))?;
    Ok(ResponseModelCodec {
        validate: validate.unbind(),
        to_json: to_json.unbind(),
        to_python: to_python.unbind(),
        validate_options: validate_options.unbind(),
        json_options: json_options.unbind(),
        python_options: python_options.unbind(),
    })
}

pub(crate) fn response_adapter<'a>(
    py: Python<'_>,
    formatter: &'a ResponseFormatter,
    model: &Py<PyAny>,
) -> PyResult<&'a ResponseModelCodec> {
    formatter
        .response_adapter
        .get_or_try_init(py, || response_model_codec(py, formatter, model))
}

/// Builds the route's response model adapter when the route is defined, as FastAPI does.
pub fn prepare_response_model(py: Python<'_>, formatter: &ResponseFormatter) -> PyResult<()> {
    match formatter
        .response_model
        .as_ref()
        .filter(|model| !model.bind(py).is_none())
    {
        Some(model) => response_adapter(py, formatter, model).map(drop),
        None => Ok(()),
    }
}

#[cold]
fn response_error(py: Python<'_>, err: &PyErr, content: &Bound<'_, PyAny>) -> PyErr {
    response_helpers(py)
        .and_then(|helpers| {
            helpers
                .getattr(intern!(py, "response_error"))?
                .call1((err.value(py), content))
        })
        .map_or_else(|failed| failed, PyErr::from_value)
}

/// Validates a return value against the response model like FastAPI's `ModelField.validate`:
/// the value itself is validated with `from_attributes=True`, nothing is dumped first.
#[inline]
fn validate_response_model<'py>(
    py: Python<'py>,
    codec: &ResponseModelCodec,
    content: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    codec
        .validate
        .bind(py)
        .call((content,), Some(codec.validate_options.bind(py)))
        .map_err(|err| response_error(py, &err, content))
}

/// FastAPI's `serialize_response(dump_json=True)`: validate, then dump straight to JSON bytes.
#[inline]
pub(crate) fn serialize_response_model(
    py: Python<'_>,
    codec: &ResponseModelCodec,
    content: &Bound<'_, PyAny>,
) -> PyResult<Bytes> {
    let value = validate_response_model(py, codec, content)?;
    let json = codec
        .to_json
        .bind(py)
        .call((value,), Some(codec.json_options.bind(py)))?;
    Ok(bytes_body(json.cast::<PyBytes>()?))
}

/// FastAPI's `serialize_response(dump_json=False)`: validate, then dump to JSON-compatible
/// Python data that the route's `response_class` renders.
pub(crate) fn dump_response_model<'py>(
    py: Python<'py>,
    codec: &ResponseModelCodec,
    content: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let value = validate_response_model(py, codec, content)?;
    codec
        .to_python
        .bind(py)
        .call((value,), Some(codec.python_options.bind(py)))
}
