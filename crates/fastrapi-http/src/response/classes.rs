//! This module contains the Python response classes, for example `JSONResponse`, `RedirectResponse`, and `FileResponse`.

use super::file::{guess_media_type, set_stat_headers};
use crate::config::{FILE_CHUNK_SIZE, FILE_MAX_RANGES, LOCATION_ENCODE};
use crate::exceptions::deprecation_warning_type;
use crate::macros::{define_response_class, response_api_methods};
use crate::render::{
    HeadersArg, RenderOverrides, headers as response_headers, init_headers, response_parts,
};
use fastrapi_pyutil::cached_py_import;
use fastrapi_pyutil::json::{JsonLibrary, library_json_bytes};
use percent_encoding::utf8_percent_encode;
use pyo3::ffi::c_str;
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict, PyList, PyType};
use pyo3::{Bound, Py, PyAny, intern, pyclass, pymethods};
use std::borrow::Cow;

define_response_class!(@base PyResponse, "Response", 200);

impl PyResponse {
    pub fn empty(py: Python<'_>) -> PyResult<Self> {
        Ok(Self {
            content: py.None(),
            status_code: 200,
            headers: None,
            media_type: None,
            background: None,
            raw_headers: PyList::empty(py).unbind(),
            body: PyBytes::new(py, b"").into_any().unbind(),
            charset: "utf-8".to_owned(),
        })
    }
}
define_response_class!(PyHTMLResponse, "HTMLResponse", 200);
define_response_class!(PyJSONResponse, "JSONResponse", 200);
/// A deprecated `JSONResponse` subclass of FastAPI that writes its JSON as `$library` does.
/// Like FastAPI's, each instance warns that the class is deprecated.
macro_rules! json_response_subclass {
    ($(#[$meta:meta])* $struct_name:ident, $py_name:literal, $library:expr) => {
        $(#[$meta])*
        #[pyclass(name = $py_name, module = "fastrapi.responses", extends = PyJSONResponse, subclass)]
        pub struct $struct_name;

        #[pymethods]
        impl $struct_name {
            #[new]
            #[classmethod]
            #[pyo3(signature = (content=None, status_code=200, headers=None, media_type=None, background=None))]
            fn new(
                cls: &Bound<'_, PyType>,
                content: Option<Py<PyAny>>,
                status_code: u16,
                headers: Option<HeadersArg>,
                media_type: Option<String>,
                background: Option<Py<PyAny>>,
            ) -> PyResult<PyClassInitializer<Self>> {
                let py = cls.py();
                PyErr::warn(py, deprecation_warning_type(py), c_str!(concat!(
                    $py_name,
                    " is deprecated, FastAPI now serializes data directly to JSON bytes via Pydantic when a return type or response model is set, which is faster and doesn't need a custom response class. Read more in the FastAPI docs: https://fastapi.tiangolo.com/advanced/custom-response/#orjson-or-response-model and https://fastapi.tiangolo.com/tutorial/response-model/"
                )), 1)?;
                let overrides = RenderOverrides::of::<Self>(cls);
                let parts = response_parts(py, $py_name, overrides, content, status_code, headers.map(|headers| headers.0), media_type, background)?;
                Ok(PyClassInitializer::from(PyResponse::empty(py)?)
                    .add_subclass(PyJSONResponse::from_response_parts(parts))
                    .add_subclass(Self))
            }

            fn render<'py>(&self, content: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
                library_json_bytes(content, $library).map(Bound::into_any)
            }
        }
    };
}

json_response_subclass!(
    /// JSON response using the orjson library to serialize data to JSON.
    ///
    /// **Deprecated**: `ORJSONResponse` is deprecated. FastAPI now serializes data
    /// directly to JSON bytes via Pydantic when a return type or response model is
    /// set, which is faster and doesn't need a custom response class.
    ///
    /// Read more in the
    /// [FastAPI docs for Custom Response](https://fastapi.tiangolo.com/advanced/custom-response/#orjson-or-response-model)
    /// and the
    /// [FastAPI docs for Response Model](https://fastapi.tiangolo.com/tutorial/response-model/).
    ///
    /// **Note**: `orjson` is not included with FastAPI and must be installed
    /// separately, e.g. `pip install orjson`.
    PyORJSONResponse,
    "ORJSONResponse",
    JsonLibrary::Orjson
);
json_response_subclass!(
    /// JSON response using the ujson library to serialize data to JSON.
    ///
    /// **Deprecated**: `UJSONResponse` is deprecated. FastAPI now serializes data
    /// directly to JSON bytes via Pydantic when a return type or response model is
    /// set, which is faster and doesn't need a custom response class.
    ///
    /// Read more in the
    /// [FastAPI docs for Custom Response](https://fastapi.tiangolo.com/advanced/custom-response/#orjson-or-response-model)
    /// and the
    /// [FastAPI docs for Response Model](https://fastapi.tiangolo.com/tutorial/response-model/).
    ///
    /// **Note**: `ujson` is not included with FastAPI and must be installed
    /// separately, e.g. `pip install ujson`.
    PyUJSONResponse,
    "UJSONResponse",
    JsonLibrary::Ujson
);
define_response_class!(PyPlainTextResponse, "PlainTextResponse", 200);
define_response_class!(PyStreamingResponse, "StreamingResponse", 200);

cached_py_import!(
    ITERATE_IN_THREADPOOL,
    "starlette.concurrency",
    "iterate_in_threadpool"
);

#[pymethods]
impl PyStreamingResponse {
    /// Starlette's `body_iterator`: the content when it is an async iterable, else the
    /// content iterated in the thread pool.
    #[getter]
    fn body_iterator<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let content = self.content.bind(py);
        if content.hasattr(intern!(py, "__aiter__"))? {
            return Ok(content.clone());
        }
        ITERATE_IN_THREADPOOL.get(py)?.call1((content,))
    }

    /// A new `body_iterator` is the content that the response streams.
    #[setter]
    fn set_body_iterator(&mut self, iterator: Py<PyAny>) {
        self.content = iterator;
    }
}

#[pyclass(
    name = "RedirectResponse",
    module = "fastrapi.responses",
    extends = PyResponse,
    subclass,
    from_py_object
)]
#[derive(Clone)]
pub struct PyRedirectResponse {
    #[pyo3(get, set)]
    pub url: String,
    #[pyo3(get, set)]
    pub status_code: u16,
    pub headers: Option<Py<PyDict>>,
    #[pyo3(get, set)]
    pub background: Option<Py<PyAny>>,
    #[pyo3(get, set)]
    pub raw_headers: Py<PyList>,
    #[pyo3(get, set)]
    pub body: Py<PyAny>,
    #[pyo3(get, set)]
    pub charset: String,
    #[pyo3(get, set)]
    pub media_type: Option<String>,
}

#[pyclass(
    name = "FileResponse",
    module = "fastrapi.responses",
    extends = PyResponse,
    subclass,
    from_py_object
)]
#[derive(Clone)]
pub struct PyFileResponse {
    #[pyo3(get, set)]
    pub path: String,
    #[pyo3(get, set)]
    pub status_code: u16,
    pub headers: Option<Py<PyDict>>,
    #[pyo3(get, set)]
    pub media_type: Option<String>,
    #[pyo3(get, set)]
    pub filename: Option<String>,
    #[pyo3(get, set)]
    pub background: Option<Py<PyAny>>,
    #[pyo3(get, set)]
    pub raw_headers: Py<PyList>,
    #[pyo3(get, set)]
    pub body: Py<PyAny>,
    #[pyo3(get, set)]
    pub charset: String,
    #[pyo3(get, set)]
    pub stat_result: Option<Py<PyAny>>,
    #[pyo3(get, set)]
    pub content_disposition_type: String,
}

response_api_methods!(PyRedirectResponse, "RedirectResponse");
response_api_methods!(PyFileResponse, "FileResponse");

#[pymethods]
impl PyFileResponse {
    #[classattr]
    const fn chunk_size() -> usize {
        FILE_CHUNK_SIZE
    }

    #[classattr]
    const fn max_ranges() -> usize {
        FILE_MAX_RANGES
    }

    #[new]
    #[pyo3(signature = (
        path,
        status_code=200,
        headers=None,
        media_type=None,
        background=None,
        filename=None,
        stat_result=None,
        content_disposition_type="attachment".to_owned()
    ))]
    #[expect(
        clippy::too_many_arguments,
        reason = "the signature copies Starlette's FileResponse"
    )]
    fn new(
        py: Python<'_>,
        path: &Bound<'_, PyAny>,
        status_code: u16,
        headers: Option<HeadersArg>,
        media_type: Option<String>,
        background: Option<Py<PyAny>>,
        filename: Option<String>,
        stat_result: Option<Py<PyAny>>,
        content_disposition_type: String,
    ) -> PyResult<PyClassInitializer<Self>> {
        let headers = headers.map(|headers| headers.0.into_bound(py));
        let path = py
            .import(intern!(py, "os"))?
            .getattr(intern!(py, "fspath"))?
            .call1((path,))?
            .extract::<String>()?;
        let media_type = match media_type {
            Some(media_type) => media_type,
            None => guess_media_type(py, filename.as_deref().unwrap_or(&path))?
                .unwrap_or_else(|| "application/octet-stream".to_owned()),
        };
        let raw_headers = init_headers(
            py,
            headers.as_ref().map(Bound::as_any),
            None,
            status_code,
            Some(&media_type),
            "utf-8",
        )?;
        let mutable = response_headers(py, &raw_headers)?;
        let setdefault = intern!(py, "setdefault");
        mutable.call_method1(setdefault, ("accept-ranges", "bytes"))?;
        if let Some(filename) = &filename {
            let encoded = py
                .import(intern!(py, "urllib.parse"))?
                .getattr(intern!(py, "quote"))?
                .call1((filename,))?
                .extract::<String>()?;
            let disposition = if encoded == *filename {
                format!("{content_disposition_type}; filename=\"{filename}\"")
            } else {
                format!("{content_disposition_type}; filename*=utf-8''{encoded}")
            };
            mutable.call_method1(setdefault, ("content-disposition", disposition))?;
        }
        if let Some(stat_result) = &stat_result {
            set_stat_headers(&mutable, stat_result.bind(py))?;
        }
        Ok(
            PyClassInitializer::from(PyResponse::empty(py)?).add_subclass(Self {
                path,
                status_code,
                headers: headers.map(Bound::unbind),
                media_type: Some(media_type),
                filename,
                background,
                raw_headers,
                body: py.None(),
                charset: "utf-8".to_owned(),
                stat_result,
                content_disposition_type,
            }),
        )
    }

    fn __repr__(&self) -> String {
        format!("FileResponse(path={:?})", self.path)
    }
}

/// The `location` header of a redirect to `url`, quoted like Starlette's `RedirectResponse`.
pub(crate) fn quoted_location(url: &str) -> Cow<'_, str> {
    utf8_percent_encode(url, LOCATION_ENCODE).into()
}

#[pymethods]
impl PyRedirectResponse {
    #[new]
    #[pyo3(signature = (url, status_code=307, headers=None, background=None))]
    fn new(
        py: Python<'_>,
        url: &Bound<'_, PyAny>,
        status_code: u16,
        headers: Option<HeadersArg>,
        background: Option<Py<PyAny>>,
    ) -> PyResult<PyClassInitializer<Self>> {
        let url: String = url.str()?.extract()?;
        let headers = headers.map(|headers| headers.0);
        let body = PyBytes::new(py, b"").into_any().unbind();
        let raw_headers = init_headers(
            py,
            headers.as_ref().map(|h| h.bind(py).as_any()),
            Some(body.bind(py)),
            status_code,
            None,
            "utf-8",
        )?;
        response_headers(py, &raw_headers)?
            .set_item(intern!(py, "location"), quoted_location(&url))?;
        Ok(
            PyClassInitializer::from(PyResponse::empty(py)?).add_subclass(Self {
                url,
                status_code,
                headers,
                background,
                raw_headers,
                body,
                charset: "utf-8".to_owned(),
                media_type: None,
            }),
        )
    }
}
