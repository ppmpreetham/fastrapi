//! The parameters of an operation, and the marker attributes that the parameters and the bodies share.

use crate::document::Parameter;
use crate::registry::SchemaRegistry;
use crate::schema::schema_title;
use fastrapi_core::params::ParameterSource;
use fastrapi_pyutil::imports::TYPING;
use fastrapi_pyutil::json::py_any_to_json;
use fastrapi_routing::dependencies::DependencyNode;
use fastrapi_routing::params::ParsedParameter;
use fastrapi_routing::params::is_unset;
use fastrapi_routing::route::RouteHandler;
use indexmap::IndexMap;
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyString};
use simd_json::json;
use simd_json::owned::Value as JsonValue;

/// The parameters of the endpoint, and then the parameters of its dependencies.
pub(super) fn request_parameters(handler: &RouteHandler) -> impl Iterator<Item = &ParsedParameter> {
    handler.payload.parsed_params.iter().chain(
        handler
            .payload
            .dependencies
            .iter()
            .flat_map(DependencyNode::parameters),
    )
}

/// The parameters of a route, in the order path, query, header, cookie, other.
pub(super) fn sorted_parameters(handler: &RouteHandler) -> Vec<&ParsedParameter> {
    let mut all_params: Vec<&ParsedParameter> = request_parameters(handler).collect();
    all_params.sort_by_key(|param| match param.source {
        ParameterSource::Path => 0,
        ParameterSource::Query => 1,
        ParameterSource::Header => 2,
        ParameterSource::Cookie => 3,
        ParameterSource::Body
        | ParameterSource::BackgroundTasks
        | ParameterSource::SecurityScopes => 4,
    });
    all_params
}

/// The `parameters` of an operation.
pub(super) fn operation_parameters(
    py: Python<'_>,
    params: &[&ParsedParameter],
    registry: &mut SchemaRegistry,
) -> Option<Vec<Parameter>> {
    // like FastAPI, one parameter for each location and name: the last required one, else the last one.
    let mut unique: IndexMap<(String, String), Parameter> = IndexMap::new();
    for parameter in params
        .iter()
        .flat_map(|param| parameter_entries(py, param, registry))
    {
        let key = (parameter.location.clone(), parameter.name.clone());
        if parameter.required == Some(true)
            || unique
                .get(&key)
                .is_none_or(|kept| kept.required != Some(true))
        {
            unique.insert(key, parameter);
        }
    }
    (!unique.is_empty()).then(|| unique.into_values().collect())
}

/// The documented parameters of one parsed parameter: a parameter model gives one for each field.
fn parameter_entries(
    py: Python<'_>,
    param: &ParsedParameter,
    registry: &mut SchemaRegistry,
) -> Vec<Parameter> {
    let location = match param.source {
        ParameterSource::Path => "path",
        ParameterSource::Query => "query",
        ParameterSource::Header => "header",
        ParameterSource::Cookie => "cookie",
        ParameterSource::Body
        | ParameterSource::BackgroundTasks
        | ParameterSource::SecurityScopes => return Vec::new(),
    };

    let Some(marker) = param.param_object.as_ref().map(|marker| marker.bind(py)) else {
        return Vec::new();
    };
    let include_in_schema = marker
        .getattr(intern!(py, "include_in_schema"))
        .and_then(|value| value.extract::<bool>())
        .unwrap_or(true);
    if !include_in_schema {
        return Vec::new();
    }
    if param.model.is_some() {
        return model_parameters(py, param, location, registry);
    }

    let title = marker_title(py, param);
    let schema = match annotated_field(marker) {
        Some(annotation) => registry.field(&annotation, "validation", Some(title)),
        None => json!({ "title": title }),
    };
    let deprecated = marker
        .getattr(intern!(py, "deprecated"))
        .and_then(|value| value.is_truthy())
        .is_ok_and(|truthy| truthy)
        .then_some(true);
    let (example, examples) = field_examples(py, param);

    vec![Parameter {
        name: param.external_name.clone(),
        location: location.to_string(),
        required: Some(param.required || location == "path"),
        schema: Some(schema),
        description: param.description.clone(),
        deprecated,
        example,
        examples,
    }]
}

fn model_parameters(
    py: Python<'_>,
    param: &ParsedParameter,
    location: &str,
    registry: &mut SchemaRegistry,
) -> Vec<Parameter> {
    let Some(model) = &param.model else {
        return Vec::new();
    };
    let optional = model.presence.is_some() && !param.required;
    let Ok(fields) = model
        .annotation
        .bind(py)
        .getattr(intern!(py, "model_fields"))
    else {
        return Vec::new();
    };
    let Ok(fields) = fields.cast_into::<PyDict>() else {
        return Vec::new();
    };
    fields
        .values()
        .iter()
        .zip(model.keys.iter().filter(|key| key.primary))
        .filter_map(|(info, key)| {
            let text = |name| {
                info.getattr(name)
                    .ok()
                    .and_then(|value| value.extract::<Option<String>>().ok())
                    .flatten()
            };
            let alias = key.alias.bind(py).to_str().ok()?;
            let title = text(intern!(py, "title")).unwrap_or_else(|| schema_title(alias));
            let annotation = annotated_field(&info)?;
            let required = info
                .call_method0(intern!(py, "is_required"))
                .and_then(|value| value.extract::<bool>())
                .ok()?;
            let deprecated = info
                .getattr(intern!(py, "deprecated"))
                .ok()
                .and_then(|value| value.is_truthy().ok())
                .filter(|truthy| *truthy);
            Some(Parameter {
                name: key.lookup.clone(),
                location: location.to_string(),
                required: Some(required && !optional),
                schema: Some(registry.field(&annotation, "validation", Some(title))),
                description: text(intern!(py, "description")),
                deprecated,
                example: None,
                examples: None,
            })
        })
        .collect()
}

/// `Annotated[field_info.annotation, field_info]`, the type FastAPI's `ModelField` builds its
/// schema from, so pydantic documents formats, constraints, defaults and extras.
pub(super) fn annotated_field<'py>(field_info: &Bound<'py, PyAny>) -> Option<Bound<'py, PyAny>> {
    let py = field_info.py();
    TYPING
        .get(py)
        .ok()?
        .getattr(intern!(py, "Annotated"))
        .ok()?
        .get_item((
            field_info.getattr(intern!(py, "annotation")).ok()?,
            field_info,
        ))
        .ok()
}

/// The `example` and `examples` of a parameter or body: like FastAPI, `openapi_examples` wins.
pub(super) fn field_examples(
    py: Python<'_>,
    param: &ParsedParameter,
) -> (Option<JsonValue>, Option<JsonValue>) {
    let json = |value: Bound<'_, PyAny>| py_any_to_json(py, &value);
    match marker_attr(py, param, intern!(py, "openapi_examples"))
        .filter(|examples| examples.is_truthy().unwrap_or(false))
    {
        Some(examples) => (None, Some(json(examples))),
        None => (
            marker_attr(py, param, intern!(py, "example"))
                .filter(|example| !is_unset(example))
                .map(json),
            None,
        ),
    }
}

pub(super) fn marker_media_type(py: Python<'_>, param: &ParsedParameter) -> Option<String> {
    marker_attr(py, param, intern!(py, "media_type"))?
        .extract()
        .ok()
}

/// The title of the marker, else the title made from the request name, as FastAPI's field title.
pub(super) fn marker_title(py: Python<'_>, param: &ParsedParameter) -> String {
    marker_attr(py, param, intern!(py, "title"))
        .and_then(|title| title.extract::<String>().ok())
        .unwrap_or_else(|| schema_title(&param.external_name))
}

pub(super) fn marker_attr<'py>(
    py: Python<'py>,
    param: &ParsedParameter,
    name: &Bound<'py, PyString>,
) -> Option<Bound<'py, PyAny>> {
    param
        .param_object
        .as_ref()?
        .bind(py)
        .getattr(name)
        .ok()
        .filter(|value| !value.is_none())
}
