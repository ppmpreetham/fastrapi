//! The OAuth2 and OpenID Connect security classes.
//! These classes read a bearer token from the `Authorization` header.
//! They also hold the OAuth2 flows for the OpenAPI schema.

use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::types::{PyAny, PyDict, PyTuple};

use super::{Settings, callable, models};
use crate::macros::security_settings;

/// This is the base class for OAuth2 authentication, an instance of it would be used
/// as a dependency. All other OAuth2 classes inherit from it and customize it for
/// each OAuth2 flow.
///
/// You normally would not create a new class inheriting from it but use one of the
/// existing subclasses, and maybe compose them if you want to support multiple flows.
///
/// Read more about it in the
/// [FastAPI docs for Security](https://fastapi.tiangolo.com/tutorial/security/).
#[pyclass(
    frozen,
    subclass,
    name = "OAuth2",
    module = "fastrapi.security.oauth2",
    from_py_object
)]
#[derive(Clone, Debug)]
pub struct OAuth2(pub(crate) Settings<OAuth2Settings>);

security_settings!(OAuth2 ("(*, flows=None, scheme_name=None, description=None, auto_error=True)") =>
    #[derive(Clone, Debug)]
    OAuth2Settings {
        flows: Py<PyAny>,
        scheme_name: Option<String>,
        description: Option<String>,
        auto_error: bool,
    }
);

#[pymethods]
impl OAuth2 {
    #[pyo3(signature = (flows=None, scheme_name=None, description=None, auto_error=true))]
    fn __init__(
        slf: &Bound<'_, Self>,
        flows: Option<Py<PyAny>>,
        scheme_name: Option<String>,
        description: Option<String>,
        auto_error: bool,
    ) -> PyResult<()> {
        let settings = OAuth2Settings {
            flows: flows.unwrap_or_else(|| PyDict::new(slf.py()).into()),
            scheme_name: Some(callable::scheme_name(&slf.get_type(), scheme_name)?),
            description,
            auto_error,
        };
        slf.get().0.init(slf.as_any(), settings)
    }

    #[pyo3(name = "_resolve")]
    fn resolve(slf: &Bound<'_, Self>, request: &Bound<'_, PyAny>) -> PyResult<Option<String>> {
        let auto_error = Self::settings(slf, "auto_error")?.auto_error;
        callable::raw_authorization(slf.as_any(), auto_error, request)
    }

    #[getter]
    fn model<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        let settings = Self::settings(slf, "model")?;
        models::oauth2_model(
            settings.flows.bind(slf.py()),
            settings.description.as_deref(),
        )
    }
}

/// OAuth2 flow for authentication using a bearer token obtained with a password.
/// An instance of it would be used as a dependency.
///
/// Read more about it in the
/// [FastAPI docs for Simple OAuth2 with Password and Bearer](https://fastapi.tiangolo.com/tutorial/security/simple-oauth2/).
#[pyclass(
    frozen,
    subclass,
    name = "OAuth2PasswordBearer",
    module = "fastrapi.security.oauth2",
    from_py_object
)]
#[derive(Clone, Debug)]
pub struct OAuth2PasswordBearer(pub(crate) Settings<PasswordBearerSettings>);

security_settings!(OAuth2PasswordBearer ("(tokenUrl, scheme_name=None, scopes=None, description=None, auto_error=True, refreshUrl=None)") =>
    #[derive(Clone, Debug)]
    PasswordBearerSettings {
        token_url: String,
        refresh_url: Option<String>,
        scheme_name: Option<String>,
        scopes: Option<Py<PyDict>>,
        description: Option<String>,
        auto_error: bool,
    }
);

#[pymethods]
impl OAuth2PasswordBearer {
    #[pyo3(signature = (
        tokenUrl=None,
        scheme_name=None,
        scopes=None,
        description=None,
        auto_error=true,
        refreshUrl=None,
        *,
        token_url=None,
        refresh_url=None
    ))]
    #[expect(
        non_snake_case,
        reason = "FastAPI names these arguments tokenUrl and refreshUrl"
    )]
    #[expect(
        clippy::too_many_arguments,
        reason = "the signature copies FastAPI and keeps the snake_case names"
    )]
    fn __init__(
        slf: &Bound<'_, Self>,
        tokenUrl: Option<String>,
        scheme_name: Option<String>,
        scopes: Option<Py<PyDict>>,
        description: Option<String>,
        auto_error: bool,
        refreshUrl: Option<String>,
        token_url: Option<String>,
        refresh_url: Option<String>,
    ) -> PyResult<()> {
        let settings = PasswordBearerSettings {
            token_url: tokenUrl.or(token_url).ok_or_else(|| {
                missing_arguments("OAuth2PasswordBearer", "positional", &["tokenUrl"])
            })?,
            refresh_url: refreshUrl.or(refresh_url),
            scheme_name: Some(callable::scheme_name(&slf.get_type(), scheme_name)?),
            scopes,
            description,
            auto_error,
        };
        slf.get().0.init(slf.as_any(), settings)
    }

    #[pyo3(name = "_resolve")]
    fn resolve(slf: &Bound<'_, Self>, request: &Bound<'_, PyAny>) -> PyResult<Option<String>> {
        let auto_error = Self::settings(slf, "auto_error")?.auto_error;
        callable::bearer_token(slf.as_any(), auto_error, request)
    }

    #[getter]
    fn model<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        let settings = Self::settings(slf, "model")?;
        let flows = models::oauth2_flow(
            slf.py(),
            "password",
            &[
                ("tokenUrl", Some(&settings.token_url)),
                ("refreshUrl", settings.refresh_url.as_deref()),
            ],
            settings.scopes.as_ref(),
        )?;
        models::oauth2_model(&flows, settings.description.as_deref())
    }
}

/// OAuth2 flow for authentication using a bearer token obtained with an OAuth2 code
/// flow. An instance of it would be used as a dependency.
#[pyclass(
    frozen,
    subclass,
    name = "OAuth2AuthorizationCodeBearer",
    module = "fastrapi.security.oauth2",
    from_py_object
)]
#[derive(Clone, Debug)]
pub struct OAuth2AuthorizationCodeBearer(pub(crate) Settings<AuthorizationCodeSettings>);

security_settings!(OAuth2AuthorizationCodeBearer ("(authorizationUrl, tokenUrl, refreshUrl=None, scheme_name=None, scopes=None, description=None, auto_error=True)") =>
    #[derive(Clone, Debug)]
    AuthorizationCodeSettings {
        authorization_url: String,
        token_url: String,
        refresh_url: Option<String>,
        scopes: Option<Py<PyDict>>,
        scheme_name: Option<String>,
        description: Option<String>,
        auto_error: bool,
    }
);

#[pymethods]
impl OAuth2AuthorizationCodeBearer {
    #[pyo3(signature = (
        authorizationUrl=None,
        tokenUrl=None,
        refreshUrl=None,
        scheme_name=None,
        scopes=None,
        description=None,
        auto_error=true,
        *,
        authorization_url=None,
        token_url=None,
        refresh_url=None
    ))]
    #[expect(
        non_snake_case,
        reason = "FastAPI names these arguments authorizationUrl, tokenUrl and refreshUrl"
    )]
    #[expect(
        clippy::too_many_arguments,
        reason = "the signature copies FastAPI and keeps the snake_case names"
    )]
    fn __init__(
        slf: &Bound<'_, Self>,
        authorizationUrl: Option<String>,
        tokenUrl: Option<String>,
        refreshUrl: Option<String>,
        scheme_name: Option<String>,
        scopes: Option<Py<PyDict>>,
        description: Option<String>,
        auto_error: bool,
        authorization_url: Option<String>,
        token_url: Option<String>,
        refresh_url: Option<String>,
    ) -> PyResult<()> {
        let (authorization_url, token_url) = match (
            authorizationUrl.or(authorization_url),
            tokenUrl.or(token_url),
        ) {
            (Some(authorization_url), Some(token_url)) => (authorization_url, token_url),
            (authorization_url, token_url) => {
                return Err(missing_code_urls(
                    authorization_url.is_none(),
                    token_url.is_none(),
                ));
            }
        };
        let settings = AuthorizationCodeSettings {
            authorization_url,
            token_url,
            refresh_url: refreshUrl.or(refresh_url),
            scopes,
            scheme_name: Some(callable::scheme_name(&slf.get_type(), scheme_name)?),
            description,
            auto_error,
        };
        slf.get().0.init(slf.as_any(), settings)
    }

    #[pyo3(name = "_resolve")]
    fn resolve(slf: &Bound<'_, Self>, request: &Bound<'_, PyAny>) -> PyResult<Option<String>> {
        let auto_error = Self::settings(slf, "auto_error")?.auto_error;
        callable::bearer_token(slf.as_any(), auto_error, request)
    }

    #[getter]
    fn model<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        let settings = Self::settings(slf, "model")?;
        let flows = models::oauth2_flow(
            slf.py(),
            "authorizationCode",
            &[
                ("authorizationUrl", Some(&settings.authorization_url)),
                ("tokenUrl", Some(&settings.token_url)),
                ("refreshUrl", settings.refresh_url.as_deref()),
            ],
            settings.scopes.as_ref(),
        )?;
        models::oauth2_model(&flows, settings.description.as_deref())
    }
}

/// The `TypeError` that Python gives when the `__init__` of `class` misses required arguments.
#[cold]
fn missing_arguments(class: &str, kind: &str, names: &[&str]) -> PyErr {
    let quoted: Vec<String> = names.iter().map(|name| format!("'{name}'")).collect();
    let (listed, plural) = match quoted.as_slice() {
        [one] => (one.clone(), ""),
        [first, second] => (format!("{first} and {second}"), "s"),
        _ => (quoted.join(", "), "s"),
    };
    PyTypeError::new_err(format!(
        "{class}.__init__() missing {} required {kind} argument{plural}: {listed}",
        names.len()
    ))
}

#[cold]
fn missing_code_urls(no_authorization_url: bool, no_token_url: bool) -> PyErr {
    let names: Vec<&str> = [
        ("authorizationUrl", no_authorization_url),
        ("tokenUrl", no_token_url),
    ]
    .into_iter()
    .filter_map(|(name, missing)| missing.then_some(name))
    .collect();
    missing_arguments("OAuth2AuthorizationCodeBearer", "positional", &names)
}

/// OpenID Connect authentication class. An instance of it would be used as a
/// dependency.
///
/// **Warning**: this is only a stub to connect the components with OpenAPI in FastAPI,
/// but it doesn't implement the full OpenIdConnect scheme, for example, it doesn't use
/// the OpenIDConnect URL. You would need to subclass it and implement it in your
/// code.
#[pyclass(
    frozen,
    subclass,
    name = "OpenIdConnect",
    module = "fastrapi.security.open_id_connect_url",
    from_py_object
)]
#[derive(Clone, Debug)]
pub struct OpenIdConnect(pub(crate) Settings<OpenIdConnectSettings>);

security_settings!(OpenIdConnect ("(*, openIdConnectUrl, scheme_name=None, description=None, auto_error=True)") =>
    #[derive(Clone, Debug)]
    OpenIdConnectSettings {
        openid_connect_url: String,
        scheme_name: Option<String>,
        description: Option<String>,
        auto_error: bool,
    }
);

#[pymethods]
impl OpenIdConnect {
    #[pyo3(signature = (
        *args,
        openIdConnectUrl=None,
        scheme_name=None,
        description=None,
        auto_error=true,
        openid_connect_url=None
    ))]
    #[expect(
        non_snake_case,
        reason = "FastAPI names this argument openIdConnectUrl"
    )]
    fn __init__(
        slf: &Bound<'_, Self>,
        args: &Bound<'_, PyTuple>,
        openIdConnectUrl: Option<String>,
        scheme_name: Option<String>,
        description: Option<String>,
        auto_error: bool,
        openid_connect_url: Option<String>,
    ) -> PyResult<()> {
        // like FastAPI, all the arguments are keyword-only.
        if !args.is_empty() {
            return Err(PyTypeError::new_err(format!(
                "OpenIdConnect.__init__() takes 1 positional argument but {} were given",
                args.len() + 1
            )));
        }
        let settings = OpenIdConnectSettings {
            openid_connect_url: openIdConnectUrl.or(openid_connect_url).ok_or_else(|| {
                missing_arguments("OpenIdConnect", "keyword-only", &["openIdConnectUrl"])
            })?,
            scheme_name: Some(callable::scheme_name(&slf.get_type(), scheme_name)?),
            description,
            auto_error,
        };
        slf.get().0.init(slf.as_any(), settings)
    }

    #[pyo3(name = "_resolve")]
    fn resolve(slf: &Bound<'_, Self>, request: &Bound<'_, PyAny>) -> PyResult<Option<String>> {
        let auto_error = Self::settings(slf, "auto_error")?.auto_error;
        callable::raw_authorization(slf.as_any(), auto_error, request)
    }

    #[getter]
    fn model<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        let settings = Self::settings(slf, "model")?;
        models::openid_model(
            slf.py(),
            &settings.openid_connect_url,
            settings.description.as_deref(),
        )
    }
}

macro_rules! bearer_challenge {
    ($($ty:ty),+) => {$(
        #[pymethods]
        impl $ty {
            fn make_not_authenticated_error<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
                callable::challenge_error(py, "Bearer")
            }
        }
    )+};
}

bearer_challenge!(
    OAuth2,
    OAuth2PasswordBearer,
    OAuth2AuthorizationCodeBearer,
    OpenIdConnect
);
