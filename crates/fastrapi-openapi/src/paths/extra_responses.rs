//! The additional responses of an operation, from the `responses` argument of the app and the route.

use crate::document::Response;
use crate::registry::SchemaRegistry;
use crate::schema::schema_title;
use fastrapi_pyutil::json::py_any_to_json;
use indexmap::IndexMap;
use pyo3::prelude::*;
use pyo3::types::PyDict;
use simd_json::json;
use simd_json::owned::{Object, Value as JsonValue};
use simd_json::prelude::{ValueAsMutObject, ValueAsScalar};

/// The `responses` of the app and of the route as one mapping: the route wins.
pub(super) fn combined_responses<'py>(
    py: Python<'py>,
    app_responses: Option<&Py<PyAny>>,
    route_responses: Option<&Py<PyAny>>,
) -> Option<Bound<'py, PyAny>> {
    match (app_responses, route_responses) {
        (None, None) => None,
        (Some(only), None) | (None, Some(only)) => Some(only.bind(py).clone()),
        (Some(app_level), Some(route_level)) => {
            let merged = PyDict::new(py);
            // the keys come from a dict, so they are hashable and the update cannot fail.
            if let Ok(app_level) = app_level.bind(py).cast::<PyDict>() {
                _ = merged.update(app_level.as_mapping());
            }
            if let Ok(route_level) = route_level.bind(py).cast::<PyDict>() {
                _ = merged.update(route_level.as_mapping());
            }
            Some(merged.into_any())
        }
    }
}

fn status_text(py: Python<'_>, code: &str) -> Option<String> {
    let range = match code {
        "1XX" => Some("Information"),
        "2XX" => Some("Success"),
        "3XX" => Some("Redirection"),
        "4XX" => Some("Client Error"),
        "5XX" => Some("Server Error"),
        "DEFAULT" => Some("Default Response"),
        _ => None,
    };
    if let Some(range) = range {
        return Some(range.to_string());
    }
    let status = code.parse::<u16>().ok()?;
    py.import("http.client")
        .ok()?
        .getattr("responses")
        .ok()?
        .get_item(status)
        .ok()?
        .extract::<String>()
        .ok()
}

pub(super) fn additional_responses(
    py: Python<'_>,
    responses: &Bound<'_, PyAny>,
    existing: &IndexMap<String, Response>,
    media_type: &str,
    unique_id: &str,
    registry: &mut SchemaRegistry,
) -> Option<JsonValue> {
    let dict = responses.cast::<PyDict>().ok()?;
    let mut merged = Object::new();
    for (code, response) in dict.iter() {
        let upper = code.str().ok()?.to_string().to_uppercase();
        let key = if upper == "DEFAULT" {
            "default".to_string()
        } else {
            upper.clone()
        };
        let mut processed = json!({});
        let mut model = None;
        if let Ok(response) = response.cast::<PyDict>() {
            for (name, value) in response.iter() {
                let name = name.extract::<String>().ok()?;
                if name == "model" {
                    model = Some(value).filter(|value| !value.is_none());
                } else if let Some(object) = processed.as_object_mut() {
                    object.insert(name, py_any_to_json(py, &value));
                }
            }
        }
        let object = processed.as_object_mut()?;
        if let Some(model) = model {
            let schema = registry.field(
                &model,
                "serialization",
                Some(schema_title(&format!("Response_{upper}_{unique_id}"))),
            );
            let content = object
                .entry("content".to_string())
                .or_insert_with(|| json!({}));
            if let Some(content) = content.as_object_mut() {
                let media = content
                    .entry(media_type.to_string())
                    .or_insert_with(|| json!({}));
                if let Some(media) = media.as_object_mut()
                    && !media.contains_key("schema")
                {
                    media.insert("schema".to_string(), schema);
                }
            }
        }
        let has_description = object
            .get("description")
            .is_some_and(|description| description.as_str().is_some_and(|text| !text.is_empty()));
        if !has_description {
            let description = existing
                .get(&key)
                .map(|response| response.description.clone())
                .or_else(|| status_text(py, &upper))
                .unwrap_or_else(|| "Additional Response".to_string());
            object.insert("description".to_string(), json!(description));
        }
        merged.insert(key, processed);
    }
    Some(JsonValue::Object(Box::new(merged)))
}
