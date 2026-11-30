//! This module contains the session of a request: the `Session` dict that `request.session`
//! gives, and the slot that loads it from the session cookie on first use.

use fastrapi_pyutil::json::json_value_to_py;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyTuple};
use std::iter::once;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

#[pyclass(
    frozen,
    extends = PyDict,
    subclass,
    name = "Session",
    module = "fastrapi.middleware.sessions"
)]
#[derive(Default)]
pub struct PySession {
    accessed: AtomicBool,
    modified: AtomicBool,
}

fn dict_method<'py>(
    slf: &Bound<'py, PySession>,
    name: &str,
    args: &Bound<'py, PyTuple>,
    kwargs: Option<&Bound<'py, PyDict>>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = slf.py();
    let call_args = PyTuple::new(
        py,
        std::iter::once(slf.as_any().clone())
            .chain(args)
            .collect::<Vec<_>>(),
    )?;
    py.get_type::<PyDict>()
        .getattr(name)?
        .call(call_args, kwargs)
}

#[pymethods]
impl PySession {
    #[new]
    #[pyo3(signature = (*_args, **_kwargs))]
    fn py_new(_args: &Bound<'_, PyTuple>, _kwargs: Option<&Bound<'_, PyDict>>) -> Self {
        Self::default()
    }

    #[pyo3(signature = (*args, **kwargs))]
    fn __init__(
        slf: &Bound<'_, Self>,
        args: &Bound<'_, PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<()> {
        dict_method(slf, "__init__", args, kwargs).map(drop)
    }

    #[getter]
    pub(crate) fn accessed(&self) -> bool {
        self.accessed.load(Ordering::Relaxed)
    }

    #[setter]
    fn set_accessed(&self, value: bool) {
        self.accessed.store(value, Ordering::Relaxed);
    }

    #[getter]
    pub(crate) fn modified(&self) -> bool {
        self.modified.load(Ordering::Relaxed)
    }

    #[setter]
    fn set_modified(&self, value: bool) {
        self.modified.store(value, Ordering::Relaxed);
    }

    fn mark_accessed(&self) {
        self.set_accessed(true);
    }

    fn mark_modified(&self) {
        self.set_accessed(true);
        self.set_modified(true);
    }

    fn __setitem__(
        slf: &Bound<'_, Self>,
        key: &Bound<'_, PyAny>,
        value: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        slf.get().mark_modified();
        slf.as_super().set_item(key, value)
    }

    fn __delitem__(slf: &Bound<'_, Self>, key: &Bound<'_, PyAny>) -> PyResult<()> {
        slf.get().mark_modified();
        slf.as_super().del_item(key)
    }

    fn clear(slf: &Bound<'_, Self>) {
        slf.get().mark_modified();
        slf.as_super().clear();
    }

    #[pyo3(signature = (key, *default))]
    fn pop<'py>(
        slf: &Bound<'py, Self>,
        key: &Bound<'py, PyAny>,
        default: &Bound<'py, PyTuple>,
    ) -> PyResult<Bound<'py, PyAny>> {
        if slf.as_super().contains(key)? {
            slf.get().mark_modified();
        }
        let args = PyTuple::new(
            slf.py(),
            once(key.clone()).chain(default).collect::<Vec<_>>(),
        )?;
        dict_method(slf, "pop", &args, None)
    }

    fn popitem<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        let item = dict_method(slf, "popitem", &PyTuple::empty(slf.py()), None)?;
        slf.get().mark_modified();
        Ok(item)
    }

    #[pyo3(signature = (key, default=None))]
    fn setdefault<'py>(
        slf: &Bound<'py, Self>,
        key: &Bound<'py, PyAny>,
        default: Option<&Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        if !slf.as_super().contains(key)? {
            slf.get().mark_modified();
        }
        let args = PyTuple::new(
            slf.py(),
            [
                key.clone(),
                default.map_or_else(|| slf.py().None().into_bound(slf.py()), Clone::clone),
            ],
        )?;
        dict_method(slf, "setdefault", &args, None)
    }

    #[pyo3(signature = (*args, **kwargs))]
    fn update(
        slf: &Bound<'_, Self>,
        args: &Bound<'_, PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<()> {
        slf.get().mark_modified();
        dict_method(slf, "update", args, kwargs).map(drop)
    }

    fn __ior__(slf: &Bound<'_, Self>, other: &Bound<'_, PyAny>) -> PyResult<()> {
        slf.get().mark_modified();
        dict_method(slf, "__ior__", &PyTuple::new(slf.py(), [other])?, None).map(drop)
    }
}

pub struct SessionSlot {
    initial: Option<Vec<u8>>,
    session: OnceLock<Py<PySession>>,
}

impl SessionSlot {
    /// The slot of a request that came with the session payload `initial`, or with no session cookie.
    #[must_use]
    pub(crate) const fn new(initial: Option<Vec<u8>>) -> Self {
        Self {
            initial,
            session: OnceLock::new(),
        }
    }

    /// Whether the request came with a valid session cookie.
    pub(crate) const fn had_cookie(&self) -> bool {
        self.initial.is_some()
    }

    /// Whether the request loaded its session, so that the session may have changed.
    pub(crate) fn is_loaded(&self) -> bool {
        self.session.get().is_some()
    }

    /// The session of the request, which is loaded from the cookie payload on first use.
    pub fn session<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PySession>> {
        if let Some(session) = self.session.get() {
            return Ok(session.bind(py).clone());
        }
        let session = Bound::new(py, PySession::default())?;
        if let Some(mut json) = self.initial.clone()
            && let Ok(value) = simd_json::to_owned_value(&mut json)
            && let Ok(decoded) = json_value_to_py(py, &value)?.cast_into::<PyDict>()
        {
            session.as_super().update(decoded.as_mapping())?;
        }
        Ok(self
            .session
            .get_or_init(|| session.unbind())
            .bind(py)
            .clone())
    }
}
