//! Builds the OpenAPI models of the security classes, as the `model` attribute of each class gives them.

use pyo3::prelude::*;
use pyo3::types::{PyAny, PyDict, PyString};

fastrapi_pyutil::cached_py_import!(API_KEY_MODEL, "fastrapi.openapi.models", "APIKey");
fastrapi_pyutil::cached_py_import!(HTTP_MODEL, "fastrapi.openapi.models", "HTTPBase");
fastrapi_pyutil::cached_py_import!(BEARER_MODEL, "fastrapi.openapi.models", "HTTPBearer");
fastrapi_pyutil::cached_py_import!(OAUTH2_MODEL, "fastrapi.openapi.models", "OAuth2");
fastrapi_pyutil::cached_py_import!(OPENID_MODEL, "fastrapi.openapi.models", "OpenIdConnect");

fn build_model<'py>(
    model: &Bound<'py, PyAny>,
    fields: &[(&str, &Bound<'py, PyAny>)],
    description: Option<&str>,
) -> PyResult<Bound<'py, PyAny>> {
    let kwargs = PyDict::new(model.py());
    for (name, value) in fields {
        kwargs.set_item(*name, value)?;
    }
    kwargs.set_item("description", description)?;
    model.call((), Some(&kwargs))
}

pub(crate) fn api_key_model<'py>(
    py: Python<'py>,
    location: &str,
    name: &str,
    description: Option<&str>,
) -> PyResult<Bound<'py, PyAny>> {
    let location = PyString::new(py, location).into_any();
    let name = PyString::new(py, name).into_any();
    build_model(
        API_KEY_MODEL.get(py)?,
        &[("in", &location), ("name", &name)],
        description,
    )
}

pub(crate) fn http_model<'py>(
    py: Python<'py>,
    scheme: &str,
    description: Option<&str>,
) -> PyResult<Bound<'py, PyAny>> {
    let scheme = PyString::new(py, scheme).into_any();
    build_model(HTTP_MODEL.get(py)?, &[("scheme", &scheme)], description)
}

pub(crate) fn bearer_model<'py>(
    py: Python<'py>,
    bearer_format: Option<&str>,
    description: Option<&str>,
) -> PyResult<Bound<'py, PyAny>> {
    let bearer_format = bearer_format.into_pyobject(py)?.into_any();
    build_model(
        BEARER_MODEL.get(py)?,
        &[("bearerFormat", &bearer_format)],
        description,
    )
}

pub(crate) fn oauth2_model<'py>(
    flows: &Bound<'py, PyAny>,
    description: Option<&str>,
) -> PyResult<Bound<'py, PyAny>> {
    build_model(
        OAUTH2_MODEL.get(flows.py())?,
        &[("flows", flows)],
        description,
    )
}

pub(crate) fn oauth2_flow<'py>(
    py: Python<'py>,
    flow: &str,
    urls: &[(&str, Option<&str>)],
    scopes: Option<&Py<PyDict>>,
) -> PyResult<Bound<'py, PyAny>> {
    let settings = PyDict::new(py);
    for (name, url) in urls {
        settings.set_item(*name, url)?;
    }
    match scopes {
        Some(scopes) => settings.set_item("scopes", scopes)?,
        None => settings.set_item("scopes", PyDict::new(py))?,
    }
    let flows = PyDict::new(py);
    flows.set_item(flow, settings)?;
    Ok(flows.into_any())
}

pub(crate) fn openid_model<'py>(
    py: Python<'py>,
    url: &str,
    description: Option<&str>,
) -> PyResult<Bound<'py, PyAny>> {
    let url = PyString::new(py, url).into_any();
    build_model(
        OPENID_MODEL.get(py)?,
        &[("openIdConnectUrl", &url)],
        description,
    )
}
