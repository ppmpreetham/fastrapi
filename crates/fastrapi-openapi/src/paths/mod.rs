//! Builds the OpenAPI paths object from the routes.
//! It makes the operations, parameters, request bodies, responses, callbacks, and security schemes for each route.

mod body;
mod callbacks;
mod extra_responses;
mod parameters;
mod security;

use super::document::{Operation, PathItem, Response, deep_merge_json};
use super::registry::{SchemaRegistry, substitute};
use super::responses::{ResponseClass, add_validation_error, success_content};
use super::schema::{native_operation_id, schema_title};
use body::{build_request_body, password_form_body};
use callbacks::operation_callbacks;
use extra_responses::{additional_responses, combined_responses};
use fastrapi_core::params::ParameterSource;
use fastrapi_core::path::strip_path_convertors;
use fastrapi_http::status::body_allowed;
use fastrapi_routing::route::{RouteEntry, RouteHandler, method_names};
use fastrapi_routing::security::{OAuth2PasswordRequestForm, OAuth2PasswordRequestFormStrict};
use indexmap::IndexMap;
use parameters::{operation_parameters, sorted_parameters};
use pyo3::exceptions::PyUserWarning;
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PySet};
use security::security_requirements;
use simd_json::json;
use simd_json::owned::Value as JsonValue;
use simd_json::prelude::ValueAsMutObject;
use simd_json::serde::to_owned_value;
use std::borrow::Cow;
use std::collections::HashSet;
use std::ffi::CString;
use std::sync::Arc;

/// Collects the routes of a router or an app, or `None` for an object that has no routes.
pub type RouteCollector = fn(Python<'_>, &Bound<'_, PyAny>) -> Option<Vec<RouteEntry>>;

fn route_object<'py>(
    py: Python<'py>,
    route: &RouteEntry,
    handler: &RouteHandler,
) -> Option<Bound<'py, PyAny>> {
    let kwargs = PyDict::new(py);
    kwargs
        .set_item("methods", method_names(py, &route.methods).ok()?)
        .ok()?;
    kwargs.set_item("name", &route.name).ok()?;
    kwargs.set_item("tags", &route.tags).ok()?;
    kwargs.set_item("summary", &route.summary).ok()?;
    kwargs.set_item("description", &route.description).ok()?;
    kwargs.set_item("operation_id", &route.operation_id).ok()?;
    kwargs.set_item("deprecated", route.deprecated).ok()?;
    kwargs
        .set_item("include_in_schema", route.include_in_schema)
        .ok()?;
    kwargs
        .set_item("path_format", strip_path_convertors(&route.path))
        .ok()?;
    py.import("fastrapi.routing")
        .ok()?
        .getattr("APIRoute")
        .ok()?
        .call(
            (route.path.as_str(), handler.execution.func.bind(py)),
            Some(&kwargs),
        )
        .ok()
}

/// The method that FastAPI's `generate_unique_id` puts in the id: the first one of the
/// `methods` set of the `APIRoute`, so the methods of one declaration share one id.
fn id_method<'a>(py: Python<'_>, route: &'a RouteEntry) -> PyResult<Cow<'a, str>> {
    if route.methods.bits() == route.method.bit() {
        return Ok(Cow::Borrowed(route.method.as_ref()));
    }
    PySet::new(py, method_names(py, &route.methods)?)?
        .iter()
        .next()
        .map_or(Ok(Cow::Borrowed(route.method.as_ref())), |method| {
            method.extract::<String>().map(Cow::Owned)
        })
}

/// The operation id that a `generate_unique_id_function` gives. Like FastAPI, an error of the
/// function is raised.
fn custom_operation_id(
    py: Python<'_>,
    route: &RouteEntry,
    handler: &RouteHandler,
    function: &Py<PyAny>,
) -> PyResult<Option<String>> {
    // the route object is internal to fastrapi: without it, the native id is used.
    let Some(route_object) = route_object(py, route, handler) else {
        return Ok(None);
    };
    // an id that is not a string is ignored, and the native id is used.
    Ok(function
        .bind(py)
        .call1((route_object,))?
        .extract::<String>()
        .ok())
}

pub fn apply_route_overrides(route: &Bound<'_, PyAny>, entry: &mut RouteEntry) {
    let text = |name: &str| {
        route
            .getattr(name)
            .ok()
            .and_then(|value| value.extract::<Option<String>>().ok())
    };
    if let Some(operation_id) = text("operation_id") {
        entry.operation_id = operation_id;
    }
    if let Some(summary) = text("summary") {
        entry.summary = summary;
    }
    if let Some(description) = text("description") {
        entry.description = description;
    }
    if let Some(Some(name)) = text("name") {
        entry.name = name;
    }
    if let Ok(path) = route
        .getattr("path")
        .and_then(|path| path.extract::<String>())
    {
        entry.path = path;
    }
    if let Ok(tags) = route
        .getattr("tags")
        .and_then(|tags| tags.extract::<Vec<String>>())
    {
        entry.tags = tags;
    }
    if let Ok(include) = route
        .getattr("include_in_schema")
        .and_then(|value| value.extract::<bool>())
    {
        entry.include_in_schema = include;
    }
    if let Ok(deprecated) = route
        .getattr("deprecated")
        .and_then(|value| value.extract::<Option<bool>>())
    {
        entry.deprecated = deprecated;
    }
}

/// The operation ids of a document. Like FastAPI's `operation_ids`, a repeated id is reported
/// with a warning that names the endpoint.
#[derive(Default)]
pub struct OperationIds {
    seen: HashSet<String>,
    duplicates: Vec<(String, Py<PyAny>)>,
}

impl OperationIds {
    fn record(&mut self, py: Python<'_>, operation_id: &str, endpoint: &Py<PyAny>) {
        if !self.seen.insert(operation_id.to_owned()) {
            self.duplicates
                .push((operation_id.to_owned(), endpoint.clone_ref(py)));
        }
    }

    /// Emits the `UserWarning` FastAPI gives for each repeated operation id.
    pub fn warn(&self, py: Python<'_>) -> PyResult<()> {
        for (operation_id, endpoint) in &self.duplicates {
            let endpoint = endpoint.bind(py);
            let name = endpoint
                .getattr(intern!(py, "__name__"))
                .map_or_else(|_| "<unnamed_endpoint>".to_owned(), |name| name.to_string());
            let mut message = format!("Duplicate Operation ID {operation_id} for function {name}");
            if let Ok(globals) = endpoint.getattr(intern!(py, "__globals__"))
                && let Ok(file) = globals.call_method1(intern!(py, "get"), ("__file__",))
                && file.is_truthy()?
            {
                message = format!("{message} at {file}");
            }
            PyErr::warn(
                py,
                &py.get_type::<PyUserWarning>(),
                &CString::new(message)?,
                1,
            )?;
        }
        Ok(())
    }
}

/// The application settings that the operations of one document share.
#[derive(Clone, Copy)]
pub struct PathSettings<'a> {
    pub app_responses: Option<&'a Py<PyAny>>,
    pub separate_input_output_schemas: bool,
    pub generate_unique_id_function: Option<&'a Py<PyAny>>,
    pub collect: RouteCollector,
}

pub fn build_paths_from_routes(
    py: Python<'_>,
    collected: &[RouteEntry],
    schemas: &mut IndexMap<String, JsonValue>,
    security_schemes: &mut IndexMap<String, JsonValue>,
    operation_ids: &mut OperationIds,
    settings: PathSettings<'_>,
) -> PyResult<IndexMap<String, PathItem>> {
    let mut paths: IndexMap<String, PathItem> = IndexMap::new();
    let mut registry = SchemaRegistry::default();
    // like FastAPI, which makes one `APIRoute` for the methods of one declaration, they share one id.
    let mut declaration_id: Option<(&RouteEntry, String)> = None;

    for entry in collected {
        let route = effective_route(py, entry);
        if !route.include_in_schema {
            continue;
        }
        let operation_id = match declaration_id.take() {
            Some((previous, id))
                if Arc::ptr_eq(&previous.route_object, &entry.route_object)
                    && previous.path == entry.path =>
            {
                id
            }
            _ => operation_id(py, &route, settings)?,
        };
        operation_ids.record(py, &operation_id, &route.handler.execution.func);
        let operation = build_operation(
            py,
            &route,
            &operation_id,
            schemas,
            security_schemes,
            settings,
            &mut registry,
        )?;
        declaration_id = Some((entry, operation_id));
        paths
            .entry(strip_path_convertors(&route.path))
            .or_default()
            .insert(route.method.as_ref().to_ascii_lowercase(), operation);
    }
    let resolved = registry.resolve(py, settings.separate_input_output_schemas, schemas)?;
    for operation in paths.values_mut().flat_map(IndexMap::values_mut) {
        substitute(operation, &resolved);
    }
    for schema in schemas.values_mut() {
        substitute(schema, &resolved);
    }
    Ok(paths)
}

/// The route with the attributes that the user set on its route object.
/// A plain Starlette route keeps its entry: like FastAPI, it is never documented.
fn effective_route<'a>(py: Python<'_>, route: &'a RouteEntry) -> Cow<'a, RouteEntry> {
    if route.starlette_route.is_some() {
        return Cow::Borrowed(route);
    }
    // The object is cloned out first: reading its attributes calls Python, which must not run under the lock.
    let object = route
        .route_object
        .lock()
        .as_ref()
        .map(|object| object.clone_ref(py));
    let Some(object) = object else {
        return Cow::Borrowed(route);
    };
    let mut entry = route.clone();
    apply_route_overrides(object.bind(py), &mut entry);
    Cow::Owned(entry)
}

/// The operation id of a route: the explicit id, else the id that the `generate_unique_id_function`
/// gives, else the native id.
fn operation_id(
    py: Python<'_>,
    route: &RouteEntry,
    settings: PathSettings<'_>,
) -> PyResult<String> {
    let unique_id_function = route
        .generate_unique_id_function
        .as_ref()
        .or(settings.generate_unique_id_function);
    let custom_id = match (&route.operation_id, unique_id_function) {
        (None, Some(function)) => custom_operation_id(py, route, &route.handler, function)?,
        _ => None,
    };
    match route.operation_id.clone().or(custom_id) {
        Some(id) => Ok(id),
        None => Ok(native_operation_id(
            &route.name,
            &strip_path_convertors(&route.path),
            &id_method(py, route)?,
        )),
    }
}

/// `Some(strict)` when a dependency of the route is an OAuth2 password form.
fn password_form(py: Python<'_>, handler: &RouteHandler) -> Option<bool> {
    handler.payload.dependencies.iter().find_map(|node| {
        let func = node.func.bind(py);
        func.is_instance_of::<OAuth2PasswordRequestForm>()
            .then(|| func.is_instance_of::<OAuth2PasswordRequestFormStrict>())
    })
}

/// The status code and the content of the success response of a route.
fn success_response(
    py: Python<'_>,
    route: &RouteEntry,
    response_class: &ResponseClass,
    operation_id: &str,
    registry: &mut SchemaRegistry,
) -> (String, Response) {
    let handler = route.handler.as_ref();
    let description = route
        .response_description
        .clone()
        .unwrap_or_else(|| "Successful Response".to_string());
    let default_status = handler.response.default_status;
    let success_status = default_status.map_or(response_class.status, |status| status.as_u16());
    let content = default_status
        .is_none_or(|status| body_allowed(status.as_u16()))
        .then(|| success_content(py, handler, response_class, operation_id, registry))
        .flatten();
    (
        success_status.to_string(),
        Response {
            description,
            content,
        },
    )
}

/// The operation object of one route.
fn build_operation(
    py: Python<'_>,
    route: &RouteEntry,
    operation_id: &str,
    schemas: &mut IndexMap<String, JsonValue>,
    security_schemes: &mut IndexMap<String, JsonValue>,
    settings: PathSettings<'_>,
    registry: &mut SchemaRegistry,
) -> PyResult<JsonValue> {
    let handler = route.handler.as_ref();
    let description = endpoint_description(py, None, handler.execution.func.bind(py));
    let security = security_requirements(route, security_schemes);

    let all_params = sorted_parameters(handler);
    let password_form = password_form(py, handler);
    // FastAPI documents a 422 response only for routes that read request parameters or a body.
    let validates_request = password_form.is_some()
        || all_params.iter().any(|param| {
            !matches!(
                param.source,
                ParameterSource::BackgroundTasks | ParameterSource::SecurityScopes
            )
        });
    let parameters = operation_parameters(py, &all_params, registry);
    let body_params = handler.payload.flat_body_params();
    let request_body = build_request_body(py, route, &body_params, operation_id, schemas, registry)
        .or_else(|| password_form.map(|strict| password_form_body(operation_id, strict, schemas)));
    let response_class = ResponseClass::of(py, handler.response.response_class.as_ref());
    let success = success_response(py, route, &response_class, operation_id, registry);
    let callbacks = operation_callbacks(
        py,
        route,
        settings.collect,
        schemas,
        &mut |routes, schemas| callback_paths(py, routes, settings.collect, schemas),
    )?;
    let operation = Operation {
        summary: route
            .summary
            .clone()
            .filter(|summary| !summary.is_empty())
            .or_else(|| Some(schema_title(&route.name))),
        description: route
            .description
            .clone()
            .filter(|text| !text.is_empty())
            .or(description),
        operation_id: Some(operation_id.to_owned()),
        tags: (!route.tags.is_empty()).then(|| route.tags.clone()),
        deprecated: route.deprecated,
        parameters,
        request_body,
        responses: IndexMap::from([success]),
        callbacks,
        security,
    };

    // the operation holds only strings and json values, so its conversion cannot fail.
    let mut operation_val = to_owned_value(&operation).unwrap_or_else(|_| json!({}));
    if let Some(responses) =
        combined_responses(py, settings.app_responses, route.responses.as_ref())
        && let Some(processed) = additional_responses(
            py,
            &responses,
            &operation.responses,
            response_class
                .media_type
                .as_deref()
                .unwrap_or("application/json"),
            operation_id,
            registry,
        )?
        && let Some(op_obj) = operation_val.as_object_mut()
        && let Some(op_resp) = op_obj.get_mut("responses")
    {
        deep_merge_json(op_resp, processed);
    }
    if validates_request
        && let Some(responses) = operation_val
            .as_object_mut()
            .and_then(|operation| operation.get_mut("responses"))
            .and_then(ValueAsMutObject::as_object_mut)
    {
        add_validation_error(responses, schemas);
    }
    if let Some(extra) = &route.openapi_extra {
        deep_merge_json(&mut operation_val, extra.clone());
    }
    Ok(operation_val)
}

/// The paths of callback routes. Like FastAPI, the security schemes of callbacks are not documented.
fn callback_paths(
    py: Python<'_>,
    routes: &[RouteEntry],
    collect: RouteCollector,
    schemas: &mut IndexMap<String, JsonValue>,
) -> PyResult<IndexMap<String, PathItem>> {
    build_paths_from_routes(
        py,
        routes,
        schemas,
        &mut IndexMap::new(),
        &mut OperationIds::default(),
        PathSettings {
            app_responses: None,
            separate_input_output_schemas: false,
            generate_unique_id_function: None,
            collect,
        },
    )
}

#[must_use]
pub fn endpoint_description(
    py: Python<'_>,
    explicit: Option<&str>,
    endpoint: &Bound<'_, PyAny>,
) -> Option<String> {
    let cleaned;
    let text = if let Some(text) = explicit.filter(|text| !text.is_empty()) {
        text
    } else {
        let doc = endpoint
            .getattr("__doc__")
            .ok()
            .filter(|doc| !doc.is_none())?;
        cleaned = py
            .import("inspect")
            .and_then(|inspect| inspect.call_method1("cleandoc", (doc,)))
            .and_then(|text| text.extract::<String>())
            .ok()?;
        &cleaned
    };
    let text = text.split('\x0c').next().unwrap_or_default().trim();
    (!text.is_empty()).then(|| text.to_owned())
}
