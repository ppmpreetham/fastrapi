//! Builds the full OpenAPI document of an application.
//! `AppDocument` contains the application settings, and `build_openapi_spec` converts them into
//! the Python document that FastAPI's `openapi()` returns.

use super::document::{Components, OpenApiSpec};
use super::paths::{OperationIds, PathSettings, RouteCollector, build_paths_from_routes};
use super::schema::py_dicts_to_json_vec;
use fastrapi_pyutil::json::py_dict_to_json;
use fastrapi_routing::route::RouteEntry;
use indexmap::IndexMap;
use pyo3::exceptions::PyValueError;
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::types::PyDict;
use serde_json::{Value, json};
use simd_json::owned::Value as JsonValue;
use std::iter::once;
use tracing::debug;

pub struct AppDocument<'a> {
    pub openapi_version: &'a str,
    pub title: &'a str,
    pub version: &'a str,
    pub summary: Option<&'a str>,
    pub description: &'a str,
    pub terms_of_service: Option<&'a str>,
    pub contact: Option<&'a Py<PyAny>>,
    pub license_info: Option<&'a Py<PyAny>>,
    pub servers: Option<&'a Py<PyAny>>,
    pub openapi_tags: Option<&'a Py<PyAny>>,
    pub openapi_external_docs: Option<&'a Py<PyAny>>,
    pub responses: Option<&'a Py<PyAny>>,
    pub webhooks: Option<&'a Py<PyAny>>,
    pub generate_unique_id_function: Option<&'a Py<PyAny>>,
    pub separate_input_output_schemas: bool,
    pub routes: &'a [RouteEntry],
}

pub fn build_openapi_spec<'py>(
    py: Python<'py>,
    app: &AppDocument<'_>,
    collect: RouteCollector,
) -> PyResult<Bound<'py, PyAny>> {
    let mut spec = OpenApiSpec::default();
    app.openapi_version.clone_into(&mut spec.openapi);

    app.title.clone_into(&mut spec.info.title);
    app.version.clone_into(&mut spec.info.version);
    spec.info.summary = app.summary.map(str::to_owned);

    spec.info.description = (!app.description.is_empty()).then(|| app.description.to_owned());
    spec.info.terms_of_service = app.terms_of_service.map(str::to_owned);

    if let Some(contact) = app.contact
        && let Ok(dict) = contact.bind(py).cast::<PyDict>()
    {
        spec.info.contact = Some(py_dict_to_json(py, dict));
    }

    if let Some(license) = app.license_info
        && let Ok(dict) = license.bind(py).cast::<PyDict>()
    {
        spec.info.license = Some(py_dict_to_json(py, dict));
    }

    spec.servers = app
        .servers
        .and_then(|servers| py_dicts_to_json_vec(py, servers))
        .filter(|servers| !servers.is_empty());

    if let Some(tags) = app.openapi_tags {
        spec.tags = py_dicts_to_json_vec(py, tags);
    }

    if let Some(docs) = app.openapi_external_docs
        && let Ok(dict) = docs.bind(py).cast::<PyDict>()
    {
        spec.external_docs = Some(py_dict_to_json(py, dict));
    }

    let mut schemas: IndexMap<String, JsonValue> = IndexMap::new();
    let mut security_schemes: IndexMap<String, JsonValue> = IndexMap::new();

    let settings = PathSettings {
        app_responses: app.responses,
        separate_input_output_schemas: app.separate_input_output_schemas,
        generate_unique_id_function: app.generate_unique_id_function,
        collect,
    };
    let mut operation_ids = OperationIds::default();
    spec.paths = build_paths_from_routes(
        py,
        app.routes,
        &mut schemas,
        &mut security_schemes,
        &mut operation_ids,
        settings,
    )?;

    if let Some(webhooks) = app.webhooks
        && let Some(wh_collected) = collect(py, webhooks.bind(py))
    {
        let wh_paths = build_paths_from_routes(
            py,
            &wh_collected,
            &mut schemas,
            &mut security_schemes,
            &mut operation_ids,
            // like FastAPI's `app.webhooks`, a plain router, the routes keep their own ids.
            PathSettings {
                app_responses: None,
                generate_unique_id_function: None,
                ..settings
            },
        )?;
        spec.webhooks = (!wh_paths.is_empty()).then_some(wh_paths);
    }
    operation_ids.warn(py)?;

    // FastAPI lists component schemas sorted by name.
    schemas.sort_unstable_keys();
    spec.components = (!schemas.is_empty() || !security_schemes.is_empty()).then(|| Components {
        schemas,
        security_schemes,
    });
    debug!("Built OpenAPI spec with {} paths", spec.paths.len());
    validated_document(py, &spec)
}

/// Like FastAPI, the document is the encoded `OpenAPI` model: the models normalise the values
/// and set the key order, and the `None` values are dropped.
fn validated_document<'py>(py: Python<'py>, spec: &OpenApiSpec) -> PyResult<Bound<'py, PyAny>> {
    // serde_json keeps the order of the paths and the schemas, and `json.loads` reads it in order.
    let text = serde_json::to_string(spec).map_err(|err| {
        PyValueError::new_err(format!("Could not build the OpenAPI document: {err}"))
    })?;
    let document = py
        .import(intern!(py, "json"))?
        .call_method1(intern!(py, "loads"), (text,))?;
    let validated = py
        .import(intern!(py, "fastrapi.openapi.models"))?
        .getattr(intern!(py, "OpenAPI"))?
        .call_method1(intern!(py, "model_validate"), (document,))?;
    let kwargs = PyDict::new(py);
    kwargs.set_item(intern!(py, "by_alias"), true)?;
    kwargs.set_item(intern!(py, "exclude_none"), true)?;
    py.import(intern!(py, "fastrapi.encoders"))?
        .getattr(intern!(py, "jsonable_encoder"))?
        .call((validated,), Some(&kwargs))
}

/// The document that FastAPI's `/openapi.json` route serves under the root path `root_path`:
/// the root path is listed first in `servers` unless a server already has its URL.
#[must_use]
pub fn with_root_path_server(document: &Value, root_path: &str) -> Option<Value> {
    let root_path = root_path.trim_end_matches('/');
    let servers = document.get("servers").and_then(Value::as_array);
    let listed = servers.is_some_and(|servers| {
        servers
            .iter()
            .any(|server| server.get("url").and_then(Value::as_str) == Some(root_path))
    });
    if root_path.is_empty() || listed {
        return None;
    }
    let servers = once(json!({ "url": root_path }))
        .chain(servers.into_iter().flatten().cloned())
        .collect();
    let mut document = document.clone();
    document
        .as_object_mut()?
        .insert("servers".to_owned(), Value::Array(servers));
    Some(document)
}
