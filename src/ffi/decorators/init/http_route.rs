//! The decorator of an HTTP route: it analyzes the endpoint and adds the route to the router.

use super::super::markers::chained_markers;
use super::super::router::ensure_unfrozen;
use super::options::RouteOptions;
use super::{func_name, security_requirements};
use ahash::AHashSet;
use fastrapi_core::body::BodyRules;
use fastrapi_core::method::{DeclaredMethods, methods_in};
use fastrapi_core::params::ParameterSource;
use fastrapi_core::path::extract_path_param_names;
use fastrapi_http::response::classes::PyResponse;
use fastrapi_http::response::model::{
    ResponseFormatter, ResponseType, prepare_response_model, response_type_adapter,
};
use fastrapi_http::response::sse::PyEventSourceResponse;
use fastrapi_http::response::stream::stream_factory;
use fastrapi_http::status::body_allowed;
use fastrapi_openapi::paths::endpoint_description;
use fastrapi_openapi::schema::UNVALIDATED_BUILTIN_RETURNS;
use fastrapi_pyutil::call::CallLayout;
use fastrapi_pyutil::imports::STARLETTE_RESPONSE;
use fastrapi_pyutil::json::{SerializationHint, json_to_py_object, py_any_to_json};
use fastrapi_routing::analysis::{
    ParsedRouteMetadata, get_response_type_from_class, parse_route_metadata,
};
use fastrapi_routing::dependencies::{
    OverrideCache, merge_dependencies, parse_external_dependencies,
};
use fastrapi_routing::params::{CallableKind, PathParams, PydanticValidator};
use fastrapi_routing::route::{
    ExecutionMode, ExecutionPlan, PayloadSpec, RouteEntry, RouteHandler, ValidationRules,
};
use parking_lot::Mutex;
use pyo3::Bound;
use pyo3::exceptions::PyAssertionError;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyDict, PyList, PyString, PyType};
use simd_json::OwnedValue;
use smallvec::SmallVec;
use std::iter::once;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, OnceLock};

/// Like FastAPI's `Dependant`, a generator endpoint is a sync or async generator callable,
/// seen through `functools.partial` and `functools.wraps`.
fn is_generator(func: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(CallableKind::Generator.matches(func)? || CallableKind::AsyncGenerator.matches(func)?)
}

fn generator_stream_factory(
    py: Python<'_>,
    func: &Bound<'_, PyAny>,
    response_class: Option<&Py<PyAny>>,
    dump_options: Option<&Py<PyDict>>,
    status_code: Option<u16>,
) -> PyResult<Option<Py<PyAny>>> {
    if !is_generator(func)? {
        return Ok(None);
    }
    let mode = match response_class {
        None => "jsonl",
        Some(class)
            if class.bind(py).cast::<PyType>().is_ok_and(|class| {
                class
                    .is_subclass_of::<PyEventSourceResponse>()
                    .unwrap_or(false)
            }) =>
        {
            "sse"
        }
        Some(_) => "raw",
    };
    let typing = py.import("typing")?;
    let item_type = typing
        .getattr("get_type_hints")?
        .call1((func,))
        .ok()
        .and_then(|hints| hints.get_item("return").ok())
        .and_then(|annotation| {
            let args = typing
                .getattr("get_args")
                .ok()?
                .call1((&annotation,))
                .ok()?;
            args.get_item(0).ok()
        })
        .filter(|item| {
            !item.is_none()
                && item
                    .getattr("__name__")
                    .and_then(|name| name.extract::<String>())
                    .map_or(true, |name| name != "ServerSentEvent")
        });
    stream_factory(
        py,
        mode,
        item_type.as_ref(),
        response_class.map(|class| class.bind(py)),
        dump_options.map(|options| options.bind(py)),
        status_code,
    )
    .map(Some)
}

/// Checks `responses=` as FastAPI does when a route is defined: every entry is a dict,
/// and its `model` is a type pydantic can build a field for.
fn check_additional_responses(py: Python<'_>, responses: Option<&Py<PyAny>>) -> PyResult<()> {
    let Some(responses) = responses else {
        return Ok(());
    };
    for (_, response) in responses.bind(py).cast::<PyDict>()?.iter() {
        let response = response
            .cast_into::<PyDict>()
            .map_err(|_| PyAssertionError::new_err("An additional response must be a dict"))?;
        if let Some(model) = response.get_item("model")?
            && model.is_truthy()?
        {
            response_type_adapter(&model)?;
        }
    }
    Ok(())
}

fn inferred_response_model(py: Python<'_>, func: &Bound<'_, PyAny>) -> Option<Py<PyAny>> {
    let typing = py.import("typing").ok()?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("include_extras", true).ok()?;
    let annotation = typing
        .getattr("get_type_hints")
        .ok()?
        .call((func,), Some(&kwargs))
        .ok()
        .and_then(|hints| hints.get_item("return").ok())
        .or_else(|| {
            func.getattr("__annotations__")
                .ok()?
                .get_item("return")
                .ok()
                .filter(|annotation| !annotation.is_instance_of::<PyString>())
        })?;
    if annotation.is_none() || annotation.is(&typing.getattr("Any").ok()?) {
        return None;
    }
    let builtins = py.import("builtins").ok()?;
    let none_type = builtins.getattr("type").ok()?.call1((py.None(),)).ok()?;
    if annotation.is(&none_type) {
        return None;
    }
    for name in UNVALIDATED_BUILTIN_RETURNS {
        if annotation.is(&builtins.getattr(name).ok()?) {
            return None;
        }
    }
    // like FastAPI, only a response class itself turns the model off: a union with one raises.
    if annotation.cast::<PyType>().is_ok_and(|class| {
        class.is_subclass_of::<PyResponse>().unwrap_or(false)
            || STARLETTE_RESPONSE
                .get(py)
                .is_ok_and(|base| class.is_subclass(base).unwrap_or(false))
    }) {
        return None;
    }
    let origin = typing
        .getattr("get_origin")
        .ok()?
        .call1((&annotation,))
        .ok()?;
    // like FastAPI, only a generator streams its items: another endpoint validates the iterable.
    if is_generator(func).ok()? && !origin.is_none() {
        let abc = py.import("collections.abc").ok()?;
        for name in [
            "Iterator",
            "AsyncIterator",
            "Generator",
            "AsyncGenerator",
            "Iterable",
            "AsyncIterable",
        ] {
            if origin.is(&abc.getattr(name).ok()?) {
                return None;
            }
        }
    }
    Some(annotation.unbind())
}

struct RouteAnalysis {
    needs_kwargs: bool,
    body_param_indices: SmallVec<[usize; 4]>,
    request_param_indices: SmallVec<[usize; 8]>,
    has_multiple_query_params: bool,
}

impl RouteAnalysis {
    fn new(metadata: &ParsedRouteMetadata) -> Self {
        let needs_kwargs = !metadata.body_param_names.is_empty()
            || !metadata.param_validators.is_empty()
            || !metadata.dependencies.is_empty()
            || !metadata.parsed_params.is_empty()
            || metadata.request_param.is_some()
            || metadata.response_param.is_some();

        let mut body_param_name_set = AHashSet::with_capacity(
            metadata.body_param_names.len() + metadata.param_validators.len(),
        );

        for p in &metadata.parsed_params {
            if matches!(p.source, ParameterSource::Body) {
                body_param_name_set.insert(p.name.clone());
            }
        }
        for v in &metadata.param_validators {
            body_param_name_set.insert(v.name.clone());
        }

        let mut body_param_indices: SmallVec<[usize; 4]> = SmallVec::new();
        let mut request_param_indices: SmallVec<[usize; 8]> = SmallVec::new();
        for (idx, param) in metadata.parsed_params.iter().enumerate() {
            if matches!(param.source, ParameterSource::Body)
                || body_param_name_set.contains(param.name.as_str())
            {
                body_param_indices.push(idx);
            } else {
                request_param_indices.push(idx);
            }
        }

        let has_multiple_query_params = metadata
            .parsed_params
            .iter()
            .filter(|p| matches!(p.source, ParameterSource::Query))
            .count()
            > 1;

        Self {
            needs_kwargs,
            body_param_indices,
            request_param_indices,
            has_multiple_query_params,
        }
    }
}

/// The values that a custom route class instance gives in place of the route options.
#[derive(Default)]
struct InstanceOverrides {
    summary: Option<String>,
    description: Option<String>,
    operation_id: Option<String>,
    openapi_extra: Option<OwnedValue>,
    include_in_schema: Option<bool>,
}

impl InstanceOverrides {
    fn read(py: Python<'_>, instance: &Bound<'_, PyAny>) -> Self {
        let text = |name: &str| {
            instance
                .getattr(name)
                .ok()
                .and_then(|v| v.extract::<String>().ok())
        };
        Self {
            summary: text("summary"),
            description: text("description"),
            operation_id: text("operation_id"),
            openapi_extra: instance
                .getattr("openapi_extra")
                .ok()
                .filter(|v| !v.is_none())
                .map(|v| py_any_to_json(py, &v)),
            include_in_schema: instance
                .getattr("include_in_schema")
                .ok()
                .and_then(|v| v.extract::<bool>().ok()),
        }
    }
}

/// The state of a route decorator: the route options and the settings of the router.
pub(super) struct RouteDecorator {
    pub(super) opts: RouteOptions,
    /// The methods of the route, in the declared order.
    pub(super) methods: DeclaredMethods,
    pub(super) path: String,
    pub(super) include_in_schema: bool,
    pub(super) default_response_class: Option<Py<PyAny>>,
    pub(super) route_class: Option<Py<PyAny>>,
    pub(super) unique_id_function: Option<Py<PyAny>>,
    pub(super) dependencies: Option<Py<PyAny>>,
    pub(super) routes: Arc<Mutex<Vec<RouteEntry>>>,
    pub(super) frozen: Arc<AtomicBool>,
}

/// The metadata of the endpoint for `path`, with the dependencies of `markers` first.
fn route_metadata(
    py: Python<'_>,
    func: &Bound<'_, PyAny>,
    path: &str,
    markers: &[Py<PyAny>],
) -> PyResult<ParsedRouteMetadata> {
    let mut metadata = parse_route_metadata(py, func, path)?;
    if !markers.is_empty() {
        let external = parse_external_dependencies(py, markers, &PathParams::new(path))?;
        metadata.dependencies = merge_dependencies(external, metadata.dependencies);
    }
    Ok(metadata)
}

/// The parts of a handler that come from the parameters of the endpoint, its dependencies and the path.
fn path_payload(
    metadata: ParsedRouteMetadata,
    body: BodyRules,
    path: &str,
) -> (PayloadSpec, Vec<PydanticValidator>) {
    let analysis = RouteAnalysis::new(&metadata);
    let payload = PayloadSpec {
        dependency_needs_request: false,
        all_deps_sync: true,
        sync_deps_run_python: false,
        dependency_needs_response: false,
        has_generators: false,
        has_async_dependencies: false,
        needs_kwargs: analysis.needs_kwargs,
        request_param: metadata.request_param,
        connection_param: metadata.connection_param,
        response_param: metadata.response_param,
        dependency_overrides: None,
        body_param_names: metadata.body_param_names,
        body_param_indices: analysis.body_param_indices,
        request_param_indices: analysis.request_param_indices,
        body,
        reads_body_fields: false,
        needs_body: false,
        override_cache: OverrideCache::new(PathParams::new(path)),
        dependencies: metadata.dependencies,
        parsed_params: metadata.parsed_params,
        has_multiple_query_params: analysis.has_multiple_query_params,
        path_param_names: extract_path_param_names(path)
            .iter()
            .map(|name| Arc::from(name.as_str()))
            .collect(),
    };
    (payload, metadata.param_validators)
}

/// The handler of a route that a router includes under a prefix with other path parameters.
/// like FastAPI, the endpoint and the dependencies of its router are analyzed again for the full path.
pub(crate) fn rebound_handler(
    py: Python<'_>,
    handler: &RouteHandler,
    path: &str,
    markers: &[Py<PyAny>],
) -> PyResult<RouteHandler> {
    let metadata = route_metadata(py, handler.execution.func.bind(py), path, markers)?;
    let mut rebound = handler.clone();
    (rebound.payload, rebound.validation.param_validators) =
        path_payload(metadata, handler.payload.body, path);
    rebound.payload.refresh_dependency_flags();
    rebound.assign_execution_mode();
    Ok(rebound)
}

impl RouteDecorator {
    /// Adds the route of the endpoint `func` to the router.
    /// Like FastAPI's `APIRoute`, the endpoint must be callable and the route needs a method;
    /// fastrapi keeps one entry for each method.
    pub(super) fn register(&self, py: Python<'_>, func: &Bound<'_, PyAny>) -> PyResult<()> {
        if !func.is_callable() {
            return Err(PyAssertionError::new_err("An endpoint must be a callable"));
        }
        let mut methods = methods_in(self.methods.bits());
        let Some(first) = methods.next() else {
            return Err(PyAssertionError::new_err(()));
        };
        let opts = &self.opts;
        // like FastAPI, the route copies the dependencies of the router when it is added.
        let markers = chained_markers(
            py,
            &[self.dependencies.as_ref(), self.opts.dependencies.as_ref()],
        )?;
        let metadata = route_metadata(py, func, &self.path, &markers)?;
        let security = security_requirements(py, &metadata.dependencies);
        let response_class = self.response_class(py);
        let explicit_response_class = response_class.is_some();
        let handler = self.handler(py, func, metadata, response_class)?;
        check_additional_responses(py, opts.responses.as_ref())?;

        let name = opts.name.clone().unwrap_or_else(|| func_name(func));
        let marker_list = PyList::new(py, &markers)?;
        let route_instance = self.route_instance(
            py,
            func,
            &name,
            handler.response.response_model.as_ref(),
            &marker_list,
        )?;
        let overrides = route_instance
            .as_ref()
            .map_or_default(|instance| InstanceOverrides::read(py, instance.bind(py)));

        ensure_unfrozen(&self.frozen)?;
        // The entry is built first: `endpoint_description` calls Python, which must not run under the lock.
        let entry = RouteEntry {
            method: first,
            methods: self.methods.clone(),
            path: self.path.clone(),
            name,
            explicit_response_class,
            route_object: Arc::new(Mutex::new(None)),
            generate_unique_id_function: opts
                .generate_unique_id_function
                .as_ref()
                .or(self.unique_id_function.as_ref())
                .map(|function| function.clone_ref(py)),
            handler: Arc::new(handler),
            route_instance,
            tags: opts.merged_tags.clone(),
            summary: overrides.summary.or_else(|| opts.summary.clone()),
            description: endpoint_description(
                py,
                overrides
                    .description
                    .as_deref()
                    .or(opts.description.as_deref()),
                func,
            ),
            response_description: opts.response_description.clone(),
            operation_id: overrides.operation_id.or_else(|| opts.operation_id.clone()),
            responses: opts
                .responses
                .as_ref()
                .map(|responses| responses.clone_ref(py)),
            openapi_extra: overrides
                .openapi_extra
                .or_else(|| opts.openapi_extra.clone()),
            dependency_markers: Some(marker_list.into_any().unbind()),
            include_callbacks: None,
            callback_routes: opts
                .callback_routes
                .as_ref()
                .map(|routes| routes.clone_ref(py)),
            deprecated: opts.resolved_deprecated,
            include_in_schema: overrides
                .include_in_schema
                .unwrap_or(opts.include_in_schema)
                && self.include_in_schema,
            security,
            host: None,
            starlette_route: None,
        };
        let others: Vec<RouteEntry> = methods
            .map(|method| RouteEntry {
                method,
                ..entry.clone()
            })
            .collect();
        self.routes.lock().extend(once(entry).chain(others));
        Ok(())
    }

    /// The response class of the route, else of the route class, else of the router.
    fn response_class(&self, py: Python<'_>) -> Option<Py<PyAny>> {
        self.opts
            .response_class
            .clone()
            .or_else(|| {
                self.route_class.as_ref().and_then(|rc| {
                    rc.bind(py)
                        .getattr("response_class")
                        .ok()
                        .filter(|c| !c.is_none())
                        .map(Bound::unbind)
                })
            })
            .or_else(|| {
                self.default_response_class
                    .as_ref()
                    .map(|class| class.clone_ref(py))
            })
    }

    /// The response model of the route: the `response_model` option, else the return annotation.
    fn response_model(
        &self,
        py: Python<'_>,
        func: &Bound<'_, PyAny>,
    ) -> PyResult<Option<Py<PyAny>>> {
        let opts = &self.opts;
        let response_model = opts
            .response_model
            .as_ref()
            .map(|model| model.clone_ref(py))
            .or_else(|| inferred_response_model(py, func));
        if let Some(status) = opts.default_status
            && !opts.bypass_serialization
            && response_model.is_some()
            && !body_allowed(status.as_u16())
        {
            return Err(PyAssertionError::new_err(format!(
                "Status code {} must not have a response body",
                status.as_u16()
            )));
        }
        Ok(response_model)
    }

    fn handler(
        &self,
        py: Python<'_>,
        func: &Bound<'_, PyAny>,
        metadata: ParsedRouteMetadata,
        response_class: Option<Py<PyAny>>,
    ) -> PyResult<RouteHandler> {
        let opts = &self.opts;
        let stream_factory = generator_stream_factory(
            py,
            func,
            response_class.as_ref(),
            opts.dump_options.as_ref(),
            opts.default_status.map(|status| status.as_u16()),
        )?;
        let response_type = response_class
            .as_ref()
            .map_or(metadata.response_type, |class| {
                response_class_type(py, class.bind(py))
            });
        let response_model = self.response_model(py, func)?;
        let serialization_hint = if opts.bypass_serialization {
            SerializationHint::Unknown
        } else if response_model.is_some() {
            SerializationHint::PydanticModel
        } else {
            metadata.serialization_hint
        };

        let execution_flags = (
            metadata.is_async,
            metadata.inline_async,
            metadata.is_fast_path,
        );
        let body = BodyRules {
            strict_content_type: opts.strict_content_type,
            ..BodyRules::default()
        };
        let (payload, param_validators) = path_payload(metadata, body, &self.path);
        let (is_async, inline_async, is_fast_path) = execution_flags;
        let mut handler = RouteHandler {
            execution: ExecutionPlan {
                func: func.clone().unbind(),
                call_layout: CallLayout::of(func).map(Arc::new),
                is_async,
                inline_async,
                is_fast_path,
                execution_mode: ExecutionMode::SyncNoArgs,
                cache_response: opts.cache_resp,
                rate_limit_per_second: opts.rate_limit,
                custom_handler: OnceLock::new(),
                operation_spans: false,
            },
            payload,
            validation: ValidationRules {
                param_validators,
                bypass_serialization: opts.bypass_serialization,
            },
            response: ResponseFormatter {
                response_type,
                serialization_hint,
                default_status: opts.default_status,
                response_model,
                response_class,
                dump_options: opts.dump_options.clone(),
                response_adapter: Arc::new(PyOnceLock::new()),
                stream_factory,
            },
        };
        handler.payload.refresh_dependency_flags();
        handler.assign_execution_mode();
        prepare_response_model(py, &handler.response)?;
        Ok(handler)
    }

    /// The instance of the custom route class of the router, with the route options as attributes.
    /// The object of a custom `route_class`, made as FastAPI's `add_api_route` makes it: every
    /// option is a keyword argument, so a subclass `__init__` can read and change them.
    fn route_instance(
        &self,
        py: Python<'_>,
        func: &Bound<'_, PyAny>,
        name: &str,
        response_model: Option<&Py<PyAny>>,
        markers: &Bound<'_, PyList>,
    ) -> PyResult<Option<Py<PyAny>>> {
        let Some(class) = &self.route_class else {
            return Ok(None);
        };
        let opts = &self.opts;
        let dump = opts.dump_options.as_ref().map(|options| options.bind(py));
        let dump_item = |key: &str| -> PyResult<Option<Bound<'_, PyAny>>> {
            dump.map_or(Ok(None), |options| options.get_item(key))
        };
        let dump_flag = |key: &str| -> PyResult<bool> {
            Ok(dump_item(key)?.is_some_and(|value| value.is_truthy().unwrap_or(false)))
        };
        let methods = PyList::new(py, self.methods.iter().map(|method| method.to_string()))?;
        let kwargs = PyDict::new(py);
        kwargs.set_item("endpoint", func)?;
        kwargs.set_item("response_model", response_model)?;
        kwargs.set_item("status_code", opts.default_status.map(|s| s.as_u16()))?;
        kwargs.set_item("tags", PyList::new(py, &opts.merged_tags)?)?;
        kwargs.set_item("dependencies", markers)?;
        kwargs.set_item("summary", opts.summary.as_deref())?;
        kwargs.set_item("description", opts.description.as_deref())?;
        kwargs.set_item(
            "response_description",
            opts.response_description
                .as_deref()
                .unwrap_or("Successful Response"),
        )?;
        kwargs.set_item("responses", opts.responses.as_ref())?;
        kwargs.set_item("deprecated", opts.resolved_deprecated)?;
        kwargs.set_item("methods", methods)?;
        kwargs.set_item("operation_id", opts.operation_id.as_deref())?;
        kwargs.set_item("response_model_include", dump_item("include")?)?;
        kwargs.set_item("response_model_exclude", dump_item("exclude")?)?;
        kwargs.set_item("response_model_by_alias", dump_flag("by_alias")?)?;
        kwargs.set_item("response_model_exclude_unset", dump_flag("exclude_unset")?)?;
        kwargs.set_item(
            "response_model_exclude_defaults",
            dump_flag("exclude_defaults")?,
        )?;
        kwargs.set_item("response_model_exclude_none", dump_flag("exclude_none")?)?;
        kwargs.set_item(
            "include_in_schema",
            opts.include_in_schema && self.include_in_schema,
        )?;
        kwargs.set_item("response_class", opts.response_class.as_ref())?;
        kwargs.set_item("name", name)?;
        kwargs.set_item("dependency_overrides_provider", py.None())?;
        kwargs.set_item("callbacks", opts.callback_routes.as_ref())?;
        kwargs.set_item(
            "openapi_extra",
            opts.openapi_extra
                .as_ref()
                .map(|value| json_to_py_object(py, value)),
        )?;
        kwargs.set_item(
            "generate_unique_id_function",
            opts.generate_unique_id_function
                .as_ref()
                .or(self.unique_id_function.as_ref()),
        )?;
        kwargs.set_item("strict_content_type", opts.strict_content_type)?;
        let instance = class.bind(py).call((self.path.as_str(),), Some(&kwargs))?;
        Ok(Some(instance.unbind()))
    }
}

/// How a route renders plain return values with `class` as its `response_class`.
pub(crate) fn response_class_type(py: Python<'_>, class: &Bound<'_, PyAny>) -> ResponseType {
    match get_response_type_from_class(py, class) {
        ResponseType::Auto => ResponseType::Custom,
        builtin => builtin,
    }
}
