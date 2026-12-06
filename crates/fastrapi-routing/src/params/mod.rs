//! Python parameter classes and the helpers that read endpoint parameters.
//! This module contains the parameter markers, the dependency markers, and the sentinels.
//! It also converts each endpoint parameter into a `ParsedParameter`.

mod constraints;
mod convertors;
mod depends;
mod functions;
mod module;
mod parse;
mod parsed;
mod utils;

pub use convertors::PathParams;
pub use depends::{PyDepends, PySecurity};
pub use functions::{depends_marker, security_marker};
pub use module::{
    CallableKind, errors_with_loc, is_unset, json_error, params_module, resolved_signature,
};
pub use parse::parse_parameter_spec;
pub use parsed::{
    EmptyDefault, FastKind, ModelKey, ModelPresence, ParamModel, ParsedParameter,
    PydanticValidator, SchemaAliases, embeds_body_fields,
};
pub(crate) use utils::{assert_no_field_info, is_dependency_marker};
pub use utils::{
    find_annotated_fastapi_marker, injected_source, is_inspect_empty, list_element_annotation,
};
