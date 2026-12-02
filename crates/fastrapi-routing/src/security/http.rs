//! The HTTP security classes `HTTPBearer`, `HTTPBasic`, and `HTTPDigest`, and their credential classes.
//! Each security class reads the `Authorization` header and gives the credentials to the endpoint.

use pyo3::prelude::*;
use pyo3::types::PyAny;
use std::borrow::Cow;

use super::credentials::{HTTPAuthorizationCredentials, HTTPBasicCredentials};
use super::{Settings, callable, models};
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
    module = "fastrapi.security.http",
    from_py_object,
    eq
)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HTTPBearer(pub(crate) Settings<BearerSettings>);

security_settings!(HTTPBearer ("(*, bearerFormat=None, scheme_name=None, description=None, auto_error=True)") =>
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
    ) -> PyResult<Option<HTTPAuthorizationCredentials>> {
        let auto_error = Self::settings(slf, "auto_error")?.auto_error;
        callable::http_bearer_call(slf.as_any(), auto_error, request)
    }

    #[getter]
    fn model<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        let settings = Self::settings(slf, "model")?;
        models::bearer_model(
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
    module = "fastrapi.security.http",
    from_py_object,
    eq
)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HTTPBasic(pub(crate) Settings<BasicSettings>);

security_settings!(HTTPBasic ("(*, scheme_name=None, realm=None, description=None, auto_error=True)") =>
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
    ) -> PyResult<Option<HTTPBasicCredentials>> {
        let auto_error = Self::settings(slf, "auto_error")?.auto_error;
        callable::http_basic_call(slf.as_any(), auto_error, request)
    }

    #[getter]
    fn model<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        let description = Self::settings(slf, "model")?.description.as_deref();
        models::http_model(slf.py(), "basic", description)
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
    module = "fastrapi.security.http",
    from_py_object,
    eq
)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HTTPDigest(pub(crate) Settings<DigestSettings>);

security_settings!(HTTPDigest ("(*, scheme_name=None, description=None, auto_error=True)") =>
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
        models::http_model(slf.py(), "digest", description)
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
