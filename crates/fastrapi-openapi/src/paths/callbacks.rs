//! The callbacks of an operation.
//! This module knows the shape of the `callbacks` object. The caller builds the paths of the
//! callback routes, as a callback route is documented like any other route.

use super::RouteCollector;
use crate::document::{PathItem, deep_merge_json};
use crate::responses::VALIDATION_ERROR_SCHEMAS;
use fastrapi_routing::route::RouteEntry;
use indexmap::IndexMap;
use pyo3::prelude::*;
use pyo3::types::PyDict;
use simd_json::json;
use simd_json::owned::{Object, Value as JsonValue};
use simd_json::prelude::ValueAsMutObject;
use simd_json::serde::to_owned_value;
use std::slice::from_ref;

/// Builds the path items of a group of callback routes. The schemas of their models go into the map.
pub(super) trait PathBuilder:
    FnMut(&[RouteEntry], &mut IndexMap<String, JsonValue>) -> PyResult<IndexMap<String, PathItem>>
{
}

impl<F> PathBuilder for F where
    F: FnMut(
        &[RouteEntry],
        &mut IndexMap<String, JsonValue>,
    ) -> PyResult<IndexMap<String, PathItem>>
{
}

/// The `callbacks` of an operation: the callbacks of the routers and then the callbacks of the route.
pub(super) fn operation_callbacks(
    py: Python<'_>,
    route: &RouteEntry,
    collect: RouteCollector,
    schemas: &mut IndexMap<String, JsonValue>,
    paths: &mut impl PathBuilder,
) -> PyResult<Option<JsonValue>> {
    let own_callbacks = match &route.callback_routes {
        Some(callbacks) => {
            let mut callback_schemas = IndexMap::new();
            let document = callbacks_document(
                py,
                callbacks.bind(py),
                collect,
                &mut callback_schemas,
                paths,
            )?;
            // Like FastAPI, a callback's own 422 adds no components.
            for (name, schema) in callback_schemas
                .into_iter()
                .filter(|(name, _)| !VALIDATION_ERROR_SCHEMAS.contains(&name.as_str()))
            {
                schemas.entry(name).or_insert(schema);
            }
            document
        }
        None => None,
    };
    Ok(match (route.callbacks.clone(), own_callbacks) {
        (Some(mut inherited), Some(own)) => {
            deep_merge_json(&mut inherited, own);
            Some(inherited)
        }
        (inherited, own) => inherited.or(own),
    })
}

/// The `callbacks` object of an operation. The schemas of the callback models go into `schemas`.
pub(super) fn callbacks_document(
    py: Python<'_>,
    callbacks_bound: &Bound<'_, PyAny>,
    collect: RouteCollector,
    schemas: &mut IndexMap<String, JsonValue>,
    paths: &mut impl PathBuilder,
) -> PyResult<Option<JsonValue>> {
    let mut callbacks_map = Object::new();
    if let Ok(dict) = callbacks_bound.cast::<PyDict>() {
        for (key, routers) in dict.iter() {
            if let Ok(key) = key.extract::<String>()
                && let Ok(routers) = routers.try_iter()
            {
                let mut inner_map = Object::new();
                for collected in routers.flatten().filter_map(|router| collect(py, &router)) {
                    for (path, path_item) in paths(&collected, schemas)? {
                        inner_map.insert(path, path_item_json(&path_item));
                    }
                }
                callbacks_map.insert(key, json!(inner_map));
            }
        }
    } else if let Ok(list) = callbacks_bound.try_iter() {
        for item in list.flatten() {
            insert_listed_callback(py, &item, collect, schemas, paths, &mut callbacks_map)?;
        }
    }
    Ok((!callbacks_map.is_empty()).then(|| JsonValue::Object(Box::new(callbacks_map))))
}

/// Adds the callback routes of one item of a callbacks list. The paths of a router go to the top
/// level, and the paths of a route go below the name of the route.
fn insert_listed_callback(
    py: Python<'_>,
    item: &Bound<'_, PyAny>,
    collect: RouteCollector,
    schemas: &mut IndexMap<String, JsonValue>,
    paths: &mut impl PathBuilder,
    callbacks_map: &mut Object,
) -> PyResult<()> {
    let Some(collected) = collect(py, item) else {
        return Ok(());
    };
    let is_router = item.hasattr("include_router").unwrap_or(false);
    for entry in collected {
        for (path, path_item) in paths(from_ref(&entry), schemas)? {
            let value = path_item_json(&path_item);
            if is_router {
                callbacks_map.insert(path, value);
            } else if let Some(named) = callbacks_map
                .get_mut(entry.name.as_str())
                .and_then(JsonValue::as_object_mut)
            {
                named.insert(path, value);
            } else {
                let mut named = Object::new();
                named.insert(path, value);
                callbacks_map.insert(entry.name.clone(), JsonValue::Object(Box::new(named)));
            }
        }
    }
    Ok(())
}

fn path_item_json(path_item: &PathItem) -> JsonValue {
    to_owned_value(path_item).unwrap_or_else(|_| json!({}))
}
