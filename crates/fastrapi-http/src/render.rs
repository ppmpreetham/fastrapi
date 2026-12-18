//! This module contains the helpers of the Python response classes.
//! The helpers render the content, make the header list, and set cookies.

use fastrapi_pyutil::cached_py_import;
use fastrapi_pyutil::imports::SIMPLE_COOKIE;
use fastrapi_pyutil::json::{JsonLibrary, library_json_bytes, plain_json_bytes};
use pyo3::exceptions::{PyAssertionError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict, PyList, PyString, PyType};
use pyo3::{Borrowed, PyTypeInfo, intern};
use std::borrow::Cow;
use std::sync::LazyLock;

pub struct HeadersArg(pub Py<PyDict>);

impl FromPyObject<'_, '_> for HeadersArg {
    type Error = PyErr;

    fn extract(obj: Borrowed<'_, '_, PyAny>) -> PyResult<Self> {
        if let Ok(dict) = obj.cast::<PyDict>() {
            return Ok(Self(dict.to_owned().unbind()));
        }
        let py = obj.py();
        let dict = PyDict::new(py);
        for item in obj.call_method0(intern!(py, "items"))?.try_iter()? {
            let (key, value): (Bound<'_, PyAny>, Bound<'_, PyAny>) = item?.extract()?;
            dict.set_item(key, value)?;
        }
        Ok(Self(dict.unbind()))
    }
}

/// The `value` of `set_cookie`. Like Starlette, a value that the caller gives, `None` too, is
/// written with `str(value)`; the default is `""`.
#[derive(Default)]
pub struct CookieValue(Option<Py<PyAny>>);

impl FromPyObject<'_, '_> for CookieValue {
    type Error = PyErr;

    fn extract(obj: Borrowed<'_, '_, PyAny>) -> PyResult<Self> {
        Ok(Self(Some(obj.to_owned().unbind())))
    }
}

cached_py_import!(pub(crate) JSON_DUMPS, "json", "dumps");
cached_py_import!(pub(crate) JSON_LOADS, "json", "loads");
cached_py_import!(METHOD_DESCRIPTOR, "types", "MethodDescriptorType");
cached_py_import!(GETSET_DESCRIPTOR, "types", "GetSetDescriptorType");
cached_py_import!(WRAPPER_DESCRIPTOR, "types", "WrapperDescriptorType");
cached_py_import!(
    MUTABLE_HEADERS,
    "starlette.datastructures",
    "MutableHeaders"
);

pub struct ResponseParts {
    pub content: Py<PyAny>,
    pub status_code: u16,
    pub headers: Option<Py<PyDict>>,
    pub media_type: Option<Cow<'static, str>>,
    pub background: Option<Py<PyAny>>,
    pub raw_headers: Py<PyList>,
    pub body: Py<PyAny>,
    pub charset: Cow<'static, str>,
}

/// What a Python subclass of a native response class overrides about rendering,
/// recorded by `__init_subclass__` when the class is defined.
pub struct RenderOverrides {
    /// The class defines its own `render`, which its `__init__` calls.
    render: bool,
    media_type: MediaTypeOverride,
    charset: Option<String>,
}

/// The `media_type` of a response class.
enum MediaTypeOverride {
    /// The native class's default.
    Inherited,
    /// A value the class sets itself, which may be `None`.
    Own(Option<String>),
}

/// The overrides of a native class.
static NATIVE: RenderOverrides = RenderOverrides {
    render: false,
    media_type: MediaTypeOverride::Inherited,
    charset: None,
};

/// The overrides of each subclass. The map keeps the class, so its overrides are never freed
/// and each response reads them by reference.
static RENDER_OVERRIDES: LazyLock<papaya::HashMap<usize, (Py<PyType>, &'static RenderOverrides)>> =
    LazyLock::new(papaya::HashMap::new);

impl RenderOverrides {
    /// The overrides of `cls`, a class built on the native response class `T`.
    /// The native classes themselves have none, so their construction never looks them up.
    pub fn of<T: PyTypeInfo>(cls: &Bound<'_, PyType>) -> &'static Self {
        if cls.is(T::type_object(cls.py())) {
            return &NATIVE;
        }
        let key = cls.as_ptr() as usize;
        RENDER_OVERRIDES
            .pin()
            .get(&key)
            .map_or(&NATIVE, |(_, overrides)| *overrides)
    }

    /// Records what `cls` overrides. A class that overrides `render` gets an `__init__`
    /// that calls it, as Starlette's `Response.__init__` does, unless it defines its own.
    pub fn register(cls: &Bound<'_, PyType>) -> PyResult<()> {
        let py = cls.py();
        let overrides = Self {
            render: own_attribute(cls, intern!(py, "render"))?.is_some(),
            media_type: match own_attribute(cls, intern!(py, "media_type"))? {
                Some(media_type) => MediaTypeOverride::Own(media_type.extract()?),
                None => MediaTypeOverride::Inherited,
            },
            charset: own_attribute(cls, intern!(py, "charset"))?
                .map(|charset| charset.extract())
                .transpose()?,
        };
        if overrides.render
            && own_attribute(cls, intern!(py, "__init__"))?.is_none()
            && let Some(init) = cls.getattr_opt(intern!(py, "_render_with_override"))?
        {
            cls.setattr(intern!(py, "__init__"), init)?;
        }
        RENDER_OVERRIDES.pin().insert(
            cls.as_ptr() as usize,
            (cls.clone().unbind(), Box::leak(Box::new(overrides))),
        );
        Ok(())
    }
}

/// The value of `name` on `cls` when a Python class sets it in place of the
/// native class's descriptor.
fn own_attribute<'py>(
    cls: &Bound<'py, PyType>,
    name: &Bound<'py, PyString>,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    let py = cls.py();
    let value = cls.getattr(name)?;
    let native = value.is_instance(METHOD_DESCRIPTOR.get(py)?)?
        || value.is_instance(GETSET_DESCRIPTOR.get(py)?)?
        || value.is_instance(WRAPPER_DESCRIPTOR.get(py)?)?;
    Ok((!native).then_some(value))
}

pub fn response_parts(
    py: Python<'_>,
    class_name: &str,
    overrides: &'static RenderOverrides,
    content: Option<Py<PyAny>>,
    status_code: u16,
    headers: Option<Py<PyDict>>,
    media_type: Option<String>,
    background: Option<Py<PyAny>>,
) -> PyResult<ResponseParts> {
    let content = content.unwrap_or_else(|| py.None());
    let media_type = media_type.map(Cow::Owned).or_else(|| {
        match &overrides.media_type {
            MediaTypeOverride::Own(media_type) => media_type.as_deref(),
            MediaTypeOverride::Inherited => match class_name {
                "HTMLResponse" => Some("text/html"),
                "PlainTextResponse" => Some("text/plain"),
                "JSONResponse" | "ORJSONResponse" | "UJSONResponse" => Some("application/json"),
                _ => None,
            },
        }
        .map(Cow::Borrowed)
    });
    let charset = overrides.charset.as_deref().unwrap_or("utf-8");
    // A class's own `render` runs in its `__init__`, once the instance exists.
    let rendered = class_name != "StreamingResponse" && !overrides.render;
    let body = rendered
        .then(|| render(py, content.bind(py), class_name, charset))
        .transpose()?;
    let raw_headers = init_headers(
        py,
        headers.as_ref().map(|headers| headers.bind(py).as_any()),
        body.as_ref(),
        status_code,
        media_type.as_deref(),
        charset,
    )?;
    let body = body.map_or_else(|| py.None(), Bound::unbind);
    Ok(ResponseParts {
        content,
        status_code,
        headers,
        media_type,
        background,
        raw_headers,
        body,
        charset: Cow::Borrowed(charset),
    })
}

pub fn render<'py>(
    py: Python<'py>,
    content: &Bound<'py, PyAny>,
    kind: &str,
    charset: &str,
) -> PyResult<Bound<'py, PyAny>> {
    match kind {
        "JSONResponse" => render_json(py, content, charset),
        "ORJSONResponse" => library_json_bytes(content, JsonLibrary::Orjson).map(Bound::into_any),
        "UJSONResponse" => library_json_bytes(content, JsonLibrary::Ujson).map(Bound::into_any),
        _ => render_text(py, content, charset),
    }
}

/// Starlette's `JSONResponse.render`.
fn render_json<'py>(
    py: Python<'py>,
    content: &Bound<'py, PyAny>,
    charset: &str,
) -> PyResult<Bound<'py, PyAny>> {
    if charset.eq_ignore_ascii_case("utf-8")
        && let Some(rendered) = plain_json_bytes(content)?
    {
        return Ok(rendered.into_any());
    }
    let kwargs = PyDict::new(py);
    kwargs.set_item(intern!(py, "ensure_ascii"), false)?;
    kwargs.set_item(intern!(py, "allow_nan"), false)?;
    kwargs.set_item(intern!(py, "separators"), (",", ":"))?;
    JSON_DUMPS
        .get(py)?
        .call((content,), Some(&kwargs))?
        .call_method1(intern!(py, "encode"), (charset,))
}

/// Starlette's `Response.render`.
fn render_text<'py>(
    py: Python<'py>,
    content: &Bound<'py, PyAny>,
    charset: &str,
) -> PyResult<Bound<'py, PyAny>> {
    if content.is_none() {
        return Ok(PyBytes::new(py, b"").into_any());
    }
    if content.is_instance_of::<PyBytes>() || content.get_type().name()?.to_str()? == "memoryview" {
        return Ok(content.clone());
    }
    content.call_method1(intern!(py, "encode"), (charset,))
}

pub fn headers<'py>(py: Python<'py>, raw: &Py<PyList>) -> PyResult<Bound<'py, PyAny>> {
    let kwargs = PyDict::new(py);
    kwargs.set_item(intern!(py, "raw"), raw.bind(py))?;
    MUTABLE_HEADERS.get(py)?.call((), Some(&kwargs))
}

pub fn init_headers(
    py: Python<'_>,
    supplied: Option<&Bound<'_, PyAny>>,
    body: Option<&Bound<'_, PyAny>>,
    status: u16,
    media_type: Option<&str>,
    charset: &str,
) -> PyResult<Py<PyList>> {
    let raw = PyList::empty(py);
    if let Some(supplied) = supplied {
        for item in supplied.call_method0(intern!(py, "items"))?.try_iter()? {
            let item = item?;
            let name = item
                .get_item(0)?
                .call_method0(intern!(py, "lower"))?
                .call_method1(intern!(py, "encode"), ("latin-1",))?;
            let value = item
                .get_item(1)?
                .call_method1(intern!(py, "encode"), ("latin-1",))?;
            raw.append((name, value))?;
        }
    }
    let raw = raw.unbind();
    let headers = headers(py, &raw)?;
    if status >= 200
        && status != 204
        && status != 304
        && !headers.contains("content-length")?
        && let Some(body) = body
    {
        headers.set_item("content-length", body.len()?.to_string())?;
    }
    if let Some(media_type) = media_type
        && !headers.contains("content-type")?
    {
        headers.set_item("content-type", content_type(media_type, charset).as_ref())?;
    }
    Ok(raw)
}

#[must_use]
pub fn content_type<'a>(media_type: &'a str, charset: &str) -> Cow<'a, str> {
    let has_charset = media_type
        .as_bytes()
        .windows(8)
        .any(|window| window.eq_ignore_ascii_case(b"charset="));
    if !media_type.starts_with("text/") || has_charset {
        return Cow::Borrowed(media_type);
    }
    if charset == "utf-8" {
        match media_type {
            "text/plain" => return Cow::Borrowed("text/plain; charset=utf-8"),
            "text/html" => return Cow::Borrowed("text/html; charset=utf-8"),
            "text/event-stream" => return Cow::Borrowed("text/event-stream; charset=utf-8"),
            _ => {}
        }
    }
    Cow::Owned(format!("{media_type}; charset={charset}"))
}

/// Adds a `set-cookie` header like Starlette's `Response.set_cookie`. Like Starlette,
/// `SimpleCookie` makes the cookie value with `str(value)`.
pub fn set_cookie(
    py: Python<'_>,
    raw: &Py<PyList>,
    key: &str,
    value: CookieValue,
    max_age: Option<i64>,
    expires: Option<&Bound<'_, PyAny>>,
    path: Option<&str>,
    domain: Option<&str>,
    secure: bool,
    httponly: bool,
    samesite: Option<&str>,
    partitioned: bool,
) -> PyResult<()> {
    if samesite.is_some_and(|value| {
        !["strict", "lax", "none"]
            .iter()
            .any(|allowed| value.eq_ignore_ascii_case(allowed))
    }) {
        return Err(PyAssertionError::new_err(
            "samesite must be either 'strict', 'lax' or 'none'",
        ));
    }
    if partitioned && py.version_info() < (3, 14) {
        return Err(PyValueError::new_err(
            "Partitioned cookies are only supported in Python 3.14 and above.",
        ));
    }
    let jar = SIMPLE_COOKIE.get(py)?.call0()?;
    match value.0 {
        Some(value) => jar.set_item(key, value)?,
        None => jar.set_item(key, intern!(py, ""))?,
    }
    let morsel = jar.get_item(key)?;
    if let Some(value) = path {
        morsel.set_item(intern!(py, "path"), value)?;
    }
    if let Some(value) = domain {
        morsel.set_item(intern!(py, "domain"), value)?;
    }
    if let Some(value) = max_age {
        morsel.set_item("max-age", value)?;
    }
    if secure {
        morsel.set_item(intern!(py, "secure"), true)?;
    }
    if httponly {
        morsel.set_item(intern!(py, "httponly"), true)?;
    }
    if let Some(value) = samesite {
        morsel.set_item(intern!(py, "samesite"), value)?;
    }
    if partitioned {
        morsel.set_item(intern!(py, "partitioned"), true)?;
    }
    if let Some(value) = expires {
        if value.is_instance(&py.import("datetime")?.getattr(intern!(py, "datetime"))?)? {
            let kwargs = PyDict::new(py);
            kwargs.set_item(intern!(py, "usegmt"), true)?;
            morsel.set_item(
                "expires",
                py.import("email.utils")?
                    .getattr(intern!(py, "format_datetime"))?
                    .call((value,), Some(&kwargs))?,
            )?;
        } else {
            morsel.set_item(intern!(py, "expires"), value)?;
        }
    }
    let encoded = morsel
        .call_method0(intern!(py, "OutputString"))?
        .call_method1(intern!(py, "encode"), ("latin-1",))?;
    raw.bind(py)
        .append((PyBytes::new(py, b"set-cookie"), encoded))
}
