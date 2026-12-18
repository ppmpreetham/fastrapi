//! Data types that describe a route after the analysis.
//! These types hold the execution plan, the payload, and the validators of a route, and the route entries for HTTP and WebSocket routes.
//! A route handler also reads the request data of its endpoint.

use crate::annotations::{ConnectionKind, connection_kind};
use crate::dependencies::{
    DependencyNode, InjectionType, OverrideCache, dependency_body_fields, is_response_annotation,
};
use crate::params::{self, ParsedParameter, PydanticValidator, embeds_body_fields};
use crate::request_data::{Errors, Rejection, apply_body, received_body, request_param_value};
use fastrapi_core::body::{BodyPayload, BodyRules};
use fastrapi_core::method::{DeclaredMethods, HttpMethod};
use fastrapi_core::security::RouteSecurityRequirement;
use fastrapi_http::request::input::RequestInput;
use fastrapi_http::request::py_request::{ReadBody, create_py_request};
use fastrapi_http::response::classes::PyResponse;
use fastrapi_http::response::model::ResponseFormatter;
use fastrapi_pyutil::call::{ArgName, CallArgs, CallLayout};
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyString};
use smallvec::SmallVec;
use std::num::NonZeroU32;
use std::sync::{Arc, OnceLock};

#[expect(
    clippy::struct_excessive_bools,
    reason = "Execution plan tracks independent dispatch characteristics"
)]
#[derive(Clone)]
pub struct ExecutionPlan {
    pub func: Py<PyAny>,
    pub call_layout: Option<Arc<CallLayout>>,
    pub is_async: bool,
    pub inline_async: bool,
    pub is_fast_path: bool,
    pub execution_mode: ExecutionMode,
    pub cache_response: bool,
    pub rate_limit_per_second: Option<NonZeroU32>,
    pub custom_handler: OnceLock<Py<PyAny>>,
    /// Records FastAPI's telemetry operation spans, which only telemetry apps turn on.
    pub operation_spans: bool,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "Payload spec tracks multiple boolean dispatch and dependency characteristics"
)]
#[derive(Clone)]
pub struct PayloadSpec {
    pub dependency_needs_request: bool,
    pub all_deps_sync: bool,
    /// whether a sync dependency runs Python code, so an async route runs its sync dependencies off the scheduler.
    pub sync_deps_run_python: bool,
    pub needs_kwargs: bool,
    pub dependency_needs_response: bool,
    pub has_generators: bool,
    pub has_async_dependencies: bool,
    pub request_param: Option<ArgName>,
    /// an `HTTPConnection` parameter next to `request_param`: it gets the same request.
    pub connection_param: Option<ArgName>,
    pub response_param: Option<ArgName>,
    pub dependency_overrides: Option<Py<PyAny>>,
    pub body_param_names: Vec<Py<PyString>>,
    pub body_param_indices: SmallVec<[usize; 4]>,
    pub body: BodyRules,
    /// whether the endpoint or a dependency declares a body field, so FastAPI reads the body for it.
    pub reads_body_fields: bool,
    pub request_param_indices: SmallVec<[usize; 8]>,
    pub needs_body: bool,
    pub override_cache: OverrideCache,
    pub dependencies: Vec<DependencyNode>,
    pub parsed_params: Vec<ParsedParameter>,
    pub has_multiple_query_params: bool,
    pub path_param_names: Vec<Arc<str>>,
}

impl PayloadSpec {
    pub fn refresh_dependency_flags(&mut self) {
        let deps = &self.dependencies;
        self.dependency_needs_request = deps.iter().any(|node| node.needs_request_object);
        self.dependency_needs_response = deps.iter().any(|node| {
            node.injection_plan
                .iter()
                .any(|(_, injection)| matches!(injection, InjectionType::Response))
        });
        self.has_generators = deps
            .iter()
            .any(|node| node.is_generator || node.is_async_generator);
        self.has_async_dependencies = deps
            .iter()
            .any(|node| node.is_async || node.is_async_generator);
        self.all_deps_sync = deps.iter().all(DependencyNode::is_sync_callable);
        self.sync_deps_run_python = deps
            .iter()
            .any(|node| node.is_sync_callable() && node.runs_python);
        self.refresh_body_rules();
    }

    /// Whether the endpoint or a dependency of the route gets a Python `Request`.
    #[must_use]
    pub const fn makes_request(&self) -> bool {
        self.request_param.is_some() || self.dependency_needs_request
    }

    /// The body that the server read, as the `Request` gets it. FastAPI reads the body itself only for body fields.
    #[must_use]
    pub fn request_body(&self, payload: Option<&BodyPayload>) -> Option<ReadBody> {
        let raw = payload?.raw().clone();
        Some(if self.reads_body_fields {
            ReadBody::Fields(raw)
        } else {
            ReadBody::Ahead(raw)
        })
    }

    /// The body fields of the endpoint, then those of its dependencies, as FastAPI's `_get_flat_body_params`.
    #[must_use]
    pub fn flat_body_params(&self) -> Vec<&ParsedParameter> {
        self.body_param_indices
            .iter()
            .map(|&index| &self.parsed_params[index])
            .chain(dependency_body_fields(&self.dependencies))
            .collect()
    }

    /// Sets the body rules from all the body fields of the route, as FastAPI does when it adds the route.
    fn refresh_body_rules(&mut self) {
        let fields = self.flat_body_params();
        let embed = embeds_body_fields(&fields);
        let form = fields.iter().any(|field| field.is_form);
        let reads_body_fields = !fields.is_empty();
        self.body.embed = embed;
        self.body.form = form;
        self.reads_body_fields = reads_body_fields;
    }
}

#[derive(Clone)]
pub struct ValidationRules {
    pub param_validators: Vec<PydanticValidator>,
    pub bypass_serialization: bool,
}

#[derive(Clone)]
pub struct RouteHandler {
    pub execution: ExecutionPlan,
    pub payload: PayloadSpec,
    pub validation: ValidationRules,
    pub response: ResponseFormatter,
}

/// A plain Starlette route that `add_route` adds. Like FastAPI, its route object is a
/// Starlette `Route` with the endpoint the user gave, not an `APIRoute`.
#[derive(Clone)]
pub struct StarletteRoute {
    pub endpoint: Py<PyAny>,
    pub include_in_schema: bool,
}

#[derive(Clone)]
pub struct RouteEntry {
    pub method: HttpMethod,
    /// The methods of the declaration this entry comes from, in the declared order.
    /// fastrapi keeps one entry for each method, and the entries of one declaration share
    /// one `route_object`, as FastAPI makes one `APIRoute` for them.
    pub methods: DeclaredMethods,
    pub path: String,
    pub name: String,
    pub generate_unique_id_function: Option<Py<PyAny>>,
    pub explicit_response_class: bool,
    pub route_object: Arc<parking_lot::Mutex<Option<Py<PyAny>>>>,
    pub handler: Arc<RouteHandler>,
    pub route_instance: Option<Py<PyAny>>,
    pub tags: Vec<String>,
    pub summary: Option<String>,
    pub description: Option<String>,
    pub response_description: Option<String>,
    pub operation_id: Option<String>,
    pub openapi_extra: Option<simd_json::OwnedValue>,
    pub responses: Option<Py<PyAny>>,
    /// The callback routes of the route declaration: the route object shows them.
    pub callback_routes: Option<Py<PyAny>>,
    /// The callback routes of the includes above the route. The documentation puts them
    /// before `callback_routes`, as FastAPI joins them when it includes a router.
    pub include_callbacks: Option<Py<PyAny>>,
    pub dependency_markers: Option<Py<PyAny>>,
    pub deprecated: Option<bool>,
    pub include_in_schema: bool,
    pub security: Vec<RouteSecurityRequirement>,
    pub host: Option<String>,
    /// Set for a route that `add_route` adds: see [`StarletteRoute`].
    pub starlette_route: Option<StarletteRoute>,
}

/// The `methods` list that the route object of a declaration gets, in the declared order.
pub fn method_names<'py>(
    py: Python<'py>,
    methods: &DeclaredMethods,
) -> PyResult<Bound<'py, PyList>> {
    PyList::new(
        py,
        methods
            .iter()
            .map(|method| PyString::new(py, method.as_ref())),
    )
}

/// The callback routes of `base` and then the ones of `extra`, as FastAPI joins them.
pub fn merge_callbacks(
    py: Python<'_>,
    base: Option<&Py<PyAny>>,
    extra: Option<&Py<PyAny>>,
) -> PyResult<Option<Py<PyAny>>> {
    match (base, extra) {
        (None, None) => Ok(None),
        (Some(only), None) | (None, Some(only)) => Ok(Some(only.clone_ref(py))),
        (Some(base), Some(extra)) => {
            let merged = PyList::empty(py);
            for callback in base.bind(py).try_iter()?.chain(extra.bind(py).try_iter()?) {
                merged.append(callback?)?;
            }
            Ok(Some(merged.into_any().unbind()))
        }
    }
}

/// The parameters of a WebSocket endpoint that FastAPI fills with an injected value.
/// like FastAPI, the last parameter of each kind gets the value.
#[derive(Clone, Default)]
pub struct WebSocketInjections {
    /// an `HTTPConnection` parameter: it gets the WebSocket.
    pub connection: Option<Py<PyString>>,
    /// a `Response` parameter: it gets a new response that is not used.
    pub response: Option<Py<PyString>>,
}

impl WebSocketInjections {
    /// Keeps `name` when its annotation is an injected type. A `Request` parameter is
    /// kept out of the parameters too: like FastAPI, it registers but gets no value.
    pub(crate) fn take(&mut self, py: Python<'_>, name: &str, param: &Bound<'_, PyAny>) -> bool {
        let Some(annotation) = param
            .getattr(intern!(py, "annotation"))
            .ok()
            .filter(|annotation| !params::is_inspect_empty(py, annotation))
        else {
            return false;
        };
        let slot = match connection_kind(py, &annotation) {
            Some(ConnectionKind::HttpConnection) => &mut self.connection,
            Some(ConnectionKind::Request) => return true,
            None if is_response_annotation(py, &annotation) => &mut self.response,
            Some(ConnectionKind::WebSocket) | None => return false,
        };
        *slot = Some(PyString::new(py, name).unbind());
        true
    }

    /// Sets the injected values in the keyword arguments of the endpoint.
    pub fn fill(&self, kwargs: &Bound<'_, PyDict>, websocket: &Bound<'_, PyAny>) -> PyResult<()> {
        let py = kwargs.py();
        if let Some(name) = &self.connection {
            kwargs.set_item(name.bind(py), websocket)?;
        }
        if let Some(name) = &self.response {
            kwargs.set_item(name.bind(py), py.get_type::<PyResponse>().call0()?)?;
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct WebSocketEntry {
    pub path: String,
    pub name: String,
    pub handler: Py<PyAny>,
    pub websocket_arg: Option<Py<PyString>>,
    pub injected: WebSocketInjections,
    pub params: Vec<ParsedParameter>,
    pub deps: SmallVec<[DependencyNode; 4]>,
    /// the `Depends` markers of the router and of the route, for the analysis under a router prefix.
    pub dependency_markers: Vec<Py<PyAny>>,
    pub dependency_overrides: Option<Py<PyAny>>,
    pub host: Option<String>,
    pub route_class: WebSocketRouteClass,
}

/// The class of the route object of a WebSocket route, as FastAPI makes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebSocketRouteClass {
    /// FastAPI's `APIWebSocketRoute`, for `websocket` and `add_api_websocket_route`.
    Api,
    /// Starlette's `WebSocketRoute`, for `websocket_route` and `add_websocket_route`.
    Starlette,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutionMode {
    SyncNoArgs,
    AsyncNoArgs,
    SyncNoDeps,
    SyncDepsNoReq,
    SyncDepsReq,
    AsyncNoDeps,
    AsyncSyncDepsNoReq,
    AsyncSyncDepsReq,
    AsyncAsyncDepsNoReq,
    AsyncAsyncDepsReq,
    Managed,
}

impl RouteHandler {
    /// Sets the keyword arguments of the endpoint from the request: the `Request` parameter, the
    /// path, query, header, and cookie parameters, and the body fields. When a value is not valid,
    /// it rejects the request with all the validation errors.
    pub fn apply_request_data(
        &self,
        py: Python<'_>,
        request_input: &RequestInput<'_>,
        payload: Option<&BodyPayload>,
        kwargs: &mut CallArgs,
    ) -> Result<(), Rejection> {
        let spec = &self.payload;
        if spec.has_multiple_query_params {
            request_input.get_all_query_params();
        }

        if let Some(name) = spec.request_param {
            let request = create_py_request(py, request_input, spec.request_body(payload))?;
            if let Some(connection) = spec.connection_param {
                kwargs.set(py, connection, request.bind(py))?;
            }
            kwargs.set(py, name, request)?;
        }

        let mut errors = Errors::new(py);
        for &index in &spec.request_param_indices {
            let param = &spec.parsed_params[index];
            if let Some(value) = request_param_value(py, param, request_input, &mut errors)? {
                kwargs.set(py, param.name_py, value)?;
            }
        }

        let body_params: SmallVec<[&ParsedParameter; 4]> = spec
            .body_param_indices
            .iter()
            .map(|&index| &spec.parsed_params[index])
            .collect();
        if !body_params.is_empty() {
            apply_body(
                py,
                &body_params,
                spec.body,
                &self.validation.param_validators,
                payload,
                request_input.headers,
                kwargs,
                &mut errors,
            )?;
        }
        if errors.is_empty() {
            return Ok(());
        }
        let body = || received_body(py, spec.body, payload, request_input.headers);
        if spec.dependencies.is_empty() && !self.execution.operation_spans {
            Err(errors.reject(request_input, body))
        } else {
            Err(Rejection::Python(errors.into_error(body)))
        }
    }

    pub const fn assign_execution_mode(&mut self) {
        self.payload.needs_body = self.payload.reads_body_fields || self.payload.makes_request();
        let payload = &self.payload;
        if payload.response_param.is_some()
            || payload.dependency_needs_response
            || payload.has_generators
            || (payload.has_async_dependencies && !self.execution.is_async)
        {
            self.execution.execution_mode = ExecutionMode::Managed;
            return;
        }

        let is_async = self.execution.is_async;
        let deps_empty = self.payload.dependencies.is_empty();
        let all_sync = self.payload.all_deps_sync;
        let needs_req = self.payload.dependency_needs_request;
        let needs_kwargs =
            self.payload.needs_kwargs || self.payload.response_param.is_some() || !deps_empty;

        self.execution.execution_mode =
            match (needs_kwargs, is_async, deps_empty, all_sync, needs_req) {
                (false, false, _, _, _) => ExecutionMode::SyncNoArgs,
                (false, true, _, _, _) => ExecutionMode::AsyncNoArgs,

                (true, false, true, _, _) => ExecutionMode::SyncNoDeps,
                (true, false, false, _, false) => ExecutionMode::SyncDepsNoReq,
                (true, false, false, _, true) => ExecutionMode::SyncDepsReq,

                (true, true, true, _, _) => ExecutionMode::AsyncNoDeps,
                (true, true, false, true, false) => ExecutionMode::AsyncSyncDepsNoReq,
                (true, true, false, true, true) => ExecutionMode::AsyncSyncDepsReq,
                (true, true, false, false, false) => ExecutionMode::AsyncAsyncDepsNoReq,
                (true, true, false, false, true) => ExecutionMode::AsyncAsyncDepsReq,
            };
    }
}
