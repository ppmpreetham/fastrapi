//! The HTTP security classes `HTTPBearer`, `HTTPBasic`, and `HTTPDigest`, and their credential classes.
//! Each security class reads the `Authorization` header and gives the credentials to the endpoint.

use pyo3::prelude::*;
use pyo3::types::{PyAny, PyDict, PyType};
use std::borrow::Cow;

use super::{Settings, callable, scheme};
use crate::macros::{http_challenge, security_settings};

/// HTTP Bearer token authentication.
///
/// ## Usage
///
/// Create an instance object and use that object as the dependency in `Depends()`.
///
/// The dependency result will be an `HTTPAuthorizationCredentials` object containing
/// the `scheme` and the `credentials`.
///
/// ## Example
///
/// ```python
/// from typing import Annotated
///
/// from fastrapi import Depends, FastAPI
/// from fastrapi.security import HTTPAuthorizationCredentials, HTTPBearer
///
/// app = FastAPI()
///
/// security = HTTPBearer()
///
///
/// @app.get("/users/me")
/// def read_current_user(
///     credentials: Annotated[HTTPAuthorizationCredentials, Depends(security)]
/// ):
///     return {"scheme": credentials.scheme, "credentials": credentials.credentials}
/// ```
#[pyclass(
    frozen,
    subclass,
    name = "HTTPBearer",
    module = "fastrapi.security",
    from_py_object,
    eq
)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HTTPBearer(pub(crate) Settings<BearerSettings>);

security_settings!(HTTPBearer =>
    #[derive(Clone, Debug, PartialEq, Eq)]
    BearerSettings {
        bearer_format: Option<String>,
        scheme_name: Option<String>,
        description: Option<String>,
        auto_error: bool,
    }
);

#[pymethods]
impl HTTPBearer {
    #[pyo3(signature = (*, bearerFormat=None, scheme_name=None, description=None, auto_error=true, bearer_format=None))]
    #[expect(non_snake_case, reason = "FastAPI names this argument bearerFormat")]
    fn __init__(
        slf: &Bound<'_, Self>,
        bearerFormat: Option<String>,
        scheme_name: Option<String>,
        description: Option<String>,
        auto_error: bool,
        bearer_format: Option<String>,
    ) -> PyResult<()> {
        let settings = BearerSettings {
            bearer_format: bearerFormat.or(bearer_format),
            scheme_name: Some(callable::scheme_name(&slf.get_type(), scheme_name)?),
            description,
            auto_error,
        };
        slf.get().0.init(slf.as_any(), settings)
    }

    #[pyo3(name = "_resolve")]
    fn resolve(
        slf: &Bound<'_, Self>,
        request: &Bound<'_, PyAny>,
    ) -> PyResult<Option<super::HTTPAuthorizationCredentials>> {
        let auto_error = Self::settings(slf, "auto_error")?.auto_error;
        callable::http_bearer_call(slf.as_any(), auto_error, request)
    }

    #[getter]
    fn model<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        let settings = Self::settings(slf, "model")?;
        scheme::bearer_model(
            slf.py(),
            settings.bearer_format.as_deref(),
            settings.description.as_deref(),
        )
    }
}

impl HTTPBearer {
    #[expect(
        clippy::unnecessary_wraps,
        reason = "http_challenge! calls the same signature on all HTTP classes"
    )]
    const fn challenge(_slf: &Bound<'_, Self>) -> PyResult<Cow<'static, str>> {
        Ok(Cow::Borrowed("Bearer"))
    }
}

/// HTTP Basic authentication.
///
/// Ref: https://datatracker.ietf.org/doc/html/rfc7617
///
/// ## Usage
///
/// Create an instance object and use that object as the dependency in `Depends()`.
///
/// The dependency result will be an `HTTPBasicCredentials` object containing the
/// `username` and the `password`.
///
/// Read more about it in the
/// [FastAPI docs for HTTP Basic Auth](https://fastapi.tiangolo.com/advanced/security/http-basic-auth/).
///
/// ## Example
///
/// ```python
/// from typing import Annotated
///
/// from fastrapi import Depends, FastAPI
/// from fastrapi.security import HTTPBasic, HTTPBasicCredentials
///
/// app = FastAPI()
///
/// security = HTTPBasic()
///
///
/// @app.get("/users/me")
/// def read_current_user(credentials: Annotated[HTTPBasicCredentials, Depends(security)]):
///     return {"username": credentials.username, "password": credentials.password}
/// ```
#[pyclass(
    frozen,
    subclass,
    name = "HTTPBasic",
    module = "fastrapi.security",
    from_py_object,
    eq
)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HTTPBasic(pub(crate) Settings<BasicSettings>);

security_settings!(HTTPBasic =>
    #[derive(Clone, Debug, PartialEq, Eq)]
    BasicSettings {
        scheme_name: Option<String>,
        realm: Option<String>,
        description: Option<String>,
        auto_error: bool,
    }
);

#[pymethods]
impl HTTPBasic {
    #[pyo3(signature = (*, scheme_name=None, realm=None, description=None, auto_error=true))]
    fn __init__(
        slf: &Bound<'_, Self>,
        scheme_name: Option<String>,
        realm: Option<String>,
        description: Option<String>,
        auto_error: bool,
    ) -> PyResult<()> {
        let settings = BasicSettings {
            scheme_name: Some(callable::scheme_name(&slf.get_type(), scheme_name)?),
            realm,
            description,
            auto_error,
        };
        slf.get().0.init(slf.as_any(), settings)
    }

    #[pyo3(name = "_resolve")]
    fn resolve(
        slf: &Bound<'_, Self>,
        request: &Bound<'_, PyAny>,
    ) -> PyResult<Option<super::HTTPBasicCredentials>> {
        let auto_error = Self::settings(slf, "auto_error")?.auto_error;
        callable::http_basic_call(slf.as_any(), auto_error, request)
    }

    #[getter]
    fn model<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        let description = Self::settings(slf, "model")?.description.as_deref();
        scheme::http_model(slf.py(), "basic", description)
    }
}

impl HTTPBasic {
    fn challenge(slf: &Bound<'_, Self>) -> PyResult<Cow<'static, str>> {
        Ok(match &Self::settings(slf, "realm")?.realm {
            Some(realm) if !realm.is_empty() => Cow::Owned(format!("Basic realm=\"{realm}\"")),
            _ => Cow::Borrowed("Basic"),
        })
    }
}

/// HTTP Digest authentication.
///
/// **Warning**: this is only a stub to connect the components with OpenAPI in FastAPI,
/// but it doesn't implement the full Digest scheme, you would need to subclass it
/// and implement it in your code.
///
/// Ref: https://datatracker.ietf.org/doc/html/rfc7616
///
/// ## Usage
///
/// Create an instance object and use that object as the dependency in `Depends()`.
///
/// The dependency result will be an `HTTPAuthorizationCredentials` object containing
/// the `scheme` and the `credentials`.
///
/// ## Example
///
/// ```python
/// from typing import Annotated
///
/// from fastrapi import Depends, FastAPI
/// from fastrapi.security import HTTPAuthorizationCredentials, HTTPDigest
///
/// app = FastAPI()
///
/// security = HTTPDigest()
///
///
/// @app.get("/users/me")
/// def read_current_user(
///     credentials: Annotated[HTTPAuthorizationCredentials, Depends(security)]
/// ):
///     return {"scheme": credentials.scheme, "credentials": credentials.credentials}
/// ```
#[pyclass(
    frozen,
    subclass,
    name = "HTTPDigest",
    module = "fastrapi.security",
    from_py_object,
    eq
)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HTTPDigest(pub(crate) Settings<DigestSettings>);

security_settings!(HTTPDigest =>
    #[derive(Clone, Debug, PartialEq, Eq)]
    DigestSettings {
        scheme_name: Option<String>,
        description: Option<String>,
        auto_error: bool,
    }
);

#[pymethods]
impl HTTPDigest {
    #[pyo3(signature = (*, scheme_name=None, description=None, auto_error=true))]
    fn __init__(
        slf: &Bound<'_, Self>,
        scheme_name: Option<String>,
        description: Option<String>,
        auto_error: bool,
    ) -> PyResult<()> {
        let settings = DigestSettings {
            scheme_name: Some(callable::scheme_name(&slf.get_type(), scheme_name)?),
            description,
            auto_error,
        };
        slf.get().0.init(slf.as_any(), settings)
    }

    #[pyo3(name = "_resolve")]
    fn resolve(
        slf: &Bound<'_, Self>,
        request: &Bound<'_, PyAny>,
    ) -> PyResult<Option<HTTPAuthorizationCredentials>> {
        let auto_error = Self::settings(slf, "auto_error")?.auto_error;
        callable::http_digest_call(slf.as_any(), auto_error, request)
    }

    #[getter]
    fn model<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        let description = Self::settings(slf, "model")?.description.as_deref();
        scheme::http_model(slf.py(), "digest", description)
    }
}

impl HTTPDigest {
    #[expect(
        clippy::unnecessary_wraps,
        reason = "http_challenge! calls the same signature on all HTTP classes"
    )]
    const fn challenge(_slf: &Bound<'_, Self>) -> PyResult<Cow<'static, str>> {
        Ok(Cow::Borrowed("Digest"))
    }
}

http_challenge!(HTTPBearer, HTTPBasic, HTTPDigest);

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
    module = "fastrapi.security",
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
    module = "fastrapi.security",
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

fn credentials_dump<'py>(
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

fn credentials_json(fields: [(&str, &str); 2]) -> String {
    let object: serde_json::Map<String, serde_json::Value> = fields
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value.into()))
        .collect();
    serde_json::Value::Object(object).to_string()
}

macro_rules! credentials_model {
    ($ty:ident, $first:ident, $second:ident) => {
        impl $ty {
            const fn fields(&self) -> [(&'static str, &str); 2] {
                [
                    (stringify!($first), self.$first.as_str()),
                    (stringify!($second), self.$second.as_str()),
                ]
            }
        }

        #[pymethods]
        impl $ty {
            #[pyo3(signature = (*, include=None, exclude=None, **_options))]
            fn model_dump<'py>(
                &self,
                py: Python<'py>,
                include: Option<&Bound<'py, PyAny>>,
                exclude: Option<&Bound<'py, PyAny>>,
                _options: Option<&Bound<'py, PyDict>>,
            ) -> PyResult<Bound<'py, PyDict>> {
                credentials_dump(py, self.fields(), include, exclude)
            }

            #[pyo3(signature = (**_options))]
            fn model_dump_json(&self, _options: Option<&Bound<'_, PyDict>>) -> String {
                credentials_json(self.fields())
            }

            #[classmethod]
            fn model_validate<'py>(
                cls: &Bound<'py, PyType>,
                value: &Bound<'py, PyAny>,
            ) -> PyResult<Bound<'py, PyAny>> {
                if value.is_instance(cls)? {
                    return Ok(value.clone());
                }
                cls.call((), Some(value.cast::<PyDict>()?))
            }

            fn model_copy(&self) -> Self {
                self.clone()
            }
        }
    };
}

credentials_model!(HTTPAuthorizationCredentials, scheme, credentials);
credentials_model!(HTTPBasicCredentials, username, password);
