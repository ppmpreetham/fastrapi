//! This module builds the ASGI scope that Python sees for a request.
//! The scope of a route, of a `call_next` middleware and of an ASGI middleware all start here.

use super::input::{AppRootPath, AsgiCaller, AsgiMount, RequestInput};
use axum::http::{HeaderMap, HeaderName, HeaderValue};
use percent_encoding::percent_decode_str;
use pyo3::exceptions::PyIndexError;
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::types::{PyAny, PyBytes, PyDict, PyIterator, PyList, PyString, PyTuple};
use std::borrow::Cow;
use std::net::SocketAddr;
use std::sync::Arc;

#[must_use]
pub(crate) fn decode_path(path: &str) -> Cow<'_, str> {
    percent_decode_str(path).decode_utf8_lossy()
}

fn host_server(scope: &Bound<'_, PyDict>) -> PyResult<Option<(String, u16)>> {
    let py = scope.py();
    let Some(headers) = scope.get_item(intern!(py, "headers"))? else {
        return Ok(None);
    };
    for pair in headers.try_iter()? {
        let (name, value): (Vec<u8>, Vec<u8>) = pair?.extract()?;
        if name.eq_ignore_ascii_case(b"host") {
            let host = String::from_utf8_lossy(&value);
            return Ok(Some(match host.rsplit_once(':') {
                Some((name, port)) if !name.ends_with(']') || host.starts_with('[') => {
                    match port.parse() {
                        Ok(port) => (name.to_owned(), port),
                        Err(_) => (host.into_owned(), 80),
                    }
                }
                _ => (host.into_owned(), 80),
            }));
        }
    }
    Ok(None)
}

/// Adds the scope keys that are not set up front, as most requests never read them.
pub(crate) fn complete_scope(scope: &Bound<'_, PyAny>, server: Option<SocketAddr>) -> PyResult<()> {
    let Ok(scope) = scope.cast::<PyDict>() else {
        return Ok(());
    };
    let py = scope.py();
    if let Some(headers) = scope.get_item(intern!(py, "headers"))?
        && let Ok(headers) = headers.cast::<PyScopeHeaders>()
    {
        scope.set_item(intern!(py, "headers"), headers.get().to_list(py)?)?;
    }
    if let Some(query) = scope.get_item(intern!(py, "query_string"))?
        && let Ok(text) = query.cast::<PyString>()
    {
        scope.set_item(
            intern!(py, "query_string"),
            PyBytes::new(py, text.to_str()?.as_bytes()),
        )?;
    }
    if !scope.contains(intern!(py, "raw_path"))?
        && let Some(path) = scope.get_item(intern!(py, "path"))?
    {
        let path = path.cast_into::<PyString>()?;
        scope.set_item(
            intern!(py, "raw_path"),
            PyBytes::new(py, path.to_str()?.as_bytes()),
        )?;
    }
    if !scope.contains(intern!(py, "root_path"))? {
        let root_path = scope
            .get_item(intern!(py, "app"))?
            .and_then(|app| app.getattr(intern!(py, "root_path")).ok());
        match root_path {
            Some(root_path) => scope.set_item(intern!(py, "root_path"), root_path)?,
            None => scope.set_item(intern!(py, "root_path"), intern!(py, ""))?,
        }
    }
    if !scope.contains(intern!(py, "scheme"))? {
        scope.set_item(intern!(py, "scheme"), intern!(py, "http"))?;
    }
    if !scope.contains(intern!(py, "http_version"))? {
        scope.set_item(intern!(py, "http_version"), intern!(py, "1.1"))?;
    }
    if !scope.contains(intern!(py, "server"))? {
        match server {
            Some(server) => scope.set_item(
                intern!(py, "server"),
                (server.ip().to_string(), server.port()),
            )?,
            None => scope.set_item(intern!(py, "server"), host_server(scope)?)?,
        }
    }
    Ok(())
}

/// Gives each request a shallow copy of the lifespan state, like uvicorn.
pub fn request_state<'py>(state: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    match state.cast::<PyDict>() {
        Ok(state) => state.copy().map(Bound::into_any),
        Err(_) => state.call_method0(intern!(state.py(), "copy")),
    }
}

/// Builds the HTTP scope of a request. Every scope that Python sees starts here, so that the
/// request of a route, of a `call_next` middleware and of an ASGI middleware agree.
/// `raw_path`, `root_path`, `scheme`, `http_version` and `server` are added by `complete_scope`.
#[inline]
pub fn http_scope<'py>(
    py: Python<'py>,
    input: &RequestInput<'_>,
    headers: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyDict>> {
    let scope = PyDict::new(py);
    scope.set_item(intern!(py, "type"), intern!(py, "http"))?;
    scope.set_item(intern!(py, "method"), input.method)?;
    let mount = input.mount();
    let raw_path = mount.map_or(input.path, |mount| &mount.path);
    let path = decode_path(raw_path);
    if let Cow::Owned(_) = path {
        scope.set_item(
            intern!(py, "raw_path"),
            PyBytes::new(py, raw_path.as_bytes()),
        )?;
    }
    scope.set_item(intern!(py, "path"), path)?;
    if let Some(mount) = mount {
        set_mount_items(&scope, mount)?;
    }
    scope.set_item(intern!(py, "query_string"), input.query_string)?;
    scope.set_item(intern!(py, "headers"), headers)?;
    if let Some(server) = input.server() {
        server.set_scope_app(&scope)?;
        if let Some(state) = server.lifespan_state(py) {
            scope.set_item(intern!(py, "state"), request_state(state.bind(py))?)?;
        }
    }
    match input.asgi_caller() {
        Some(caller) => set_caller_items(&scope, caller)?,
        None => {
            if let Some(client) = input.peer_client() {
                scope.set_item(intern!(py, "client"), client)?;
            }
        }
    }
    if let Some(session) = input.session(py)? {
        scope.set_item(intern!(py, "session"), session)?;
    }
    Ok(scope)
}

/// The `root_path`, `app_root_path` and `router` of an app mounted in another ASGI app.
#[inline]
pub(super) fn set_mount_items(scope: &Bound<'_, PyDict>, mount: &AsgiMount) -> PyResult<()> {
    let py = scope.py();
    scope.set_item(intern!(py, "root_path"), &*mount.root_path)?;
    match &mount.app_root_path {
        AppRootPath::Absent => {}
        AppRootPath::RootPrefix(len) => scope.set_item(
            intern!(py, "app_root_path"),
            mount.root_path.get(..*len).unwrap_or_default(),
        )?,
        AppRootPath::Caller(path) => scope.set_item(intern!(py, "app_root_path"), path)?,
    }
    if let Some(router) = &mount.router {
        scope.set_item(intern!(py, "router"), router)?;
    }
    Ok(())
}

/// The `client` of an ASGI caller's scope, and the `scheme` and `server` that differ from the
/// ones `complete_scope` adds.
pub(super) fn set_caller_items(scope: &Bound<'_, PyDict>, caller: &AsgiCaller) -> PyResult<()> {
    let py = scope.py();
    if let Some((host, port)) = &caller.client {
        scope.set_item(intern!(py, "client"), (&**host, port))?;
    }
    if let Some(scheme) = &caller.scheme {
        scope.set_item(intern!(py, "scheme"), scheme.text(py))?;
    }
    if let Some((host, port)) = &caller.server {
        scope.set_item(intern!(py, "server"), (&**host, port))?;
    }
    Ok(())
}

/// The path parameters of a request: the ones its `app.host()` pattern captured, then the
/// ones of its route, decoded.
pub(crate) fn path_params<'py>(
    py: Python<'py>,
    input: &RequestInput<'_>,
) -> PyResult<Bound<'py, PyDict>> {
    let params = match input.host_path_params() {
        Some(host) => host.bind(py).copy()?,
        None => PyDict::new(py),
    };
    input
        .path_params()
        .try_for_each(|(name, value)| params.set_item(name, decode_path(value)))?;
    Ok(params)
}

/// The headers of a request as the list of `(name, value)` byte pairs of an ASGI scope.
pub(super) fn header_list<'py>(
    py: Python<'py>,
    input: &RequestInput<'_>,
) -> PyResult<Bound<'py, PyList>> {
    let headers = PyList::empty(py);
    for (name, value) in input.headers {
        headers.append(PyScopeHeaders::pair(py, name, value)?)?;
    }
    Ok(headers)
}

/// Builds the scope that a raw ASGI app receives. Such an app reads the dict itself, so the
/// scope is completed at once and the headers are a list.
pub fn asgi_scope<'py>(py: Python<'py>, input: &RequestInput<'_>) -> PyResult<Bound<'py, PyDict>> {
    let scope = http_scope(py, input, header_list(py, input)?.as_any())?;
    complete_scope(scope.as_any(), input.server_addr())?;
    let asgi = PyDict::new(py);
    asgi.set_item(intern!(py, "version"), intern!(py, "3.0"))?;
    asgi.set_item(intern!(py, "spec_version"), intern!(py, "2.3"))?;
    scope.set_item(intern!(py, "asgi"), asgi)?;
    // like Starlette's `Host`, an app behind a host pattern gets the parameters it captured.
    if let Some(host) = input.host_path_params() {
        scope.set_item(intern!(py, "path_params"), host.bind(py).copy()?)?;
    }
    if !scope.contains(intern!(py, "client"))? {
        scope.set_item(intern!(py, "client"), py.None())?;
    }
    if !scope.contains(intern!(py, "state"))? {
        scope.set_item(intern!(py, "state"), PyDict::new(py))?;
    }
    Ok(scope)
}

#[pyclass(
    frozen,
    name = "ScopeHeaders",
    module = "fastrapi.request",
    skip_from_py_object
)]
pub struct PyScopeHeaders {
    headers: Arc<HeaderMap>,
}

impl PyScopeHeaders {
    #[must_use]
    pub const fn new(headers: Arc<HeaderMap>) -> Self {
        Self { headers }
    }

    /// The headers as the server got them.
    pub(super) fn map(&self) -> &HeaderMap {
        &self.headers
    }

    fn pair<'py>(
        py: Python<'py>,
        name: &HeaderName,
        value: &HeaderValue,
    ) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(
            py,
            [
                PyBytes::new(py, name.as_str().as_bytes()),
                PyBytes::new(py, value.as_bytes()),
            ],
        )
    }

    fn to_list<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let list = PyList::empty(py);
        for (name, value) in self.headers.iter() {
            list.append(Self::pair(py, name, value)?)?;
        }
        Ok(list)
    }
}

#[pymethods]
impl PyScopeHeaders {
    fn __len__(&self) -> usize {
        self.headers.len()
    }

    fn __getitem__<'py>(&self, py: Python<'py>, index: isize) -> PyResult<Bound<'py, PyTuple>> {
        let len = self.headers.len().cast_signed();
        let position = if index < 0 { index + len } else { index };
        usize::try_from(position)
            .ok()
            .and_then(|position| self.headers.iter().nth(position))
            .ok_or_else(|| PyIndexError::new_err("header index out of range"))
            .and_then(|(name, value)| Self::pair(py, name, value))
    }

    fn __iter__<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyIterator>> {
        self.to_list(py)?.into_any().try_iter()
    }

    fn __eq__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<bool> {
        self.to_list(py)?.eq(other)
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        Ok(self.to_list(py)?.repr()?.to_string())
    }
}
