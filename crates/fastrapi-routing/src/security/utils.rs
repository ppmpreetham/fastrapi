//! A port of the `fastapi.security.utils` module.
//! It contains `get_authorization_scheme_param` and the function that registers the `utils` submodule.

use pyo3::prelude::*;

/// Splits an `Authorization` header value at the first space into the scheme and the trimmed parameter.
#[inline]
pub(crate) fn split_authorization(header: &str) -> (&str, &str) {
    match header.split_once(' ') {
        Some((scheme, credentials)) => (scheme, credentials.trim()),
        None => (header, ""),
    }
}

#[pyfunction]
#[must_use]
pub fn get_authorization_scheme_param(
    authorization_header_value: Option<&str>,
) -> (String, String) {
    let (scheme, param) = split_authorization(authorization_header_value.unwrap_or_default());
    (scheme.to_owned(), param.to_owned())
}

/// Registers the `utils` submodule on the parent module.
pub fn register_utils_submodule(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let utils = PyModule::new(parent.py(), "utils")?;
    utils.add_function(pyo3::wrap_pyfunction!(
        get_authorization_scheme_param,
        &utils
    )?)?;
    parent.add_submodule(&utils)?;
    Ok(())
}
