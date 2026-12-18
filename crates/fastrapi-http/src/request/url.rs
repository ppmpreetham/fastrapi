//! This module contains `URL`, a port of `starlette.datastructures.URL`.
//! The class keeps the URL as a string and parses the parts at the first access with the CPython `urlsplit` function.
//! `urlsplit` gives the correct result for IPv6 hosts and user information, and the class keeps the parts in a cache.
//! Rust code makes a URL from an ASGI scope and changes the query string.

use fastrapi_pyutil::cached_py_import;
use std::borrow::Cow;
use std::fmt::Write as _;
use std::sync::OnceLock;

cached_py_import!(SPLIT_RESULT, "urllib.parse", "SplitResult");

use pyo3::class::basic::CompareOp;
use pyo3::exceptions::{PyAssertionError, PyKeyError, PyTypeError};
use pyo3::prelude::*;
use pyo3::types::{PyAny, PyBytes, PyDict, PyTuple};
use std::collections::hash_map::DefaultHasher;

struct SplitUrl {
    scheme: Option<String>,
    netloc: Option<String>,
    path: String,
    query: Option<String>,
    fragment: Option<String>,
    hostname: Option<String>,
    port: Option<u16>,
    username: Option<String>,
    password: Option<String>,
}

impl SplitUrl {
    /// The parts that make the URL string, borrowed from this URL.
    fn parts(&self) -> UrlParts<'_> {
        UrlParts {
            scheme: self.scheme.as_deref().map(Cow::Borrowed),
            netloc: self.netloc.as_deref().map(Cow::Borrowed),
            path: Cow::Borrowed(&self.path),
            query: self.query.as_deref().map(Cow::Borrowed),
            fragment: self.fragment.as_deref().map(Cow::Borrowed),
        }
    }
}

/// The parts of a URL string. The parts of a URL that stay the same in a changed URL are borrowed.
struct UrlParts<'a> {
    scheme: Option<Cow<'a, str>>,
    netloc: Option<Cow<'a, str>>,
    path: Cow<'a, str>,
    query: Option<Cow<'a, str>>,
    fragment: Option<Cow<'a, str>>,
}

impl UrlParts<'_> {
    /// Changes the parts that `changes` names, as keyword arguments of `URL` and `URL.replace` do.
    fn change(&mut self, changes: &Bound<'_, PyDict>) -> PyResult<()> {
        for (key, value) in changes.iter() {
            let part = match key.extract()? {
                "scheme" => &mut self.scheme,
                "netloc" => &mut self.netloc,
                "query" => &mut self.query,
                "fragment" => &mut self.fragment,
                "path" => {
                    self.path = Cow::Owned(value.str()?.to_string());
                    continue;
                }
                other => return Err(invalid_component(other)),
            };
            let text = value.str()?.to_string();
            *part = (!text.is_empty()).then_some(Cow::Owned(text));
        }
        Ok(())
    }

    /// Makes the URL string, as `SplitResult.geturl()` does.
    /// The string does not include empty components.
    fn geturl(&self) -> String {
        let mut out = String::with_capacity(64);
        if let Some(scheme) = &self.scheme {
            out.push_str(scheme);
            out.push_str("://");
        }
        if let Some(netloc) = &self.netloc {
            out.push_str(netloc);
        }
        out.push_str(&self.path);
        for (mark, part) in [('?', &self.query), ('#', &self.fragment)] {
            if let Some(part) = part.as_deref().filter(|part| !part.is_empty()) {
                out.push(mark);
                out.push_str(part);
            }
        }
        out
    }
}

fn split_url(url: &str) -> PyResult<SplitUrl> {
    Python::attach(|py| {
        let parts = py
            .import("urllib.parse")?
            .getattr(pyo3::intern!(py, "urlsplit"))?
            .call1((url,))?;
        let get = |name: &str| -> PyResult<Option<String>> {
            let text: String = parts.getattr(name)?.extract()?;
            Ok((!text.is_empty()).then_some(text))
        };
        let netloc = get("netloc")?;
        let (hostname, port, username, password) = netloc
            .as_deref()
            .map_or((None, None, None, None), parse_netloc);
        Ok(SplitUrl {
            scheme: get("scheme")?,
            netloc,
            path: parts.getattr(pyo3::intern!(py, "path"))?.extract()?,
            query: get("query")?,
            fragment: get("fragment")?,
            hostname,
            port,
            username,
            password,
        })
    })
}

/// Extracts `(hostname, port, username, password)` from a netloc, as `urlsplit` does.
/// An IPv6 host keeps its brackets in `host`.
/// The `hostname` value has no brackets and is in lowercase.
fn parse_netloc(netloc: &str) -> (Option<String>, Option<u16>, Option<String>, Option<String>) {
    let (userinfo, hostport) = match netloc.rsplit_once('@') {
        Some((userinfo, hostport)) => (Some(userinfo), hostport),
        None => (None, netloc),
    };
    let (username, password) = match userinfo {
        Some(userinfo) => match userinfo.split_once(':') {
            Some((user, pass)) => (
                (!user.is_empty()).then(|| user.to_string()),
                (!pass.is_empty()).then(|| pass.to_string()),
            ),
            None => ((!userinfo.is_empty()).then(|| userinfo.to_string()), None),
        },
        None => (None, None),
    };
    let (host, port) = if hostport.starts_with('[') {
        hostport.find(']').map_or((Some(hostport), None), |end| {
            let port = hostport[end + 1..]
                .strip_prefix(':')
                .and_then(|p| p.parse().ok());
            (Some(&hostport[..=end]), port)
        })
    } else {
        match hostport.rsplit_once(':') {
            Some((host, port)) => (Some(host), port.parse().ok()),
            None => (Some(hostport), None),
        }
    };
    let hostname = host.map(|h| {
        h.trim_matches(|c| c == '[' || c == ']')
            .to_ascii_lowercase()
    });
    (hostname, port, username, password)
}

/// A port of `starlette._utils.parse_host_header`.
/// It validates the character set instead of the regular expression of the module.
/// Whether the header is a host with a valid port, or without one.
fn is_host_header(header: &str) -> bool {
    split_host_header(header).is_some_and(|(host, port)| {
        !host.is_empty() && host.bytes().all(is_host_byte) && port.is_none_or(is_port)
    })
}

fn is_port(port: &str) -> bool {
    port.bytes().all(|b| b.is_ascii_digit())
        && port.trim_start_matches('0').len() <= 5
        && port.parse::<u32>().unwrap_or(u32::MAX) <= 65535
}

/// The host without its ip literal brackets and the port of a `Host` header.
fn split_host_header(header: &str) -> Option<(&str, Option<&str>)> {
    let Some(rest) = header.strip_prefix('[') else {
        return Some(match header.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (header, None),
        });
    };
    match rest.split_once(']')? {
        (host, "") => Some((host, None)),
        (host, after) => Some((host, Some(after.strip_prefix(':')?))),
    }
}

const fn is_host_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'.' | b'_'
                | b'~'
                | b'%'
                | b'!'
                | b'$'
                | b'&'
                | b'\''
                | b'('
                | b')'
                | b'*'
                | b'+'
                | b','
                | b';'
                | b'='
                | b'-'
        )
}

/// Makes a URL from an ASGI scope, as starlette does.
fn url_from_scope(scope: &Bound<'_, PyAny>) -> PyResult<String> {
    let get_scope_item = |name: &str| -> PyResult<Option<Bound<'_, PyAny>>> {
        match scope.get_item(name) {
            Ok(value) if value.is_none() => Ok(None),
            Ok(value) => Ok(Some(value)),
            Err(err) if err.is_instance_of::<PyKeyError>(scope.py()) => Ok(None),
            Err(err) => Err(err),
        }
    };
    let get_scope_str = |name: &str| -> PyResult<Option<String>> {
        get_scope_item(name)?
            .map(|value| value.extract())
            .transpose()
    };
    let scheme = get_scope_str("scheme")?.map_or(Cow::Borrowed("http"), Cow::Owned);
    let path = get_scope_str("path")?.map_or(Cow::Borrowed("/"), Cow::Owned);
    let query_string: Vec<u8> = get_scope_item("query_string")?
        .and_then(|value| {
            value
                .extract::<Vec<u8>>()
                .ok()
                .or_else(|| value.extract::<String>().ok().map(String::into_bytes))
        })
        .unwrap_or_default();

    let mut host_header: Option<String> = None;
    if let Ok(headers) = scope.get_item(pyo3::intern!(scope.py(), "headers"))
        && let Ok(headers) = headers.cast::<PyDict>()
    {
        host_header = headers
            .get_item(PyBytes::new(scope.py(), b"host"))?
            .map(|value| value.extract::<Vec<u8>>())
            .transpose()?
            .map(|value| String::from_utf8_lossy(&value).into_owned());
    } else if let Ok(headers) = scope.get_item(pyo3::intern!(scope.py(), "headers")) {
        for pair in headers.try_iter()? {
            let pair = pair?;
            let key = pair.get_item(0)?;
            let is_host = match key.cast::<PyBytes>() {
                Ok(key) => key.as_bytes() == b"host",
                Err(_) => key.extract::<Vec<u8>>()? == b"host",
            };
            if is_host {
                let value: Vec<u8> = pair.get_item(1)?.extract()?;
                host_header = Some(String::from_utf8_lossy(&value).into_owned());
                break;
            }
        }
    }

    let netloc = match host_header.filter(|header| is_host_header(header)) {
        Some(host) => Some(Cow::Owned(host)),
        None => get_scope_item("server")?
            .and_then(|value| value.extract::<(String, u16)>().ok())
            .map(|(host, port)| Cow::Owned(server_netloc(host, port, &scheme))),
    };
    let query = String::from_utf8_lossy(&query_string);
    Ok(UrlParts {
        scheme: netloc.is_some().then_some(scheme),
        netloc,
        path,
        query: Some(query),
        fragment: None,
    }
    .geturl())
}

/// The netloc of the `server` of a scope. The default port of `scheme` is left out.
fn server_netloc(host: String, port: u16, scheme: &str) -> String {
    let default_port = match scheme {
        "https" | "wss" => 443,
        _ => 80,
    };
    let host = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host
    };
    if port == default_port {
        host
    } else {
        format!("{host}:{port}")
    }
}

#[pyclass(name = "URL", module = "fastrapi.datastructures", frozen)]
pub struct PyURL {
    /// The full URL string. All other values come from this string.
    url: String,
    /// The cache of the parsed parts. The class fills it at the first access.
    parts: OnceLock<SplitUrl>,
}

impl PyURL {
    pub(crate) const fn from_string(url: String) -> Self {
        Self {
            url,
            parts: OnceLock::new(),
        }
    }

    /// Makes a URL from an ASGI scope, as the starlette `URL(scope=...)` call does.
    pub(crate) fn from_scope(scope: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(Self::from_string(url_from_scope(scope)?))
    }

    fn components(&self) -> PyResult<&SplitUrl> {
        if let Some(parts) = self.parts.get() {
            return Ok(parts);
        }
        let parsed = split_url(&self.url)?;
        Ok(self.parts.get_or_init(|| parsed))
    }
}

fn invalid_component(key: &str) -> PyErr {
    PyTypeError::new_err(format!("Invalid URL component: '{key}'"))
}

/// Encodes one key-value pair, as `urllib.parse.urlencode` does.
/// It uses `quote_plus`, which changes each space to `+`.
fn encode_pair((key, value): &(String, String)) -> String {
    let key: String = form_urlencoded::byte_serialize(key.as_bytes()).collect();
    let value: String = form_urlencoded::byte_serialize(value.as_bytes()).collect();
    format!("{key}={value}").replace("%20", "+")
}

#[pymethods]
impl PyURL {
    #[getter(components)]
    fn split_result<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let parts = self.components()?;
        SPLIT_RESULT.get(py)?.call1((
            parts.scheme.as_deref().unwrap_or_default(),
            parts.netloc.as_deref().unwrap_or_default(),
            &parts.path,
            parts.query.as_deref().unwrap_or_default(),
            parts.fragment.as_deref().unwrap_or_default(),
        ))
    }

    #[new]
    #[pyo3(signature = (url = "", ** components))]
    fn new(_py: Python<'_>, url: &str, components: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        let Some(components) = components else {
            return Ok(Self::from_string(url.to_string()));
        };
        if let Some(scope) = components.get_item(pyo3::intern!(components.py(), "scope"))? {
            if !url.is_empty() {
                return Err(PyAssertionError::new_err(
                    "Cannot set both \"url\" and \"scope\".",
                ));
            }
            return Self::from_scope(&scope);
        }
        let base = split_url(url)?;
        let mut parts = base.parts();
        parts.change(components)?;
        Ok(Self::from_string(parts.geturl()))
    }

    #[getter]
    fn py_components(slf: &Bound<'_, Self>) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let parts = slf.get().components()?;
        let namedtuple = py
            .import("collections")?
            .getattr(pyo3::intern!(py, "namedtuple"))?
            .call1((
                "Components",
                "scheme netloc path query fragment hostname port username password",
            ))?;
        Ok(namedtuple
            .call1((
                parts.scheme.as_deref().unwrap_or_default(),
                parts.netloc.as_deref().unwrap_or_default(),
                &parts.path,
                parts.query.as_deref().unwrap_or_default(),
                parts.fragment.as_deref().unwrap_or_default(),
                &parts.hostname,
                parts.port,
                &parts.username,
                &parts.password,
            ))?
            .unbind())
    }

    #[getter]
    fn scheme(&self) -> PyResult<Option<&str>> {
        Ok(self.components()?.scheme.as_deref())
    }

    #[getter]
    fn netloc(&self) -> PyResult<Option<&str>> {
        Ok(self.components()?.netloc.as_deref())
    }

    #[getter]
    fn hostname(&self) -> PyResult<Option<&str>> {
        Ok(self.components()?.hostname.as_deref())
    }

    #[getter]
    fn port(&self) -> PyResult<Option<u16>> {
        Ok(self.components()?.port)
    }

    #[getter]
    fn username(&self) -> PyResult<Option<&str>> {
        Ok(self.components()?.username.as_deref())
    }

    #[getter]
    fn password(&self) -> PyResult<Option<&str>> {
        Ok(self.components()?.password.as_deref())
    }

    #[getter]
    fn path(&self) -> PyResult<&str> {
        Ok(&self.components()?.path)
    }

    #[getter]
    fn query(&self) -> PyResult<Option<&str>> {
        Ok(self.components()?.query.as_deref())
    }

    #[getter]
    fn fragment(&self) -> PyResult<Option<&str>> {
        Ok(self.components()?.fragment.as_deref())
    }

    #[getter]
    fn is_secure(&self) -> PyResult<bool> {
        Ok(matches!(
            self.components()?.scheme.as_deref(),
            Some("https" | "wss")
        ))
    }

    #[getter]
    fn is_absolute_url(&self) -> PyResult<bool> {
        let parts = self.components()?;
        Ok(parts.scheme.is_some() && parts.netloc.is_some())
    }

    #[getter]
    fn original_url(&self) -> &str {
        &self.url
    }

    fn __str__(&self) -> &str {
        &self.url
    }

    fn __repr__(&self) -> PyResult<String> {
        let url = match &self.components()?.password {
            Some(_) => "********",
            None => self.url.as_str(),
        };
        Ok(format!("URL('{url}')"))
    }

    pub fn __hash__(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = DefaultHasher::new();
        self.url.hash(&mut hasher);
        hasher.finish()
    }

    fn __richcmp__(&self, other: &Bound<'_, PyAny>, op: CompareOp) -> PyResult<bool> {
        let equal = match other.cast::<Self>() {
            Ok(other) => self.url == other.get().url,
            Err(_) => self.url == *other.str()?.to_string_lossy(),
        };
        Ok(match op {
            CompareOp::Eq => equal,
            CompareOp::Ne => !equal,
            _ => false,
        })
    }

    #[pyo3(signature = (**kwargs))]
    fn replace<'a>(
        slf: &Bound<'a, Self>,
        kwargs: Option<&Bound<'a, PyDict>>,
    ) -> PyResult<Bound<'a, Self>> {
        let split = slf.get().components()?;
        let mut parts = split.parts();
        if let Some(changes) = kwargs {
            match replaced_netloc(split, changes)? {
                Some(changes) => parts.change(&changes)?,
                None => parts.change(changes)?,
            }
        }
        Bound::new(slf.py(), Self::from_string(parts.geturl()))
    }

    #[pyo3(signature = (**kwargs))]
    fn include_query_params<'a>(
        slf: &Bound<'a, Self>,
        kwargs: Option<&Bound<'a, PyDict>>,
    ) -> PyResult<Bound<'a, Self>> {
        let py = slf.py();
        let existing = slf.get().components()?.query.as_deref().unwrap_or_default();
        let mut pairs: Vec<(String, String)> = parse_qsl_pairs(existing);
        if let Some(kwargs) = kwargs {
            let updates = urlencode_pairs(kwargs)?;
            let keys: Vec<&str> = updates.iter().map(|(k, _)| k.as_str()).collect();
            pairs.retain(|(key, _)| !keys.contains(&key.as_str()));
            pairs.extend(updates);
        }
        let query = pairs.iter().map(encode_pair).collect::<Vec<_>>().join("&");
        Self::replace(slf, Some(&replace_kwargs(py, &query)?))
    }

    #[pyo3(signature = (**kwargs))]
    fn replace_query_params<'a>(
        slf: &Bound<'a, Self>,
        kwargs: Option<&Bound<'a, PyDict>>,
    ) -> PyResult<Bound<'a, Self>> {
        let py = slf.py();
        let pairs = match kwargs {
            Some(kwargs) => urlencode_pairs(kwargs)?,
            None => Vec::new(),
        };
        let query = pairs.iter().map(encode_pair).collect::<Vec<_>>().join("&");
        Self::replace(slf, Some(&replace_kwargs(py, &query)?))
    }

    #[pyo3(signature = (*keys))]
    fn remove_query_params<'a>(
        slf: &Bound<'a, Self>,
        keys: &Bound<'a, PyTuple>,
    ) -> PyResult<Bound<'a, Self>> {
        let py = slf.py();
        let existing = slf.get().components()?.query.as_deref().unwrap_or_default();
        let remove: Vec<String> = keys.iter().map(|k| k.extract()).collect::<PyResult<_>>()?;
        let pairs: Vec<(String, String)> = parse_qsl_pairs(existing)
            .into_iter()
            .filter(|(key, _)| !remove.contains(key))
            .collect();
        let query = pairs.iter().map(encode_pair).collect::<Vec<_>>().join("&");
        Self::replace(slf, Some(&replace_kwargs(py, &query)?))
    }

    fn make_absolute_url<'a>(slf: Bound<'a, Self>, base_url: &str) -> PyResult<Bound<'a, Self>> {
        let parts = slf.get().components()?;
        if parts.netloc.is_some() {
            return Ok(slf);
        }
        let base = split_url(base_url)?;
        let absolute = format!(
            "{}://{}{}",
            base.scheme.as_deref().unwrap_or("http"),
            base.netloc.as_deref().unwrap_or_default(),
            parts.path,
        );
        Bound::new(slf.py(), Self::from_string(absolute))
    }

    fn __truediv__(&self, other: &str) -> String {
        format!(
            "{}/{}",
            self.url.trim_end_matches('/'),
            other.trim_start_matches('/')
        )
    }
}

/// The changes of `URL.replace` with a new `netloc` in place of the parts of the netloc, or
/// `None` when the changes name no part of the netloc.
fn replaced_netloc<'py>(
    url: &SplitUrl,
    changes: &Bound<'py, PyDict>,
) -> PyResult<Option<Bound<'py, PyDict>>> {
    let py = changes.py();
    let merged = changes.copy()?;
    for name in ["username", "password", "hostname", "port"] {
        if merged.contains(name)? {
            merged.del_item(name)?;
        }
    }
    if merged.len() == changes.len() {
        return Ok(None);
    }
    merged.set_item(pyo3::intern!(py, "netloc"), changed_netloc(url, changes)?)?;
    Ok(Some(merged))
}

/// The netloc of `url` with the parts that `changes` names.
fn changed_netloc(url: &SplitUrl, changes: &Bound<'_, PyDict>) -> PyResult<String> {
    let part = |name: &str| -> PyResult<Option<Bound<'_, PyAny>>> {
        Ok(changes.get_item(name)?.filter(|value| !value.is_none()))
    };
    let text = |name: &str| -> PyResult<Option<String>> {
        part(name)?.map(|value| value.extract()).transpose()
    };
    let (hostname, username, password) = (text("hostname")?, text("username")?, text("password")?);
    let port: Option<u16> = part("port")?.map(|port| port.extract()).transpose()?;

    let mut netloc = String::new();
    if let Some(username) = username.as_deref().or(url.username.as_deref()) {
        netloc.push_str(username);
        if let Some(password) = password.as_deref().or(url.password.as_deref()) {
            netloc.push(':');
            netloc.push_str(password);
        }
        netloc.push('@');
    }
    netloc.push_str(hostname.as_deref().unwrap_or_else(|| kept_host(url)));
    if let Some(port) = port.or(url.port) {
        let _ = write!(netloc, ":{port}");
    }
    Ok(netloc)
}

/// The host that `URL.replace` keeps when the changes name no `hostname`.
fn kept_host(url: &SplitUrl) -> &str {
    let host = url
        .netloc
        .as_deref()
        .and_then(|netloc| netloc.rsplit_once('@'))
        .map_or("", |(_, host)| host);
    host.rsplit_once(':')
        .filter(|(_, port)| port.bytes().all(|b| b.is_ascii_digit()))
        .map_or(host, |(host, _)| host)
}

/// Parses a query string, as `urllib.parse.parse_qsl` with `keep_blank_values=True` does.
fn parse_qsl_pairs(query: &str) -> Vec<(String, String)> {
    form_urlencoded::parse(query.as_bytes())
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect()
}

fn urlencode_pairs(kwargs: &Bound<'_, PyDict>) -> PyResult<Vec<(String, String)>> {
    let mut pairs = Vec::with_capacity(kwargs.len());
    for (key, value) in kwargs.iter() {
        let key: String = key.extract()?;
        if value.is_none() {
            continue;
        }
        let text: String = value.str()?.to_string();
        pairs.push((key, text));
    }
    Ok(pairs)
}

fn replace_kwargs<'py>(py: Python<'py>, query: &str) -> PyResult<Bound<'py, PyDict>> {
    let dict = PyDict::new(py);
    dict.set_item(pyo3::intern!(py, "query"), query)?;
    Ok(dict)
}
