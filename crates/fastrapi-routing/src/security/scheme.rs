//! Converts a Python security object into a `SchemeSpec` value.
//! The OpenAPI schema and the route security requirements use this value.

use fastrapi_core::security::SecurityKind;
use fastrapi_pyutil::cached_py_import;
use fastrapi_pyutil::json::{py_any_to_json, py_dict_to_json};
use pyo3::prelude::*;
use pyo3::types::{PyAny, PyDict};

use crate::macros::try_scheme;

use super::{
    APIKeyCookie, APIKeyHeader, APIKeyQuery, HTTPBasic, HTTPBearer, HTTPDigest, OAuth2,
    OAuth2AuthorizationCodeBearer, OAuth2PasswordBearer, OpenIdConnect,
};

cached_py_import!(SECURITY_BASE, "fastrapi.security.base", "SecurityBase");

#[derive(Clone, Debug)]
pub struct SchemeSpec {
    pub name: String,
    pub description: Option<String>,
    pub scopes: Option<simd_json::OwnedValue>,
    pub kind: SecurityKind,
}

fn scopes_json(py: Python<'_>, obj: &Bound<'_, PyAny>) -> Option<simd_json::OwnedValue> {
    let attr = obj.getattr("scopes").ok()?;
    let dict = attr.cast::<PyDict>().ok()?;
    Some(py_dict_to_json(py, dict))
}

#[must_use]
pub fn describe_scheme(py: Python<'_>, obj: &Bound<'_, PyAny>) -> Option<SchemeSpec> {
    use fastrapi_core::security::SecurityKind;
    _ = py;

    try_scheme!(obj, OAuth2PasswordBearer => s, SchemeSpec {
        name: s.scheme_name.clone().unwrap_or_else(|| "OAuth2PasswordBearer".into()),
        description: s.description.clone(),
        scopes: scopes_json(py, obj),
        kind: SecurityKind::OAuth2PasswordBearer {
            token_url: s.token_url.clone(),
            refresh_url: s.refresh_url.clone(),
            auto_error: s.auto_error,
        },
    });
    try_scheme!(obj, OAuth2AuthorizationCodeBearer => s, SchemeSpec {
        name: s.scheme_name.clone().unwrap_or_else(|| "OAuth2AuthorizationCodeBearer".into()),
        description: s.description.clone(),
        scopes: scopes_json(py, obj),
        kind: SecurityKind::OAuth2AuthorizationCode {
            authorization_url: s.authorization_url.clone(),
            token_url: s.token_url.clone(),
            refresh_url: s.refresh_url.clone(),
            auto_error: s.auto_error,
        },
    });
    try_scheme!(obj, OpenIdConnect => s, SchemeSpec {
        name: s.scheme_name.clone().unwrap_or_else(|| "OpenIdConnect".into()),
        description: s.description.clone(),
        scopes: None,
        kind: SecurityKind::OpenIdConnect {
            url: s.openid_connect_url.clone(),
            auto_error: s.auto_error,
        },
    });
    try_scheme!(obj, HTTPDigest => s, SchemeSpec {
        name: s.scheme_name.clone().unwrap_or_else(|| "HTTPDigest".into()),
        description: s.description.clone(),
        scopes: None,
        kind: SecurityKind::HTTPDigest { auto_error: s.auto_error },
    });
    try_scheme!(obj, HTTPBearer => s, SchemeSpec {
        name: s.scheme_name.clone().unwrap_or_else(|| "HTTPBearer".into()),
        description: s.description.clone(),
        scopes: None,
        kind: SecurityKind::HTTPBearer {
            auto_error: s.auto_error,
            bearer_format: s.bearer_format.clone(),
        },
    });
    try_scheme!(obj, HTTPBasic => s, SchemeSpec {
        name: s.scheme_name.clone().unwrap_or_else(|| "HTTPBasic".into()),
        description: s.description.clone(),
        scopes: None,
        kind: SecurityKind::HTTPBasic { auto_error: s.auto_error },
    });
    try_scheme!(obj, APIKeyHeader => s, SchemeSpec {
        name: s.scheme_name.clone().unwrap_or_else(|| "APIKeyHeader".into()),
        description: s.description.clone(),
        scopes: None,
        kind: SecurityKind::APIKeyHeader { name: s.name.clone(), auto_error: s.auto_error },
    });
    try_scheme!(obj, APIKeyQuery => s, SchemeSpec {
        name: s.scheme_name.clone().unwrap_or_else(|| "APIKeyQuery".into()),
        description: s.description.clone(),
        scopes: None,
        kind: SecurityKind::APIKeyQuery { name: s.name.clone(), auto_error: s.auto_error },
    });
    try_scheme!(obj, OAuth2 => s, SchemeSpec {
        name: s.scheme_name.clone().unwrap_or_else(|| "OAuth2".into()),
        description: s.description.clone(),
        scopes: None,
        kind: SecurityKind::OAuth2 {
            flows: py_any_to_json(py, s.flows.bind(py)),
            auto_error: s.auto_error,
        },
    });
    try_scheme!(obj, APIKeyCookie => s, SchemeSpec {
        name: s.scheme_name.clone().unwrap_or_else(|| "APIKeyCookie".into()),
        description: s.description.clone(),
        scopes: None,
        kind: SecurityKind::APIKeyCookie { name: s.name.clone(), auto_error: s.auto_error },
    });

    model_scheme(obj).ok().flatten()
}

fn model_scheme(obj: &Bound<'_, PyAny>) -> PyResult<Option<SchemeSpec>> {
    let py = obj.py();
    if !obj.is_instance(SECURITY_BASE.get(py)?)? {
        return Ok(None);
    }
    let kwargs = PyDict::new(py);
    kwargs.set_item("mode", "json")?;
    kwargs.set_item("by_alias", true)?;
    kwargs.set_item("exclude_none", true)?;
    let scheme = obj
        .getattr("model")?
        .call_method("model_dump", (), Some(&kwargs))?;
    Ok(Some(SchemeSpec {
        name: obj.getattr("scheme_name")?.extract()?,
        description: None,
        scopes: None,
        kind: SecurityKind::Model {
            scheme: py_any_to_json(py, &scheme),
        },
    }))
}
