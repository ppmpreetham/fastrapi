//! The request body of an operation.

use super::parameters::{
    annotated_field, field_examples, marker_attr, marker_media_type, marker_title,
};
use crate::document::{MediaType, RequestBody};
use crate::registry::{SchemaRegistry, TitleRule};
use crate::schema::schema_title;
use fastrapi_core::method::HttpMethod;
use fastrapi_pyutil::json::py_any_to_json;
use fastrapi_routing::annotations::strip_optional;
use fastrapi_routing::route::{
    ModelPresence, ParamModel, ParsedParameter, RouteEntry, embeds_body_fields,
};
use indexmap::IndexMap;
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::types::PyDict;
use simd_json::json;
use simd_json::owned::{Object, Value as JsonValue};
use simd_json::prelude::{ValueAsMutObject, ValueAsScalar};

fn body_field_schema(
    py: Python<'_>,
    param: &ParsedParameter,
    registry: &mut SchemaRegistry,
) -> JsonValue {
    field_schema(py, param, registry, TitleRule::Field, None)
}

/// A field of a `Body_*` schema, which FastAPI makes from a pydantic model of the fields.
fn embedded_field_schema(
    py: Python<'_>,
    param: &ParsedParameter,
    registry: &mut SchemaRegistry,
) -> JsonValue {
    let default = jsonable_default(py, param);
    field_schema(py, param, registry, TitleRule::ModelField, default)
}

fn field_schema(
    py: Python<'_>,
    param: &ParsedParameter,
    registry: &mut SchemaRegistry,
    title_rule: TitleRule,
    default: Option<JsonValue>,
) -> JsonValue {
    let title = marker_title(py, param);
    if param.is_file {
        return file_schema(py, param, &title);
    }
    let Some(annotation) = param.annotation.as_ref() else {
        return json!({ "title": title.as_str() });
    };
    let annotation = match marker_attr(py, param, intern!(py, "discriminator"))
        .or_else(|| annotated_discriminator(py, param))
    {
        Some(discriminator) => discriminated(py, annotation.bind(py), &discriminator)
            .unwrap_or_else(|_| annotation.bind(py).clone()),
        // like FastAPI, the schema comes from the field, with its description and extras.
        None => param
            .param_object
            .as_ref()
            .and_then(|marker| annotated_field(marker.bind(py)))
            .unwrap_or_else(|| annotation.bind(py).clone()),
    };
    registry.body_field(&annotation, title, title_rule, default)
}

/// The schema of a file field: a binary string, or a list of them, with the metadata of the marker.
fn file_schema(py: Python<'_>, param: &ParsedParameter, title: &str) -> JsonValue {
    let binary = json!({ "type": "string", "contentMediaType": "application/octet-stream" });
    let mut schema = if param.is_list {
        json!({ "type": "array", "items": binary })
    } else {
        binary
    };
    if param
        .annotation
        .as_ref()
        .is_some_and(|annotation| strip_optional(py, annotation.bind(py)).is_some())
    {
        schema = json!({ "anyOf": [schema, { "type": "null" }] });
    }
    if let Some(object) = schema.as_object_mut() {
        object.insert("title".to_owned(), json!(title));
        for name in [intern!(py, "description"), intern!(py, "examples")] {
            if let Some(value) = marker_attr(py, param, name) {
                object.insert(name.to_string(), py_any_to_json(py, &value));
            }
        }
    }
    schema
}

fn jsonable_default(py: Python<'_>, param: &ParsedParameter) -> Option<JsonValue> {
    let default = param
        .default_value
        .as_ref()
        .filter(|_| param.has_default)?
        .bind(py);
    if default.is_none() {
        return None;
    }
    let default = py
        .import(intern!(py, "pydantic_core"))
        .and_then(|core| core.call_method1(intern!(py, "to_jsonable_python"), (default,)))
        .unwrap_or_else(|_| default.clone());
    Some(py_any_to_json(py, &default))
}

const fn is_required(param: &ParsedParameter) -> bool {
    param.required || !param.has_default
}

fn form_body_schema(
    py: Python<'_>,
    params: &[&ParsedParameter],
    title: &str,
    registry: &mut SchemaRegistry,
) -> JsonValue {
    let mut properties = Object::new();
    let mut required: Vec<JsonValue> = Vec::new();
    let mut conditions = Vec::new();
    for param in params {
        if let Some(model) = param.form_model() {
            push_form_model_conditions(py, param, model, registry, &mut conditions);
            continue;
        }
        let alias = param.external_name.as_str();
        let schema = embedded_field_schema(py, param, registry);
        if properties.contains_key(alias) {
            conditions.push(json!({ "properties": { alias: schema } }));
        } else {
            properties.insert(alias.to_owned(), schema);
        }
        if is_required(param) && !required.iter().any(|name| name.as_str() == Some(alias)) {
            required.push(json!(alias));
        }
    }
    let mut schema = Object::new();
    schema.insert("type".to_owned(), json!("object"));
    schema.insert("title".to_owned(), json!(title));
    if !properties.is_empty() {
        schema.insert("properties".to_owned(), JsonValue::from(properties));
    }
    if !required.is_empty() {
        schema.insert("required".to_owned(), JsonValue::Array(Box::new(required)));
    }
    schema.insert("allOf".to_owned(), JsonValue::Array(Box::new(conditions)));
    JsonValue::from(schema)
}

fn push_form_model_conditions(
    py: Python<'_>,
    param: &ParsedParameter,
    model: &ParamModel,
    registry: &mut SchemaRegistry,
    conditions: &mut Vec<JsonValue>,
) {
    let title = marker_attr(py, param, intern!(py, "title"))
        .and_then(|title| title.extract::<String>().ok())
        .unwrap_or_else(|| schema_title(&param.name));
    let annotation = model.annotation.bind(py);
    let aliases = model.schema_aliases.as_ref();
    let Some(presence) = model.presence else {
        conditions.push(registry.form_model(annotation, Some(title), aliases));
        return;
    };
    let schema = if model.union {
        registry.field(annotation, "validation", Some(title))
    } else {
        json!({ "anyOf": [registry.form_model(annotation, None, aliases)], "title": title })
    };
    let absent = absent_form_model(model, presence);
    if is_required(param) {
        conditions.push(json!({ "not": absent }));
        conditions.push(schema);
    } else {
        conditions.push(json!({ "anyOf": [absent, schema] }));
    }
}

fn absent_form_model(model: &ParamModel, presence: ModelPresence) -> JsonValue {
    if presence == ModelPresence::AnyKey {
        return json!({ "maxProperties": 0 });
    }
    let mut names: Vec<&str> = model.keys.iter().map(|key| key.lookup.as_str()).collect();
    names.sort_unstable();
    names.dedup();
    if names.is_empty() {
        return json!({});
    }
    let required: Vec<JsonValue> = names
        .into_iter()
        .map(|name| json!({ "required": [name] }))
        .collect();
    json!({ "not": { "anyOf": required } })
}

fn embedded_body_schema(
    py: Python<'_>,
    params: &[&ParsedParameter],
    title: &str,
    registry: &mut SchemaRegistry,
) -> JsonValue {
    let mut properties = Object::new();
    let mut required = Vec::new();
    // two dependencies can declare the same field, and it is documented once.
    for param in params {
        if properties.contains_key(param.external_name.as_str()) {
            continue;
        }
        properties.insert(
            param.external_name.clone(),
            embedded_field_schema(py, param, registry),
        );
        if is_required(param) {
            required.push(json!(param.external_name.as_str()));
        }
    }
    let mut schema = json!({ "properties": properties, "type": "object", "title": title });
    if !required.is_empty()
        && let Some(object) = schema.as_object_mut()
    {
        object.insert("required".to_string(), JsonValue::Array(Box::new(required)));
    }
    schema
}

fn annotated_discriminator<'py>(
    py: Python<'py>,
    param: &ParsedParameter,
) -> Option<Bound<'py, PyAny>> {
    let annotation = marker_attr(py, param, intern!(py, "annotation"))?;
    let metadata = py
        .import(intern!(py, "typing"))
        .ok()?
        .call_method1(intern!(py, "get_args"), (annotation,))
        .ok()?;
    metadata
        .try_iter()
        .ok()?
        .skip(1)
        .flatten()
        .find_map(|item| {
            item.getattr(intern!(py, "discriminator"))
                .ok()
                .filter(|value| !value.is_none())
        })
}

fn discriminated<'py>(
    py: Python<'py>,
    annotation: &Bound<'py, PyAny>,
    discriminator: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let pydantic = py.import(intern!(py, "pydantic"))?;
    let kwargs = PyDict::new(py);
    kwargs.set_item(intern!(py, "discriminator"), discriminator)?;
    let field = pydantic
        .getattr(intern!(py, "Field"))?
        .call((), Some(&kwargs))?;
    py.import(intern!(py, "typing"))?
        .getattr(intern!(py, "Annotated"))?
        .get_item((annotation, field))
}

pub(super) fn build_request_body(
    py: Python<'_>,
    route: &RouteEntry,
    body_params: &[&ParsedParameter],
    unique_id: &str,
    schemas: &mut IndexMap<String, JsonValue>,
    registry: &mut SchemaRegistry,
) -> Option<RequestBody> {
    if body_params.is_empty() || matches!(route.method, HttpMethod::OPTIONS | HttpMethod::TRACE) {
        return None;
    }
    // the parameter flags come from the marker type, and a file marker is also a form marker.
    let has_file = body_params.iter().any(|param| param.is_file);
    let has_form = body_params.iter().any(|param| param.is_form);
    let default_media_type = if has_file {
        "multipart/form-data"
    } else if has_form {
        "application/x-www-form-urlencoded"
    } else {
        "application/json"
    };
    let first = body_params[0];
    let embed = embeds_body_fields(body_params);
    let mut form_models = body_params
        .iter()
        .filter_map(|param| param.form_model())
        .peekable();
    let composed = form_models.peek().is_some()
        && (embed || form_models.any(|model| model.presence.is_some()));

    let (schema, required, media_type) = if embed || composed {
        let wrapper_name = format!("Body_{unique_id}");
        let wrapper = if composed {
            form_body_schema(py, body_params, &wrapper_name, registry)
        } else {
            embedded_body_schema(py, body_params, &wrapper_name, registry)
        };
        schemas.insert(wrapper_name.clone(), wrapper);
        let media_types: Vec<String> = body_params
            .iter()
            .filter(|param| !has_form || param.is_form)
            .filter_map(|param| marker_media_type(py, param))
            .collect();
        let media_type = if has_file
            || (has_form
                && media_types
                    .iter()
                    .any(|media| media == "multipart/form-data"))
        {
            "multipart/form-data".to_string()
        } else {
            match media_types.split_first() {
                Some((media, rest)) if rest.iter().all(|other| other == media) => media.clone(),
                _ => default_media_type.to_string(),
            }
        };
        (
            json!({ "$ref": format!("#/components/schemas/{wrapper_name}") }),
            body_params.iter().any(|param| is_required(param)),
            media_type,
        )
    } else {
        let media_type =
            marker_media_type(py, first).unwrap_or_else(|| default_media_type.to_string());
        (
            body_field_schema(py, first, registry),
            first.required || !first.has_default,
            media_type,
        )
    };

    let (example, examples) = if embed {
        (None, None)
    } else {
        field_examples(py, first)
    };
    let mut content = IndexMap::new();
    content.insert(
        media_type,
        MediaType {
            schema: Some(schema),
            example,
            examples,
            ..MediaType::default()
        },
    );
    Some(RequestBody { required, content })
}

/// The form body of the OAuth2 password form classes. Their `__new__` is Rust, so
/// no parameters are parsed from them, and FastAPI's fields are written out here.
pub(super) fn password_form_body(
    operation_id: &str,
    strict: bool,
    schemas: &mut IndexMap<String, JsonValue>,
) -> RequestBody {
    let name = format!("Body_{operation_id}");
    let nullable = |title: &str| json!({ "anyOf": [{ "type": "string" }, { "type": "null" }], "title": title });
    let (mut grant_type, mut password, mut client_secret, mut required) = (
        json!({ "pattern": "^password$", "title": "Grant Type", "type": "string" }),
        json!({ "title": "Password", "type": "string" }),
        nullable("Client Secret"),
        vec![json!("grant_type"), json!("username"), json!("password")],
    );
    if !strict {
        grant_type = json!({
            "anyOf": [{ "pattern": "^password$", "type": "string" }, { "type": "null" }],
            "title": "Grant Type",
        });
        for schema in [&mut password, &mut client_secret] {
            if let Some(object) = schema.as_object_mut() {
                object.insert("format".to_owned(), json!("password"));
            }
        }
        required.remove(0);
    }
    let schema = json!({
        "properties": {
            "grant_type": grant_type,
            "username": { "title": "Username", "type": "string" },
            "password": password,
            "scope": { "default": "", "title": "Scope", "type": "string" },
            "client_id": nullable("Client Id"),
            "client_secret": client_secret,
        },
        "required": required,
        "title": name,
        "type": "object",
    });
    schemas.insert(name.clone(), schema);
    let media = MediaType {
        schema: Some(json!({ "$ref": format!("#/components/schemas/{name}") })),
        ..MediaType::default()
    };
    RequestBody {
        content: IndexMap::from([("application/x-www-form-urlencoded".to_owned(), media)]),
        required: true,
    }
}
