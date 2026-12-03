//! Starlette's typed path convertors, which change the text of a path parameter before
//! FastAPI validates it: `{x:int}` gives an `int`, `{x:float}` a `float` and `{x:uuid}` a `UUID`.

use super::module::params_module;
use super::parsed::ParsedParameter;
use fastrapi_core::params::ParameterSource;
use fastrapi_core::path::{extract_path_convertors, extract_path_param_names};
use pyo3::intern;
use pyo3::prelude::*;

/// The parameters of a route path: their names, and the typed convertor of each one that has one.
#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub struct PathParams {
    names: Vec<String>,
    convertors: Vec<(String, String)>,
}

impl PathParams {
    #[must_use]
    pub fn new(path: &str) -> Self {
        let names = extract_path_param_names(path);
        let convertors = names
            .iter()
            .cloned()
            .zip(extract_path_convertors(path))
            .filter(|(_, kind)| matches!(kind.as_str(), "int" | "float" | "uuid"))
            .collect();
        Self { names, convertors }
    }

    #[must_use]
    pub fn names(&self) -> &[String] {
        &self.names
    }
}

/// Like FastAPI, a path parameter with a typed convertor validates the converted value. When the
/// annotation is not the type the convertor gives (for example `str` for `{x:uuid}`), the
/// parameter gets a validator that converts first and loses its fast text paths.
pub(super) fn apply_path_convertor(
    py: Python<'_>,
    param: &mut ParsedParameter,
    path_params: &PathParams,
) -> PyResult<()> {
    if param.source != ParameterSource::Path {
        return Ok(());
    }
    let Some((_, kind)) = path_params
        .convertors
        .iter()
        .find(|(name, _)| *name == param.external_name)
    else {
        return Ok(());
    };
    let validator = params_module(py)?
        .getattr(intern!(py, "converted_path_validator"))?
        .call1((kind, param.annotation.as_ref(), &param.validate))?;
    if validator.is_none() {
        return Ok(());
    }
    param.validate = validator.unbind();
    param.fast = None;
    param.kernel = None;
    Ok(())
}
