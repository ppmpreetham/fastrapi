//! The additional responses of an operation, from the `responses` argument of the app and the route.

use crate::document::Response;
use crate::registry::SchemaRegistry;
use crate::schema::schema_title;
use fastrapi_pyutil::json::py_any_to_json;
use indexmap::IndexMap;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyInt};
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

/// The status text of a `responses` key. Like FastAPI, a key that is not a range must be an integer.
fn status_text(py: Python<'_>, upper: &str, code: &Bound<'_, PyAny>) -> PyResult<Option<String>> {
    let range = match upper {
        "1XX" => Some("Information"),
        "2XX" => Some("Success"),
        "3XX" => Some("Redirection"),
        "4XX" => Some("Client Error"),
        "5XX" => Some("Server Error"),
        "DEFAULT" => Some("Default Response"),
        _ => None,
    };
    if let Some(range) = range {
        return Ok(Some(range.to_string()));
    }
    let status = py.get_type::<PyInt>().call1((code,))?;
    Ok(py
        .import("http.client")?
        .getattr("responses")?
        .get_item(status)
        .ok()
        .and_then(|text| text.extract::<String>().ok()))
}

pub(super) fn additional_responses(
    py: Python<'_>,
    responses: &Bound<'_, PyAny>,
    existing: &IndexMap<String, Response>,
    media_type: &str,
    unique_id: &str,
    registry: &mut SchemaRegistry,
) -> PyResult<Option<JsonValue>> {
    let Ok(dict) = responses.cast::<PyDict>() else {
        return Ok(None);
    };
    let mut merged = Object::new();
    for (code, response) in dict.iter() {
        let upper = code.str()?.to_string().to_uppercase();
        let status_text = status_text(py, &upper, &code)?;
        let key = if upper == "DEFAULT" {
            "default".to_string()
        } else {
            upper.clone()
        };
        let mut object = Object::new();
        let mut model = None;
        if let Ok(response) = response.cast::<PyDict>() {
            for (name, value) in response.iter() {
                // like the JSON output of FastAPI, a key that is not a string becomes its `str()`.
                let name = name.str()?.to_string();
                if name == "model" {
                    model = Some(value).filter(|value| !value.is_none());
                } else {
                    object.insert(name, py_any_to_json(py, &value));
                }
            }
        }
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
                .or(status_text)
                .unwrap_or_else(|| "Additional Response".to_string());
            object.insert("description".to_string(), json!(description));
        }
        merged.insert(key, JsonValue::Object(Box::new(object)));
    }
    Ok(Some(JsonValue::Object(Box::new(merged))))
}
