//! The parsed form of an endpoint parameter.
//! The request extraction, the dependencies, and the OpenAPI schema read these types.

use crate::kernel_params::ParamKernel;
use crate::kernel_validation::{KernelOutcome, ModelKernel};
use fastrapi_core::params::{ParameterConstraints, ParameterSource};
use fastrapi_pyutil::call::ArgName;
use pyo3::prelude::*;
use pyo3::types::PyString;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FastKind {
    Str,
    Int,
    Float,
    Bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmptyDefault {
    List,
    Dict,
    Set,
}

#[derive(Clone, Debug)]
pub struct ModelKey {
    pub lookup: String,
    pub alias: Py<PyString>,
    pub sequence: bool,
    /// The first key of its field, which names the field in `OpenAPI`.
    pub primary: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelPresence {
    OwnKeys,
    AnyKey,
}

/// Schema property names a form model renames to its request names in `OpenAPI`.
pub type SchemaAliases = Box<[(String, Box<[String]>)]>;

#[derive(Debug)]
pub struct ParamModel {
    pub annotation: Py<PyAny>,
    pub keys: Box<[ModelKey]>,
    pub presence: Option<ModelPresence>,
    pub union: bool,
    pub schema_aliases: Option<SchemaAliases>,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "Parsed parameter tracks multiple boolean validation and extraction flags"
)]
#[derive(Clone, Debug)]
pub struct ParsedParameter {
    pub name: String,
    pub name_py: ArgName,
    pub external_name: String,
    pub alias_choices: Option<Box<[(String, Py<PyString>)]>>,
    pub alias_py: Py<PyString>,
    pub header_name: Option<axum::http::HeaderName>,
    pub source: ParameterSource,
    pub annotation: Option<Py<PyAny>>,
    pub default_value: Option<Py<PyAny>>,
    pub make_default: Option<Py<PyAny>>,
    pub has_default: bool,
    pub required: bool,
    pub is_list: bool,
    pub description: Option<String>,
    pub constraints: ParameterConstraints,
    pub param_object: Option<Py<PyAny>>,
    pub is_pydantic_model: bool,
    pub model: Option<Arc<ParamModel>>,
    pub loc_renames: Option<Py<PyAny>>,
    pub is_file: bool,
    pub is_form: bool,
    pub read_bytes: bool,
    pub embed: bool,
    pub fast: Option<FastKind>,
    pub fast_list: Option<FastKind>,
    pub fast_pattern: Option<regex::Regex>,
    pub empty_default: Option<EmptyDefault>,
    pub kernel: Option<Arc<ParamKernel>>,
    pub validate: Py<PyAny>,
    pub validate_json: Option<Py<PyAny>>,
    pub validator_index: Option<usize>,
}

impl ParsedParameter {
    /// The model of a form parameter that is not embedded, as FastAPI's `_get_form_models`.
    #[must_use]
    pub fn form_model(&self) -> Option<&ParamModel> {
        self.model
            .as_deref()
            .filter(|_| self.is_form && !self.embed)
    }
}

/// Whether body fields go in an object with one key for each field, as FastAPI's `_should_embed_body_fields`.
/// Two dependencies can declare the same field, so the fields count by name.
#[must_use]
pub fn embeds_body_fields(fields: &[&ParsedParameter]) -> bool {
    let Some((first, rest)) = fields.split_first() else {
        return false;
    };
    if rest.iter().any(|field| field.name != first.name) {
        return true;
    }
    let first_model = first.form_model();
    // dependencies can use the same parameter name for different form models.
    if let Some(model) = first_model
        && rest.iter().any(|field| {
            field
                .form_model()
                .is_none_or(|other| !other.annotation.is(&model.annotation))
        })
    {
        return true;
    }
    first.embed || (first.is_form && !first.is_pydantic_model && first_model.is_none())
}

/// The validators of a pydantic model parameter of an endpoint.
#[derive(Clone)]
pub struct PydanticValidator {
    pub name: String,
    pub model_class: Py<PyAny>,
    pub kernel: ModelKernel,
    pub validate_json: Option<Py<PyAny>>,
    pub validate_python: Py<PyAny>,
    pub core_validator: Option<Py<PyAny>>,
    pub validate_json_method: Option<Py<PyAny>>,
}

impl PydanticValidator {
    /// Validates a JSON body against the model with the kernel, when the kernel can.
    #[inline]
    pub fn validate_with_kernel(&self, py: Python<'_>, raw: &[u8]) -> Option<KernelOutcome> {
        self.kernel.validate(py, &self.model_class, &self.name, raw)
    }
}
