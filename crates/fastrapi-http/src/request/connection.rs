//! This module contains the `HTTPConnection` Python class, which is compatible with starlette.
//! It gives Python access to the URL, headers, cookies, and parameters of a connection, and gives
//! `Request` the parts of the connection that it reads the body and the headers from.

use super::scope::complete_scope;
use super::url::PyURL;
use crate::form::parse::content_type_of;
use fastrapi_pyutil::cached_py_import;
use fastrapi_pyutil::imports::{SIMPLE_COOKIE, STARLETTE_HEADERS, STARLETTE_STATE, TYPES};
use pyo3::exceptions::{PyAssertionError, PyRuntimeError};
use pyo3::prelude::*;
use pyo3::types::{PyAny, PyBytes, PyDict, PyGenericAlias, PySequence, PyString, PyTuple, PyType};
use pyo3::{Py, intern};
use std::net::SocketAddr;
use std::str::from_utf8;
use std::sync::OnceLock;

cached_py_import!(
    STARLETTE_QUERY_PARAMS,
    "starlette.datastructures",
    "QueryParams"
);
cached_py_import!(ADDRESS, "starlette.datastructures", "Address");
cached_py_import!(STARLETTE_REQUEST, "starlette.requests", "Request");

#[pyclass(
    frozen,
    new = "from_fields",
    name = "ClientInfo",
    module = "fastrapi.request",
    get_all,
    from_py_object,
    eq
)]
#[derive(Clone, PartialEq, Eq)]
pub struct PyClientInfo {
    pub host: String,
    pub port: u16,
}

#[pyclass(name = "AppInfo", module = "fastrapi.request", skip_from_py_object)]
#[derive(Clone)]
pub struct PyAppInfo {
    pub scope: Py<PyAny>,
}

#[pymethods]
impl PyAppInfo {
    #[new]
    const fn new(scope: Py<PyAny>) -> Self {
        Self { scope }
    }

    #[getter]
    fn state(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let scope = self.scope.bind(py);
        if !scope.contains("state")? {
            let namespace = TYPES
                .get(py)?
                .call_method0(intern!(py, "SimpleNamespace"))?;
            scope.set_item(intern!(py, "state"), namespace)?;
        }
        Ok(scope.get_item(intern!(py, "state"))?.into())
    }
}

/// A base class for incoming HTTP connections, that is used to provide
/// any functionality that is common to both `Request` and `WebSocket`.
#[pyclass(
    subclass,
    name = "HTTPConnection",
    module = "fastrapi.request",
    skip_from_py_object
)]
#[derive(Clone)]
pub struct PyHTTPConnection {
    pub scope: Py<PyAny>,
    #[pyo3(get, set)]
    pub receive: Py<PyAny>,
    headers_cache: OnceLock<Py<PyAny>>,
    query_params_cache: OnceLock<Py<PyAny>>,
    cookies_cache: OnceLock<Py<PyAny>>,
    scope_complete: OnceLock<()>,
    server: Option<SocketAddr>,
}

impl PyHTTPConnection {
    #[must_use]
    pub const fn from_scope(scope: Py<PyAny>, receive: Py<PyAny>) -> Self {
        Self {
            scope,
            receive,
            headers_cache: OnceLock::new(),
            query_params_cache: OnceLock::new(),
            cookies_cache: OnceLock::new(),
            scope_complete: OnceLock::new(),
            server: None,
        }
    }

    #[must_use]
    pub const fn with_server(mut self, server: Option<SocketAddr>) -> Self {
        self.server = server;
        self
    }

    /// The `receive` callable of the connection, or `None` when it has none.
    pub(crate) fn asgi_receive(&self, py: Python<'_>) -> Option<Py<PyAny>> {
        let receive = self.receive.bind(py);
        (!receive.is_none()).then(|| receive.clone().unbind())
    }

    /// The `receive` callable that the request body comes from, with the declared content length.
    /// It is `None` when there is no body to read: the method does not send one, or there is no `receive`.
    pub(crate) fn body_source(&self, py: Python<'_>) -> Option<(Py<PyAny>, Option<usize>)> {
        let scope = self.scope.bind(py);
        let method_item = scope.get_item(intern!(py, "method")).ok();
        let method: &str = method_item
            .as_ref()
            .and_then(|m| m.extract::<&str>().ok())
            .unwrap_or("");
        let is_write_method = method.eq_ignore_ascii_case("POST")
            || method.eq_ignore_ascii_case("PUT")
            || method.eq_ignore_ascii_case("PATCH")
            || method.eq_ignore_ascii_case("DELETE");
        if !is_write_method {
            return None;
        }
        let receive = self.asgi_receive(py)?;
        Some((receive, extract_content_length(scope)))
    }

    /// The HTTP method of the request.
    pub(crate) fn method<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.scope.bind(py).get_item(intern!(py, "method"))
    }

    /// The `content-type` header of the request, which tells how its form is encoded.
    pub(crate) fn content_type(&self, py: Python<'_>) -> String {
        content_type_of(py, self.scope.bind(py))
    }

    /// The text of the scope key `key`, or an empty text when the scope has no such text.
    pub(crate) fn scope_text(&self, py: Python<'_>, key: &Bound<'_, PyString>) -> String {
        self.scope
            .bind(py)
            .get_item(key)
            .and_then(|value| value.extract())
            .unwrap_or_default()
    }

    /// A Starlette `Request` on the scope of this connection. It reads from `receive`, or from
    /// the `receive` of this connection when that is `None`.
    pub(crate) fn starlette_request<'py>(
        &self,
        py: Python<'py>,
        receive: Option<Bound<'py, PyAny>>,
        send: &Py<PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let kwargs = PyDict::new(py);
        let receive = receive.unwrap_or_else(|| self.receive.bind(py).clone());
        kwargs.set_item(intern!(py, "receive"), receive)?;
        kwargs.set_item(intern!(py, "send"), send.bind(py))?;
        STARLETTE_REQUEST
            .get(py)?
            .call((self.scope.clone_ref(py),), Some(&kwargs))
    }

    /// The `Headers` object of the connection, which `build` makes on first use.
    pub(crate) fn cached_headers<'py>(
        &self,
        py: Python<'py>,
        build: impl FnOnce() -> PyResult<Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        if let Some(headers) = self.headers_cache.get() {
            return Ok(headers.bind(py).clone());
        }
        let headers = build()?;
        Ok(self
            .headers_cache
            .get_or_init(|| headers.unbind())
            .bind(py)
            .clone())
    }

    /// The cookies of the connection, which `build` reads on first use.
    pub(crate) fn cached_cookies<'py>(
        &self,
        py: Python<'py>,
        build: impl FnOnce() -> PyResult<Bound<'py, PyDict>>,
    ) -> PyResult<Bound<'py, PyDict>> {
        if let Some(cookies) = self.cookies_cache.get() {
            return Ok(cookies.bind(py).clone().cast_into()?);
        }
        let cookies = build()?;
        _ = self.cookies_cache.set(cookies.clone().into_any().unbind());
        Ok(cookies)
    }
}

#[pymethods]
impl PyHTTPConnection {
    #[new]
    #[pyo3(signature = (scope, receive=None))]
    pub fn new(py: Python<'_>, scope: Py<PyAny>, receive: Option<Py<PyAny>>) -> PyResult<Self> {
        // like Starlette's `assert scope["type"] in ("http", "websocket")`.
        let scope_type = scope.bind(py).get_item(intern!(py, "type"))?;
        if !scope_type.eq(intern!(py, "http"))? && !scope_type.eq(intern!(py, "websocket"))? {
            return Err(PyAssertionError::new_err(()));
        }
        Ok(Self::from_scope(
            scope,
            receive.unwrap_or_else(|| py.None()),
        ))
    }

    /// Like Starlette's generic `HTTPConnection[StateT]`, so `Request[State]` is a type hint.
    #[classmethod]
    fn __class_getitem__<'py>(
        cls: &Bound<'py, PyType>,
        item: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyGenericAlias>> {
        PyGenericAlias::new(cls.py(), cls.as_any(), item)
    }

    #[getter(scope)]
    fn get_scope<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let scope = self.scope.bind(py);
        if self.scope_complete.get().is_none() {
            complete_scope(scope, self.server)?;
            _ = self.scope_complete.set(());
        }
        Ok(scope.clone())
    }

    #[setter(scope)]
    fn set_scope(&mut self, scope: Py<PyAny>) {
        self.scope = scope;
        self.scope_complete = OnceLock::new();
    }

    #[getter]
    pub fn app(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let scope = self.scope.bind(py);
        if let Ok(app) = scope.get_item(intern!(py, "app"))
            && !app.is_none()
        {
            return Ok(app.into());
        }
        Ok(PyAppInfo::new(self.scope.clone_ref(py))
            .into_pyobject(py)?
            .into_any()
            .unbind())
    }

    #[getter]
    pub fn url(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let url = PyURL::from_scope(self.scope.bind(py))?;
        Py::new(py, url).map(Py::into_any)
    }

    #[getter]
    pub fn base_url(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let scope = self.scope.bind(py);

        if let Ok(base_scope) = scope.call_method0(intern!(py, "copy")) {
            _ = base_scope.set_item(intern!(py, "path"), "/");
            _ = base_scope.set_item(intern!(py, "query_string"), PyBytes::new(py, b""));
            let root_path = scope
                .get_item(intern!(py, "app_root_path"))
                .or_else(|_| scope.get_item(intern!(py, "root_path")))
                .unwrap_or_else(|_| intern!(py, "").clone().into_any());
            _ = base_scope.set_item(intern!(py, "root_path"), root_path);
            let url = PyURL::from_scope(&base_scope)?;
            Py::new(py, url).map(Py::into_any)
        } else {
            let url = PyURL::from_scope(scope)?;
            Py::new(py, url).map(Py::into_any)
        }
    }

    #[getter]
    pub fn headers(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let scope = self.scope.bind(py);
        if let Some(headers) = self.headers_cache.get() {
            return Ok(headers.clone_ref(py));
        }
        if let Ok(headers_cls) = STARLETTE_HEADERS.get(py) {
            let kwargs = PyDict::new(py);
            kwargs.set_item(intern!(py, "scope"), &self.scope)?;
            if let Ok(h) = headers_cls.call((), Some(&kwargs)) {
                return Ok(self.headers_cache.get_or_init(|| h.unbind()).clone_ref(py));
            }
        }
        match scope.get_item(intern!(py, "headers")) {
            Ok(h) => Ok(h.into()),
            Err(_) => Ok(PyDict::new(py).into()),
        }
    }

    #[getter]
    pub fn query_params(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let scope = self.scope.bind(py);
        if let Some(params) = self.query_params_cache.get() {
            return Ok(params.clone_ref(py));
        }
        if let Ok(qp_cls) = STARLETTE_QUERY_PARAMS.get(py) {
            let query_string = scope
                .get_item(intern!(py, "query_string"))
                .unwrap_or_else(|_| PyBytes::new(py, b"").into_any());
            if let Ok(qp) = qp_cls.call1((query_string,)) {
                return Ok(self
                    .query_params_cache
                    .get_or_init(|| qp.unbind())
                    .clone_ref(py));
            }
        }
        match scope.get_item(intern!(py, "query_params")) {
            Ok(params) => Ok(params.into()),
            Err(_) => Ok(PyDict::new(py).into()),
        }
    }

    #[getter]
    pub fn path_params(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let scope = self.scope.bind(py);
        Ok(scope
            .get_item(intern!(py, "path_params"))
            .map_or_else(|_| PyDict::new(py).into(), Into::into))
    }

    #[getter]
    pub fn cookies<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let scope = self.scope.bind(py);

        if let Some(cookies) = self.cookies_cache.get() {
            return Ok(cookies.bind(py).clone().cast_into()?);
        }

        if let Ok(cookies) = scope.get_item(intern!(py, "cookies")) {
            return Ok(cookies.cast_into()?);
        }

        if let Ok(headers) = self.headers(py)
            && let Ok(cookie_val) = headers
                .bind(py)
                .call_method1(intern!(py, "get"), ("cookie",))
            && let Ok(cookie_str) = cookie_val.extract::<&str>()
        {
            let simple_cookie = SIMPLE_COOKIE.get(py)?;
            let cookie_obj = simple_cookie.call1((cookie_str,))?;

            let dict = PyDict::new(py);

            let items = cookie_obj.call_method0(intern!(py, "items"))?;
            for item in items.try_iter()? {
                let item = item?;
                let (k, v) = item.extract::<(&str, Bound<'_, PyAny>)>()?;
                let val = v.getattr(intern!(py, "value"))?;
                dict.set_item(k, val)?;
            }

            _ = self.cookies_cache.set(dict.clone().into_any().unbind());
            return Ok(dict);
        }

        Ok(PyDict::new(py))
    }

    #[getter]
    pub fn client(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let scope = self.scope.bind(py);
        scope.get_item(intern!(py, "client")).map_or_else(
            |_| Ok(py.None()),
            |client| {
                if client.is_none() {
                    return Ok(client.unbind());
                }
                Ok(ADDRESS
                    .get(py)?
                    .call1(client.cast::<PySequence>()?.to_tuple()?)?
                    .unbind())
            },
        )
    }

    #[getter]
    pub fn session(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let session = self
            .scope
            .bind(py)
            .get_item(intern!(py, "session"))
            .map_err(|_| {
                PyAssertionError::new_err(
                    "SessionMiddleware must be installed to access request.session",
                )
            })?;
        if session.hasattr(intern!(py, "mark_accessed"))? {
            session.call_method0(intern!(py, "mark_accessed"))?;
        }
        Ok(session.unbind())
    }

    #[getter]
    pub fn auth(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        self.scope
            .bind(py)
            .get_item(intern!(py, "auth"))
            .map(Into::into)
            .map_err(|_| {
                PyAssertionError::new_err(
                    "AuthenticationMiddleware must be installed to access request.auth",
                )
            })
    }

    #[getter]
    pub fn user(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        self.scope
            .bind(py)
            .get_item(intern!(py, "user"))
            .map(Into::into)
            .map_err(|_| {
                PyAssertionError::new_err(
                    "AuthenticationMiddleware must be installed to access request.user",
                )
            })
    }

    #[getter]
    pub fn state(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let scope = self.scope.bind(py);
        if let Ok(state) = scope.get_item(intern!(py, "_state")) {
            return Ok(state.into());
        }

        if let Ok(state_cls) = STARLETTE_STATE.get(py) {
            if !scope.contains("state")? {
                scope.set_item(intern!(py, "state"), PyDict::new(py))?;
            }
            let state_dict = scope.get_item(intern!(py, "state"))?;
            if let Ok(st) = state_cls.call1((state_dict,)) {
                _ = scope.set_item(intern!(py, "_state"), &st);
                return Ok(st.into());
            }
        }

        if !scope.contains("state")? {
            let namespace = TYPES
                .get(py)?
                .call_method0(intern!(py, "SimpleNamespace"))?;
            scope.set_item(intern!(py, "state"), namespace)?;
        }
        Ok(scope.get_item(intern!(py, "state"))?.into())
    }

    #[pyo3(signature = (name, **path_params))]
    pub fn url_for(
        &self,
        py: Python<'_>,
        name: &str,
        path_params: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let scope = self.scope.bind(py);
        let provider = scope
            .get_item(intern!(py, "router"))
            .or_else(|_| scope.get_item(intern!(py, "app")))
            .map_err(|_| {
                PyRuntimeError::new_err(
                    "The `url_for` method can only be used inside a Starlette application or with a router.",
                )
            })?;

        let url_path = if let Some(params) = path_params {
            provider.call_method(intern!(py, "url_path_for"), (name,), Some(params))?
        } else {
            provider.call_method1(intern!(py, "url_path_for"), (name,))?
        };

        let base_url = self.base_url(py)?;
        let kwargs = PyDict::new(py);
        kwargs.set_item(intern!(py, "base_url"), base_url)?;
        let abs_url = url_path.call_method(intern!(py, "make_absolute_url"), (), Some(&kwargs))?;
        Ok(abs_url.into())
    }

    fn __getitem__(&self, py: Python<'_>, key: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let scope = self.scope.bind(py);
        Ok(scope.get_item(key)?.into())
    }

    fn __setitem__(
        &self,
        py: Python<'_>,
        key: &Bound<'_, PyAny>,
        value: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let scope = self.scope.bind(py);
        scope.set_item(key, value)
    }

    fn __delitem__(&self, py: Python<'_>, key: &Bound<'_, PyAny>) -> PyResult<()> {
        let scope = self.scope.bind(py);
        scope.del_item(key)
    }

    fn __iter__(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let scope = self.scope.bind(py);
        Ok(scope.call_method0(intern!(py, "__iter__"))?.into())
    }

    fn __len__(&self, py: Python<'_>) -> PyResult<usize> {
        let scope = self.scope.bind(py);
        scope.len()
    }

    fn __contains__(&self, py: Python<'_>, key: &Bound<'_, PyAny>) -> PyResult<bool> {
        let scope = self.scope.bind(py);
        scope.contains(key)
    }

    #[pyo3(signature = (key, default=None))]
    fn get(
        &self,
        py: Python<'_>,
        key: &Bound<'_, PyAny>,
        default: Option<Py<PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        let scope = self.scope.bind(py);
        if scope.contains(key)? {
            Ok(scope.get_item(key)?.into())
        } else {
            Ok(default.unwrap_or_else(|| py.None()))
        }
    }

    fn keys(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let scope = self.scope.bind(py);
        Ok(scope.call_method0(intern!(py, "keys"))?.into())
    }

    fn values(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let scope = self.scope.bind(py);
        Ok(scope.call_method0(intern!(py, "values"))?.into())
    }

    fn items(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let scope = self.scope.bind(py);
        Ok(scope.call_method0(intern!(py, "items"))?.into())
    }

    fn __repr__(&self, py: Python<'_>) -> String {
        let type_str = self.scope_text(py, intern!(py, "type"));
        let path_str = self.scope_text(py, intern!(py, "path"));
        let method_str = self.scope_text(py, intern!(py, "method"));

        if method_str.is_empty() {
            format!("HTTPConnection(type={type_str:?}, path={path_str:?})")
        } else {
            format!("HTTPConnection(type={type_str:?}, method={method_str:?}, path={path_str:?})")
        }
    }

    const fn __bool__(&self) -> bool {
        true
    }
}

fn extract_content_length(scope: &Bound<'_, PyAny>) -> Option<usize> {
    scope
        .get_item(intern!(scope.py(), "headers"))
        .ok()?
        .try_iter()
        .ok()?
        .find_map(|header| {
            let h = header.ok()?;
            let tuple = h.cast::<PyTuple>().ok()?;

            let key_item = tuple.get_item(0).ok()?;
            let key: &[u8] = key_item.extract().ok()?;

            if key.eq_ignore_ascii_case(b"content-length") {
                let val_item = tuple.get_item(1).ok()?;
                let val: &[u8] = val_item.extract().ok()?;
                from_utf8(val).ok()?.parse::<usize>().ok()
            } else {
                None
            }
        })
}
