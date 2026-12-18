//! This module contains the `UploadFile` class.
//! The class keeps the data of a file from a request.
//! Its `read`, `write`, `seek`, and `close` methods are asynchronous in Python.

use bytes::{Bytes, BytesMut};
use fastrapi_pyutil::cached_py_import;
use fastrapi_pyutil::subclass::NativeSubclass;
use fastrapi_runtime::blocking::run_python;
use fastrapi_runtime::py_bridge;
use parking_lot::Mutex;
use pyo3::Bound;
use pyo3::exceptions::PyRuntimeError;
use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::types::{PyAny, PyBytes, PyDict, PyType};
use std::cmp::min;
use std::mem::take;
use std::sync::Arc;

cached_py_import!(TEMPFILE_MODULE, "tempfile");
cached_py_import!(STARLETTE_DATASTRUCTURES, "starlette.datastructures");
cached_py_import!(
    STARLETTE_UPLOAD_FILE,
    "starlette.datastructures",
    "UploadFile"
);

const SPOOL_MAX_MEM: usize = 1024 * 1024;

/// A file uploaded in a request.
///
/// Define it as a *path operation function* (or dependency) parameter.
///
/// If you are using a regular `def` function, you can use the `upload_file.file`
/// attribute to access the raw standard Python file (blocking, not async), useful and
/// needed for non-async code.
///
/// Read more about it in the
/// [FastAPI docs for Request Files](https://fastapi.tiangolo.com/tutorial/request-files/).
///
/// ## Example
///
/// ```python
/// from typing import Annotated
///
/// from fastrapi import FastAPI, File, UploadFile
///
/// app = FastAPI()
///
///
/// @app.post("/files/")
/// async def create_file(file: Annotated[bytes, File()]):
///     return {"file_size": len(file)}
///
///
/// @app.post("/uploadfile/")
/// async def create_upload_file(file: UploadFile):
///     return {"filename": file.filename}
/// ```
#[pyclass(name = "UploadFile", module = "fastrapi.datastructures", subclass)]
pub struct PyUploadFile {
    #[pyo3(get, set)]
    pub filename: Option<String>,
    #[pyo3(get)]
    pub content_type: Option<String>,
    #[pyo3(get, set)]
    pub size: Option<u64>,
    file_content: Bytes,
    cursor: usize,
    /// whether `close()` closed the in-memory content, as it closes a Starlette upload's file.
    closed: bool,
    file_obj: Option<Py<PyAny>>,
    headers: Option<Py<PyAny>>,
    raw_headers: Arc<[(String, String)]>,
}

static PUBLIC_TYPE: NativeSubclass = NativeSubclass::new(
    "starlette.datastructures",
    "UploadFile",
    "fastrapi.datastructures",
);

/// The `UploadFile` class users see, which is also a Starlette `UploadFile`.
pub fn upload_file_type(py: Python<'_>) -> PyResult<&Bound<'_, PyType>> {
    PUBLIC_TYPE.get::<PyUploadFile>(py)
}

/// Carries an upload built in Rust into the public class's constructor.
#[pyclass(frozen)]
struct ParsedUpload(Mutex<Option<PyUploadFile>>);

impl ParsedUpload {
    fn take(file: &Bound<'_, PyAny>) -> Option<PyUploadFile> {
        file.cast::<Self>().ok()?.get().0.lock().take()
    }
}

impl PyUploadFile {
    /// Creates the public `UploadFile` object for this upload.
    pub fn into_python(self, py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
        let parsed = Bound::new(py, ParsedUpload(Mutex::new(Some(self))))?;
        upload_file_type(py)?.call1((parsed,))
    }

    /// The parsed content is already in memory, so it stays there; a `SpooledTemporaryFile`
    /// is only made when Python asks for `.file` or a write grows the content past the spool limit.
    pub const fn from_bytes(
        _py: Python<'_>,
        filename: Option<String>,
        content_type: Option<String>,
        raw_headers: Arc<[(String, String)]>,
        file_content: Bytes,
    ) -> Self {
        Self {
            filename,
            content_type,
            size: Some(file_content.len() as u64),
            file_content,
            cursor: 0,
            closed: false,
            file_obj: None,
            headers: None,
            raw_headers,
        }
    }

    /// Moves the in-memory content to a `SpooledTemporaryFile` with the same cursor.
    fn spool(&mut self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let file = spooled_file(py)?;
        if self.closed {
            file.call_method0(pyo3::intern!(py, "close"))?;
        } else {
            if !self.file_content.is_empty() {
                file.call_method1(
                    pyo3::intern!(py, "write"),
                    (PyBytes::new(py, &self.file_content),),
                )?;
            }
            file.call_method1(pyo3::intern!(py, "seek"), (self.cursor,))?;
        }
        self.file_content = Bytes::new();
        Ok(file.unbind())
    }

    /// The Starlette `Headers` of the part that the form parser read.
    fn parsed_headers(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let headers_class = STARLETTE_DATASTRUCTURES
            .get(py)?
            .getattr(pyo3::intern!(py, "Headers"))?;
        let headers = if self.raw_headers.is_empty() {
            let raw = PyDict::new(py);
            if let Some(content_type) = &self.content_type {
                raw.set_item("content-type", content_type)?;
            }
            headers_class.call1((raw,))?
        } else {
            let raw: Vec<(Bound<'_, PyBytes>, Bound<'_, PyBytes>)> = self
                .raw_headers
                .iter()
                .map(|(name, value)| {
                    (
                        PyBytes::new(py, name.as_bytes()),
                        PyBytes::new(py, value.as_bytes()),
                    )
                })
                .collect();
            let kwargs = PyDict::new(py);
            kwargs.set_item(pyo3::intern!(py, "raw"), raw)?;
            headers_class.call((), Some(&kwargs))?
        };
        Ok(headers.unbind())
    }

    /// Writes `data` at the cursor like `BytesIO.write`: it overwrites, then extends,
    /// and zero-fills a gap left by seeking past the end.
    fn write_in_memory(&mut self, data: &[u8]) {
        let mut buf = take(&mut self.file_content)
            .try_into_mut()
            .unwrap_or_else(|shared| BytesMut::from(shared.as_ref()));
        let start = self.cursor;
        if buf.len() < start {
            buf.resize(start, 0);
        }
        let overlap = min(buf.len() - start, data.len());
        buf[start..start + overlap].copy_from_slice(&data[..overlap]);
        buf.extend_from_slice(&data[overlap..]);
        self.cursor = start + data.len();
        self.file_content = buf.freeze();
    }
}

/// A `SpooledTemporaryFile` with the same memory limit Starlette uses for uploads.
fn spooled_file(py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
    let kwargs = PyDict::new(py);
    kwargs.set_item(pyo3::intern!(py, "max_size"), SPOOL_MAX_MEM)?;
    TEMPFILE_MODULE
        .get(py)?
        .getattr(pyo3::intern!(py, "SpooledTemporaryFile"))?
        .call((), Some(&kwargs))
}

/// The awaitable error of a read, write or seek on a closed in-memory file, as Python files raise it.
fn closed_file(py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
    py_bridge::future_into_py(py, async {
        Err::<(), _>(PyValueError::new_err("I/O operation on closed file."))
    })
}

/// Runs a call on a Python file object on the blocking pool, as Starlette's `run_in_threadpool` does.
fn file_call<'py, F>(py: Python<'py>, file: &Py<PyAny>, call: F) -> PyResult<Bound<'py, PyAny>>
where
    F: FnOnce(&Bound<'_, PyAny>) -> PyResult<Py<PyAny>> + Send + 'static,
{
    let file = file.clone_ref(py);
    py_bridge::future_into_py(py, async move {
        run_python(move |py| call(file.bind(py)))
            .await
            .map_err(|panicked| PyRuntimeError::new_err(panicked.to_string()))?
    })
}

#[pymethods]
impl PyUploadFile {
    #[classmethod]
    fn __get_pydantic_core_schema__<'py>(
        cls: &Bound<'py, PyType>,
        _source: &Bound<'py, PyAny>,
        _handler: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = cls.py();
        py.import(intern!(py, "pydantic_core.core_schema"))?
            .call_method1(
                intern!(py, "with_info_plain_validator_function"),
                (cls.getattr(intern!(py, "_validate"))?,),
            )
    }

    /// Like FastAPI's `UploadFile`, a binary string in JSON schemas.
    #[classmethod]
    fn __get_pydantic_json_schema__<'py>(
        cls: &Bound<'py, PyType>,
        _core_schema: &Bound<'py, PyAny>,
        _handler: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyDict>> {
        let py = cls.py();
        let schema = PyDict::new(py);
        schema.set_item(intern!(py, "type"), intern!(py, "string"))?;
        schema.set_item(
            intern!(py, "contentMediaType"),
            intern!(py, "application/octet-stream"),
        )?;
        Ok(schema)
    }

    #[classmethod]
    #[pyo3(name = "_validate")]
    fn validate<'py>(
        _cls: &Bound<'py, PyType>,
        value: Bound<'py, PyAny>,
        _info: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        if !STARLETTE_UPLOAD_FILE.is_instance(value.py(), &value) {
            return Err(PyValueError::new_err(format!(
                "Expected UploadFile, received: {}",
                value.get_type()
            )));
        }
        Ok(value)
    }

    #[new]
    #[pyo3(signature = (file, *, size=None, filename=None, headers=None))]
    fn py_new(
        py: Python<'_>,
        file: Py<PyAny>,
        size: Option<u64>,
        filename: Option<String>,
        headers: Option<Py<PyAny>>,
    ) -> PyResult<Self> {
        if let Some(upload) = ParsedUpload::take(file.bind(py)) {
            return Ok(upload);
        }
        let content_type = headers
            .as_ref()
            .map(|headers| {
                headers
                    .bind(py)
                    .call_method1(pyo3::intern!(py, "get"), ("content-type",))?
                    .extract()
            })
            .transpose()?
            .flatten();
        Ok(Self {
            filename,
            content_type,
            size,
            file_content: Bytes::new(),
            cursor: 0,
            closed: false,
            file_obj: (!file.is_none(py)).then_some(file),
            headers: headers.filter(|headers| !headers.is_none(py)),
            raw_headers: Arc::from([]),
        })
    }

    #[getter]
    fn file(&mut self, py: Python<'_>) -> PyResult<&Py<PyAny>> {
        let file = match self.file_obj.take() {
            Some(file) => file,
            None => self.spool(py)?,
        };
        Ok(self.file_obj.insert(file))
    }

    #[setter]
    fn set_file(&mut self, file: Py<PyAny>) {
        self.file_obj = Some(file);
    }

    #[setter]
    fn set_headers(&mut self, headers: Py<PyAny>) {
        self.headers = Some(headers);
    }

    #[getter]
    fn headers(&mut self, py: Python<'_>) -> PyResult<&Py<PyAny>> {
        let headers = match self.headers.take() {
            Some(headers) => headers,
            None => self.parsed_headers(py)?,
        };
        Ok(self.headers.insert(headers))
    }

    /// Read some bytes from the file.
    ///
    /// To be awaitable, compatible with async, this is run in threadpool.
    #[pyo3(signature = (size=-1))]
    fn read<'py>(&mut self, py: Python<'py>, size: Option<i64>) -> PyResult<Bound<'py, PyAny>> {
        let size = size.unwrap_or(-1);
        if let Some(file) = &self.file_obj {
            return file_call(py, file, move |file| {
                file.call_method1(pyo3::intern!(file.py(), "read"), (size,))
                    .map(Bound::unbind)
            });
        }

        if self.closed {
            return closed_file(py);
        }
        let len = self.file_content.len();
        let start = min(self.cursor, len);
        let end = usize::try_from(size).map_or(len, |size| min(start.saturating_add(size), len));
        let data = self.file_content.slice(start..end);
        self.cursor = self.cursor.max(end);

        py_bridge::future_into_py(py, async move {
            Python::attach(|py| Ok(PyBytes::new(py, &data).unbind()))
        })
    }

    /// Write some bytes to the file.
    ///
    /// You normally wouldn't use this from a file you read in a request.
    ///
    /// To be awaitable, compatible with async, this is run in threadpool.
    fn write<'py>(
        &mut self,
        py: Python<'py>,
        data: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let data: Vec<u8> = data.extract().map_err(|_| {
            PyTypeError::new_err(format!(
                "a bytes-like object is required, not '{}'",
                data.get_type()
                    .name()
                    .map_or_default(|name| name.to_string())
            ))
        })?;
        self.size = self.size.map(|size| size + data.len() as u64);
        if let Some(file) = &self.file_obj {
            return file_call(py, file, move |file| {
                let py = file.py();
                file.call_method1(pyo3::intern!(py, "write"), (PyBytes::new(py, &data),))
                    .map(|_| py.None())
            });
        }

        if self.closed {
            return closed_file(py);
        }
        if self.cursor.max(self.file_content.len()) + data.len() > SPOOL_MAX_MEM {
            let file = self.file_obj.insert(spooled_file(py)?.unbind());
            let content = take(&mut self.file_content);
            let cursor = self.cursor;
            return file_call(py, file, move |file| {
                let py = file.py();
                file.call_method1(pyo3::intern!(py, "write"), (PyBytes::new(py, &content),))?;
                file.call_method1(pyo3::intern!(py, "seek"), (cursor,))?;
                file.call_method1(pyo3::intern!(py, "write"), (PyBytes::new(py, &data),))?;
                Ok(py.None())
            });
        }

        self.write_in_memory(&data);
        py_bridge::future_into_py(py, async move { Ok(()) })
    }

    /// Move to a position in the file.
    ///
    /// Any next read or write will be done from that position.
    ///
    /// To be awaitable, compatible with async, this is run in threadpool.
    fn seek<'py>(&mut self, py: Python<'py>, offset: i64) -> PyResult<Bound<'py, PyAny>> {
        if let Some(file) = &self.file_obj {
            return file_call(py, file, move |file| {
                file.call_method1(pyo3::intern!(file.py(), "seek"), (offset,))
                    .map(|_| file.py().None())
            });
        }
        if self.closed {
            return closed_file(py);
        }
        let Ok(cursor) = usize::try_from(offset) else {
            return py_bridge::future_into_py(py, async move {
                Err::<(), _>(PyValueError::new_err(format!(
                    "negative seek value {offset}"
                )))
            });
        };
        self.cursor = cursor;
        py_bridge::future_into_py(py, async move { Ok(()) })
    }

    /// Close the file.
    ///
    /// To be awaitable, compatible with async, this is run in threadpool.
    fn close<'py>(&mut self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        if let Some(file) = &self.file_obj {
            return file_call(py, file, |file| {
                file.call_method0(pyo3::intern!(file.py(), "close"))
                    .map(|_| file.py().None())
            });
        }
        self.closed = true;
        self.file_content = Bytes::new();
        py_bridge::future_into_py(py, async move { Ok(()) })
    }
}
