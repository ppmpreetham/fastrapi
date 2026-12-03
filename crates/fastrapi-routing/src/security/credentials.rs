//! The credential classes that the HTTP security classes give to the endpoint.
//! Each class is a small pydantic-like model with `model_dump`, `model_dump_json`, `model_validate`, and `model_copy`.

use pyo3::prelude::*;
use pyo3::types::{PyAny, PyDict, PyString};

use crate::macros::credentials_model;

/// The HTTP authorization credentials in the result of using `HTTPBearer` or
/// `HTTPDigest` in a dependency.
///
/// The HTTP authorization header value is split by the first space.
///
/// The first part is the `scheme`, the second part is the `credentials`.
///
/// For example, in an HTTP Bearer token scheme, the client will send a header
/// like:
///
/// ```
/// Authorization: Bearer deadbeef12346
/// ```
///
/// In this case:
///
/// * `scheme` will have the value `"Bearer"`
/// * `credentials` will have the value `"deadbeef12346"`
#[pyclass(
    frozen,
    name = "HTTPAuthorizationCredentials",
    module = "fastrapi.security.http",
    get_all,
    from_py_object,
    eq
)]
#[derive(Clone, PartialEq, Eq)]
pub struct HTTPAuthorizationCredentials {
    pub scheme: String,
    pub credentials: String,
}

impl std::fmt::Debug for HTTPAuthorizationCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HTTPAuthorizationCredentials")
            .field("scheme", &self.scheme)
            .field("credentials", &"<redacted>")
            .finish()
    }
}

#[pymethods]
impl HTTPAuthorizationCredentials {
    #[new]
    #[pyo3(signature = (*, scheme, credentials))]
    const fn new(scheme: String, credentials: String) -> Self {
        Self {
            scheme,
            credentials,
        }
    }
}

/// The HTTP Basic credentials given as the result of using `HTTPBasic` in a
/// dependency.
///
/// Read more about it in the
/// [FastAPI docs for HTTP Basic Auth](https://fastapi.tiangolo.com/advanced/security/http-basic-auth/).
#[pyclass(
    frozen,
    name = "HTTPBasicCredentials",
    module = "fastrapi.security.http",
    get_all,
    from_py_object,
    eq
)]
#[derive(Clone, PartialEq, Eq)]
pub struct HTTPBasicCredentials {
    pub username: String,
    pub password: String,
}

impl std::fmt::Debug for HTTPBasicCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HTTPBasicCredentials")
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .finish()
    }
}

#[pymethods]
impl HTTPBasicCredentials {
    #[new]
    #[pyo3(signature = (*, username, password))]
    const fn new(username: String, password: String) -> Self {
        Self { username, password }
    }
}

pub(crate) fn credentials_dump<'py>(
    py: Python<'py>,
    fields: [(&str, &str); 2],
    include: Option<&Bound<'py, PyAny>>,
    exclude: Option<&Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyDict>> {
    let dump = PyDict::new(py);
    for (name, value) in fields {
        let included = include.map_or(Ok(true), |include| include.contains(name))?;
        let excluded = exclude.map_or(Ok(false), |exclude| exclude.contains(name))?;
        if included && !excluded {
            dump.set_item(name, value)?;
        }
    }
    Ok(dump)
}

/// The repr of a pydantic model, like `HTTPBasicCredentials(username='a', password='b')`.
pub(crate) fn credentials_repr(
    py: Python<'_>,
    name: &str,
    [(first, first_value), (second, second_value)]: [(&str, &str); 2],
) -> PyResult<String> {
    Ok(format!(
        "{name}({first}={}, {second}={})",
        PyString::new(py, first_value).repr()?,
        PyString::new(py, second_value).repr()?
    ))
}

pub(crate) fn credentials_json(fields: [(&str, &str); 2]) -> String {
    let object: serde_json::Map<String, serde_json::Value> = fields
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value.into()))
        .collect();
    serde_json::Value::Object(object).to_string()
}

credentials_model!(HTTPAuthorizationCredentials, scheme, credentials);
credentials_model!(HTTPBasicCredentials, username, password);
