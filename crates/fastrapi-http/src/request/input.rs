//! This module contains `RequestInput`, a view on the data of one request.
//! It gives the path parameters, query parameters, cookies, and headers.
//! It parses the query parameters and cookies only when the code reads them.

use super::session::{PySession, SessionSlot};
use crate::background::{PyBackgroundTasks, background_tasks_type};
use axum::extract::ConnectInfo;
use axum::http::header::COOKIE;
use axum::http::{Extensions, HeaderMap, HeaderName, HeaderValue, Method, Uri};
use cookie::Cookie;
use fastrapi_core::body::BodyView;
use fastrapi_core::connection::PeerAddrs;
use fastrapi_runtime::py_bridge::current_server;
use fastrapi_runtime::server_state::EventLoop;
use parking_lot::Mutex;
use pyo3::prelude::*;
use pyo3::types::PyDict;
use smallvec::SmallVec;
use std::borrow::Cow;
use std::net::SocketAddr;
use std::sync::{Arc, OnceLock};

#[derive(Clone, Debug)]
pub struct NamedClient(pub Box<str>, pub u16);

#[derive(Clone)]
pub struct AsgiMount {
    pub root_path: Box<str>,
    pub path: Box<str>,
    pub app_root_path: Option<Py<PyAny>>,
    pub router: Option<Py<PyAny>>,
}

/// The path parameters of a route, as (name, raw value) pairs.
pub type PathParams<'a> = SmallVec<[(&'a str, &'a str); 8]>;
pub type QueryParams<'a> = OnceLock<SmallVec<[(Cow<'a, str>, Cow<'a, str>); 8]>>;

/// The path parameters an `app.host()` pattern captured, converted like Starlette's.
#[derive(Clone)]
pub struct HostPathParams(pub Py<PyDict>);

/// Holds the error of a request made by a custom route class's original handler,
/// so that the handler raises it in Python instead of answering with an error response.
#[derive(Clone, Default)]
pub struct RaisedError(Arc<Mutex<Option<PyErr>>>);

impl RaisedError {
    pub fn capture(&self, py: Python<'_>, err: &PyErr) {
        *self.0.lock() = Some(err.clone_ref(py));
    }

    #[must_use]
    pub fn take(&self) -> Option<PyErr> {
        self.0.lock().take()
    }
}

pub struct RequestInput<'a> {
    pub method: &'a str,
    pub path: &'a str,
    pub query_string: &'a str,

    path_params: PathParams<'a>,
    pub query_params: QueryParams<'a>,
    pub headers: &'a HeaderMap,
    extensions: &'a Extensions,
    pub cookies: OnceLock<SmallVec<[(&'a str, &'a str); 8]>>,
    server: Option<EventLoop>,
    pub background: OnceLock<Py<PyBackgroundTasks>>,
    /// the request body, which only the routes that run dependencies set.
    body: BodyView<'a>,
}

impl<'a> RequestInput<'a> {
    #[must_use]
    pub fn new(
        method: &'a Method,
        uri: &'a Uri,
        headers: &'a HeaderMap,
        extensions: &'a Extensions,
        server: Option<EventLoop>,
    ) -> Self {
        Self {
            method: method.as_str(),
            path: uri.path(),
            query_string: uri.query().unwrap_or(""),
            headers,
            extensions,
            path_params: PathParams::new(),
            query_params: OnceLock::new(),
            cookies: OnceLock::new(),
            server,
            background: OnceLock::new(),
            body: BodyView::default(),
        }
    }

    /// The request with the path parameters that its route captured.
    #[inline]
    #[must_use]
    pub fn with_path_params(mut self, path_params: PathParams<'a>) -> Self {
        self.path_params = path_params;
        self
    }

    /// The request with its body, which the dependencies of its route read their body fields from.
    #[inline]
    #[must_use]
    pub const fn with_body(mut self, body: BodyView<'a>) -> Self {
        self.body = body;
        self
    }

    /// The body of a route that runs dependencies, or an empty view for any other request.
    #[inline]
    #[must_use]
    pub const fn body(&self) -> BodyView<'a> {
        self.body
    }

    /// The path parameters that the route captured, as (name, raw value) pairs.
    pub fn path_params(&self) -> impl Iterator<Item = (&'a str, &'a str)> + '_ {
        self.path_params.iter().copied()
    }

    /// The parameters that an `app.host()` pattern captured from the host.
    #[must_use]
    pub fn host_path_params(&self) -> Option<&'a Py<PyDict>> {
        self.extensions
            .get::<HostPathParams>()
            .map(|HostPathParams(params)| params)
    }

    /// The mount of an ASGI app that the request goes to.
    #[must_use]
    pub fn mount(&self) -> Option<&'a AsgiMount> {
        self.extensions.get::<AsgiMount>()
    }

    /// The session of the request, when a `SessionMiddleware` runs.
    pub fn session<'py>(&self, py: Python<'py>) -> PyResult<Option<Bound<'py, PySession>>> {
        self.extensions
            .get::<Arc<SessionSlot>>()
            .map(|slot| slot.session(py))
            .transpose()
    }

    /// The server that handles the request: the one it came in on, or else the current one.
    #[inline]
    #[must_use]
    pub fn server(&self) -> Option<EventLoop> {
        self.server.or_else(current_server)
    }

    #[must_use]
    pub fn client(&self) -> Option<(Cow<'a, str>, u16)> {
        if let Some(NamedClient(host, port)) = self.extensions.get::<NamedClient>() {
            return Some((Cow::Borrowed(host), *port));
        }
        self.extensions
            .get::<ConnectInfo<PeerAddrs>>()
            .map(|ConnectInfo(peer)| (Cow::Owned(peer.remote.ip().to_string()), peer.remote.port()))
    }

    #[must_use]
    pub fn raised_error(&self) -> Option<&RaisedError> {
        self.extensions.get::<RaisedError>()
    }

    #[must_use]
    pub fn server_addr(&self) -> Option<SocketAddr> {
        self.extensions
            .get::<ConnectInfo<PeerAddrs>>()
            .and_then(|ConnectInfo(peer)| peer.local)
    }

    pub fn background_tasks(&self, py: Python<'_>) -> PyResult<Py<PyBackgroundTasks>> {
        if let Some(tasks) = self.background.get() {
            return Ok(tasks.clone_ref(py));
        }
        let created = background_tasks_type(py)?
            .call0()?
            .cast_into::<PyBackgroundTasks>()?
            .unbind();
        Ok(self.background.get_or_init(|| created).clone_ref(py))
    }

    pub fn get_path_param(&self, key: &str) -> Option<&'a str> {
        self.path_params
            .iter()
            .find(|(k, _)| **k == *key)
            .map(|(_, v)| *v)
    }

    pub fn get_all_query_params(&self) -> &SmallVec<[(Cow<'a, str>, Cow<'a, str>); 8]> {
        self.query_params
            .get_or_init(|| form_urlencoded::parse(self.query_string.as_bytes()).collect())
    }

    pub fn get_query_param(&self, key: &str) -> Option<&str> {
        self.get_all_query_params()
            .iter()
            .rfind(|(k, _)| k == key)
            .map(|(_, v)| &**v)
    }

    pub fn get_all_cookies(&self) -> &SmallVec<[(&'a str, &'a str); 8]> {
        self.cookies.get_or_init(|| {
            self.headers
                .get_all(COOKIE)
                .iter()
                .filter_map(|header_value| header_value.to_str().ok())
                .flat_map(Cookie::split_parse)
                .filter_map(Result::ok)
                .filter_map(|cookie| Some((cookie.name_raw()?, cookie.value_raw()?)))
                .collect()
        })
    }

    pub fn get_cookie(&self, key: &str) -> Option<&'a str> {
        self.get_all_cookies()
            .iter()
            .rfind(|(k, _)| *k == key)
            .map(|(_, v)| *v)
    }

    pub fn get_header(&self, key: &str) -> Option<Cow<'a, str>> {
        self.headers.get(key).map(header_text)
    }

    pub fn get_header_by_name(&self, key: &HeaderName) -> Option<Cow<'a, str>> {
        self.headers.get(key).map(header_text)
    }

    pub fn get_header_values<'s>(&'s self, key: &str) -> SmallVec<[Cow<'s, str>; 4]> {
        self.headers.get_all(key).iter().map(header_text).collect()
    }
}

/// A header value as text. Only a value that is not plain ASCII allocates: it decodes as latin-1, like Starlette.
pub fn header_text(value: &HeaderValue) -> Cow<'_, str> {
    value.to_str().map_or_else(
        |_| Cow::Owned(value.as_bytes().iter().copied().map(char::from).collect()),
        Cow::Borrowed,
    )
}
