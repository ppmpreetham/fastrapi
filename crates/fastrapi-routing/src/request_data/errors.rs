//! The validation errors of the request data, and the 422 response that they make.

use crate::kernel_validation::kernel_error_object;
use crate::params::ParsedParameter;
use crate::params::errors_with_loc;
use axum::http::header::CONTENT_TYPE;
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use fastrapi_core::params::ParameterSource;
use fastrapi_http::exceptions::{
    is_default_handler, request_validation_error, request_validation_error_type,
};
use fastrapi_http::request::input::RequestInput;
use fastrapi_pyutil::cached_py_import;
use fastrapi_pyutil::json::{write_json_string, write_py_json};
use pydantic_core_kernel::{ErrorDetail, LocItem};
use pyo3::exceptions::{PyRuntimeError, PyValueError};
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::types::{PyAny, PyDict, PyList, PyString, PyTuple};
use smallvec::SmallVec;

cached_py_import!(VALIDATION_ERROR, "pydantic_core", "ValidationError");

enum ErrorItem<'py> {
    Missing {
        source: &'static str,
        alias: Option<Bound<'py, PyString>>,
    },
    Python(Bound<'py, PyAny>),
    Kernel(ErrorDetail),
}

pub enum Rejection {
    Python(PyErr),
    Response(Response),
}

impl From<PyErr> for Rejection {
    fn from(err: PyErr) -> Self {
        Self::Python(err)
    }
}

impl ErrorItem<'_> {
    /// The position of the item's source in FastAPI's error order.
    fn rank(&self) -> usize {
        let source = match self {
            Self::Missing { source, .. } => (*source).to_owned(),
            Self::Python(error) => error
                .get_item(intern!(error.py(), "loc"))
                .and_then(|loc| loc.get_item(0))
                .and_then(|source| source.extract())
                .unwrap_or_default(),
            Self::Kernel(detail) => match detail.loc.first() {
                Some(LocItem::S(source)) => source.clone(),
                _ => String::new(),
            },
        };
        ["path", "query", "header", "cookie"]
            .iter()
            .position(|name| *name == source)
            .unwrap_or(4)
    }
}

pub struct Errors<'py> {
    py: Python<'py>,
    items: SmallVec<[ErrorItem<'py>; 2]>,
}

impl<'py> Errors<'py> {
    #[must_use]
    pub const fn new(py: Python<'py>) -> Self {
        Self {
            py,
            items: SmallVec::new_const(),
        }
    }

    pub(super) fn extend(&mut self, errors: &Bound<'py, PyAny>) -> PyResult<()> {
        for error in errors.try_iter()? {
            self.items.push(ErrorItem::Python(error?));
        }
        Ok(())
    }

    /// Adds the errors that the kernel validation of a body found.
    pub(super) fn extend_kernel(&mut self, details: Vec<ErrorDetail>) {
        self.items
            .extend(details.into_iter().map(ErrorItem::Kernel));
    }

    pub(super) fn missing(&mut self, loc: Loc<'_>) {
        self.items.push(match loc {
            Loc::Field(param) => ErrorItem::Missing {
                source: source_name(&param.source),
                alias: Some(param.alias_py.bind(self.py).clone()),
            },
            Loc::Alias(source, alias) => ErrorItem::Missing {
                source: source_name(source),
                alias: Some(alias.bind(self.py).clone()),
            },
            Loc::Source(source) => ErrorItem::Missing {
                source: source_name(source),
                alias: None,
            },
        });
    }

    pub(super) fn rejected(&mut self, err: PyErr, loc: Loc<'_>) -> PyResult<()> {
        self.rejected_renamed(err, loc, None)
    }

    pub(super) fn rejected_renamed(
        &mut self,
        err: PyErr,
        loc: Loc<'_>,
        renames: Option<&Py<PyAny>>,
    ) -> PyResult<()> {
        if !VALIDATION_ERROR.is_instance(self.py, err.value(self.py)) {
            return Err(err);
        }
        let errors = errors_with_loc(self.py)?.call1((
            err.value(self.py),
            loc.tuple(self.py)?,
            renames.map(|renames| renames.bind(self.py)),
        ))?;
        self.extend(&errors)
    }

    fn missing_dict(
        &self,
        source: &str,
        alias: Option<&Bound<'py, PyString>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = self.py;
        let loc = match alias {
            Some(alias) => PyTuple::new(py, [PyString::new(py, source), alias.clone()])?,
            None => PyTuple::new(py, [source])?,
        };
        let error = PyDict::new(py);
        error.set_item(intern!(py, "type"), intern!(py, "missing"))?;
        error.set_item(intern!(py, "loc"), loc)?;
        error.set_item(intern!(py, "msg"), intern!(py, "Field required"))?;
        error.set_item(intern!(py, "input"), py.None())?;
        Ok(error.into_any())
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn into_list(mut self) -> PyResult<Option<Bound<'py, PyList>>> {
        if self.items.is_empty() {
            return Ok(None);
        }
        self.items.sort_by_key(ErrorItem::rank);
        let list = PyList::empty(self.py);
        for item in &self.items {
            match item {
                ErrorItem::Missing { source, alias } => {
                    list.append(self.missing_dict(source, alias.as_ref())?)?;
                }
                ErrorItem::Python(error) => list.append(error)?,
                ErrorItem::Kernel(detail) => list.append(kernel_error_object(self.py, detail)?)?,
            }
        }
        Ok(Some(list))
    }

    pub fn check(self, body: impl FnOnce() -> PyResult<Option<Bound<'py, PyAny>>>) -> PyResult<()> {
        let py = self.py;
        match self.into_list()? {
            None => Ok(()),
            Some(list) => Err(request_validation_error(py, list.into_any(), body()?)),
        }
    }

    fn json(&mut self) -> PyResult<Vec<u8>> {
        self.items.sort_by_key(ErrorItem::rank);
        let mut out = Vec::with_capacity(128);
        out.extend_from_slice(b"{\"detail\":[");
        for (index, item) in self.items.iter().enumerate() {
            if index > 0 {
                out.push(b',');
            }
            match item {
                ErrorItem::Missing { source, alias } => {
                    out.extend_from_slice(b"{\"type\":\"missing\",\"loc\":[");
                    write_json_string(&mut out, source)?;
                    if let Some(alias) = alias {
                        out.push(b',');
                        write_json_string(&mut out, alias.to_str()?)?;
                    }
                    out.extend_from_slice(b"],\"msg\":\"Field required\",\"input\":null}");
                }
                ErrorItem::Python(error) => write_py_json(self.py, error, &mut out)?,
                ErrorItem::Kernel(detail) => serde_json::to_writer(&mut out, detail)
                    .map_err(|err| PyValueError::new_err(err.to_string()))?,
            }
        }
        out.extend_from_slice(b"]}");
        Ok(out)
    }

    pub fn into_error(self, body: impl FnOnce() -> PyResult<Option<Bound<'py, PyAny>>>) -> PyErr {
        self.check(body)
            .err()
            .unwrap_or_else(|| PyRuntimeError::new_err("validation errors disappeared"))
    }

    pub fn reject(
        mut self,
        input: &RequestInput<'_>,
        body: impl FnOnce() -> PyResult<Option<Bound<'py, PyAny>>>,
    ) -> Rejection {
        if input.raised_error().is_some() || has_validation_handler(self.py, input) {
            return Rejection::Python(self.into_error(body));
        }
        match self.json() {
            Ok(body) => Rejection::Response(
                (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    [(CONTENT_TYPE, HeaderValue::from_static("application/json"))],
                    body,
                )
                    .into_response(),
            ),
            Err(err) => Rejection::Python(err),
        }
    }
}

fn has_validation_handler(py: Python<'_>, input: &RequestInput<'_>) -> bool {
    let Some(registry) = input
        .server()
        .and_then(|server| server.exception_handlers())
    else {
        return false;
    };
    registry
        .bind(py)
        .get_item(request_validation_error_type(py))
        .ok()
        .flatten()
        .is_some_and(|handler| !is_default_handler(&handler))
}

const fn source_name(source: &ParameterSource) -> &'static str {
    match source {
        ParameterSource::Path => "path",
        ParameterSource::Query => "query",
        ParameterSource::Header => "header",
        ParameterSource::Cookie => "cookie",
        ParameterSource::Body
        | ParameterSource::BackgroundTasks
        | ParameterSource::SecurityScopes => "body",
    }
}

#[derive(Clone, Copy)]
pub(super) enum Loc<'a> {
    Field(&'a ParsedParameter),
    Alias(&'a ParameterSource, &'a Py<PyString>),
    Source(&'a ParameterSource),
}

impl Loc<'_> {
    fn tuple(self, py: Python<'_>) -> PyResult<Bound<'_, PyTuple>> {
        match self {
            Self::Field(param) => PyTuple::new(
                py,
                [
                    PyString::new(py, source_name(&param.source)),
                    param.alias_py.bind(py).clone(),
                ],
            ),
            Self::Alias(source, alias) => PyTuple::new(
                py,
                [
                    PyString::new(py, source_name(source)),
                    alias.bind(py).clone(),
                ],
            ),
            Self::Source(source) => PyTuple::new(py, [source_name(source)]),
        }
    }
}
