//! The flattening of a tree of `APIRouter` objects into one list of routes.
//! It applies the prefixes and the dependencies of the parent routers to each route.

use super::init::{merge_tags, rebound_handler, security_requirements, websocket_plan};
use super::router::SubRouterMount;
use super::router::collect_router_routes;
use crate::ffi::decorators::PyAPIRouter;
use crate::ffi::openapi::add_route_objects;
use fastrapi_core::path::{extract_path_param_names, join_path};
use fastrapi_core::security::RouteSecurityRequirement;
use fastrapi_http::response::model::ResponseType;
use fastrapi_openapi::document::deep_merge_json;
use fastrapi_openapi::paths::parse_callbacks_to_json;
use fastrapi_routing::analysis::get_response_type_from_class;
use fastrapi_routing::dependencies::{
    DependencyNode, collect_dependency_markers, listed_dependency_markers, merge_dependencies,
    parse_external_dependencies,
};
use fastrapi_routing::route::{RouteEntry, RouteHandler, WebSocketEntry};
use pyo3::Py;
use pyo3::exceptions::PyRuntimeError;
use pyo3::prelude::*;
use pyo3::types::PyDict;
use simd_json::OwnedValue as JsonValue;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::mem::take;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub(crate) fn ensure_unfrozen(frozen: &AtomicBool) -> PyResult<()> {
    if frozen.load(Ordering::Acquire) {
        return Err(PyRuntimeError::new_err(
            "Cannot modify router after it has been frozen",
        ));
    }
    Ok(())
}

fn merge_responses(py: Python<'_>, layers: &[Option<&Py<PyAny>>]) -> Option<Py<PyAny>> {
    let dicts: Vec<Bound<'_, PyDict>> = layers
        .iter()
        .flatten()
        .filter_map(|layer| layer.bind(py).cast::<PyDict>().ok().cloned())
        .filter(|dict| !dict.is_empty())
        .collect();
    match dicts.as_slice() {
        [] => None,
        [single] => Some(single.clone().into_any().unbind()),
        _ => {
            let merged = PyDict::new(py);
            for dict in &dicts {
                merged.update(dict.as_mapping()).ok()?;
            }
            Some(merged.into_any().unbind())
        }
    }
}

/// Fills each `{name:kind}` of `template` with the value that Starlette's convertor for `kind` renders.
fn fill_path(py: Python<'_>, template: &str, params: &Bound<'_, PyDict>) -> PyResult<String> {
    let convertors = py
        .import("starlette.convertors")?
        .getattr("CONVERTOR_TYPES")?;
    let mut filled = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        let Some(len) = rest[start..].find('}') else {
            break;
        };
        filled.push_str(&rest[..start]);
        let inner = &rest[start + 1..start + len];
        let (key, kind) = inner.split_once(':').unwrap_or((inner, "str"));
        if let Some(value) = params.get_item(key)? {
            let convertor = convertors.get_item(kind)?;
            filled.push_str(
                &convertor
                    .call_method1("to_string", (value,))?
                    .extract::<String>()?,
            );
        }
        rest = &rest[start + len + 1..];
    }
    filled.push_str(rest);
    Ok(filled)
}

/// Visits `root` and each router it includes, with the full path prefix of each router.
/// The walk stops at the first value that `visit` returns.
pub(crate) fn walk_routers<T>(
    py: Python<'_>,
    root: &PyAPIRouter,
    mut visit: impl FnMut(&PyAPIRouter, &str) -> PyResult<Option<T>>,
) -> PyResult<Option<T>> {
    let mut stack = vec![(root.clone(), String::new())];
    while let Some((router, prefix)) = stack.pop() {
        let full_prefix = join_path(&prefix, &router.prefix);
        if let Some(found) = visit(&router, &full_prefix)? {
            return Ok(Some(found));
        }
        for sub in router.sub_routers.lock().iter() {
            stack.push((
                sub.router.bind(py).borrow().clone(),
                join_path(&full_prefix, &sub.prefix),
            ));
        }
    }
    Ok(None)
}

/// The URL of the route of `router` that has this name and exactly these path parameters.
fn named_url_path(
    router: &PyAPIRouter,
    full_prefix: &str,
    name: &str,
    params: &HashMap<String, String>,
    path_params: &Bound<'_, PyDict>,
) -> PyResult<Option<Py<PyAny>>> {
    let py = path_params.py();
    let mut candidates: Vec<(String, &str)> = router
        .route_entries
        .lock()
        .iter()
        .filter(|entry| entry.name == name)
        .map(|entry| (entry.path.clone(), "http"))
        .collect();
    candidates.extend(
        router
            .websocket_entries
            .lock()
            .iter()
            .filter(|entry| entry.name == name)
            .map(|entry| (entry.path.clone(), "websocket")),
    );
    for (path, protocol) in candidates {
        let template = join_path(full_prefix, &path);
        let expected = extract_path_param_names(&template);
        if expected.len() == params.len() && expected.iter().all(|param| params.contains_key(param))
        {
            let url_path = py
                .import("starlette.datastructures")?
                .getattr("URLPath")?
                .call1((fill_path(py, &template, path_params)?, protocol))?;
            return Ok(Some(url_path.unbind()));
        }
    }
    Ok(None)
}

impl PyAPIRouter {
    pub(crate) fn url_path_for_name(
        &self,
        py: Python<'_>,
        name: &str,
        path_params: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let path_params = path_params.cloned().unwrap_or_else(|| PyDict::new(py));
        let mut params = HashMap::new();
        for (key, value) in path_params.iter() {
            params.insert(key.extract::<String>()?, value.str()?.to_string());
        }
        let found = walk_routers(py, self, |router, full_prefix| {
            named_url_path(router, full_prefix, name, &params, &path_params)
        })?;
        if let Some(url_path) = found {
            return Ok(url_path);
        }
        let no_match = py.import("starlette.routing")?.getattr("NoMatchFound")?;
        let params_dict = PyDict::new(py);
        for (key, value) in &params {
            params_dict.set_item(key, value)?;
        }
        Err(PyErr::from_value(no_match.call1((name, params_dict))?))
    }

    /// A number that changes when routes are added anywhere in the tree, like FastAPI's
    /// `_get_routes_version`: the cached OpenAPI document is made again when it changes.
    pub(crate) fn routes_version(&self, py: Python<'_>) -> PyResult<usize> {
        let mut version = 0;
        walk_routers(py, self, |router, _| {
            version += router.route_entries.lock().len()
                + router.websocket_entries.lock().len()
                + router.sub_routers.lock().len()
                + router.mounts.lock().len()
                + router.low_priority_routes.bind(py).len();
            Ok(None::<()>)
        })?;
        Ok(version)
    }

    pub fn mark_frozen(&self) {
        self.frozen.store(true, Ordering::Release);
    }

    pub(crate) fn ensure_mutable(&self) -> PyResult<()> {
        ensure_unfrozen(&self.frozen)
    }

    pub fn freeze(&self, py: Python<'_>) -> PyResult<()> {
        if self.frozen.load(Ordering::Acquire) && self.cached_flat.lock().is_some() {
            return Ok(());
        }
        let flat = Arc::new(flatten_router(py, self, true)?);
        *self.cached_flat.lock() = Some(flat);
        self.mark_frozen();
        Ok(())
    }

    pub fn flatten(&self, py: Python<'_>) -> PyResult<Arc<(Vec<RouteEntry>, Vec<WebSocketEntry>)>> {
        if !self.frozen.load(Ordering::Acquire) {
            return flatten_router(py, self, false).map(Arc::new);
        }
        if let Some(cached) = self.cached_flat.lock().as_ref() {
            return Ok(cached.clone());
        }
        let flat = Arc::new(flatten_router(py, self, false)?);
        *self.cached_flat.lock() = Some(flat.clone());
        Ok(flat)
    }

    /// The routes in `_low_priority_routes`, as entries of this router.
    fn low_priority_entries(&self, py: Python<'_>) -> PyResult<Vec<RouteEntry>> {
        let routes = self.low_priority_routes.bind(py);
        if routes.is_empty() {
            return Ok(Vec::new());
        }
        let router = Self::default();
        add_route_objects(py, &router, routes.as_any())?;
        Ok(take(&mut *router.route_entries.lock()))
    }

    pub fn snapshot(&self, py: Python<'_>) -> PyResult<(Vec<RouteEntry>, Vec<WebSocketEntry>)> {
        flatten_router(py, self, false)
    }
}

type ChainDependencies = Vec<Py<PyAny>>;
type ChainCache = HashMap<Vec<String>, Vec<DependencyNode>>;

/// A router on the walk of the tree, with the settings that its parent routers give.
#[must_use]
struct Level {
    router: PyAPIRouter,
    prefix: String,
    tags: Vec<String>,
    dependencies: ChainDependencies,
    unique_id: Option<Py<PyAny>>,
    responses: Option<Py<PyAny>>,
    callbacks: Option<JsonValue>,
    include_in_schema: bool,
    deprecated: bool,
    response_class: Option<Py<PyAny>>,
    strict_content_type: Option<bool>,
}

impl Level {
    fn root(router: &PyAPIRouter) -> Self {
        Self {
            router: router.clone(),
            prefix: String::new(),
            tags: Vec::new(),
            dependencies: ChainDependencies::new(),
            unique_id: None,
            responses: None,
            callbacks: None,
            include_in_schema: true,
            deprecated: false,
            response_class: None,
            strict_content_type: None,
        }
    }
}

/// A level together with the settings of its own router.
struct Scope<'a> {
    level: &'a Level,
    full_prefix: String,
    tags: Vec<String>,
    responses: Option<Py<PyAny>>,
    strict_content_type: Option<bool>,
    chain_security: Vec<RouteSecurityRequirement>,
}

impl<'a> Scope<'a> {
    fn enter(
        py: Python<'_>,
        level: &'a mut Level,
        freeze: bool,
        chain_cache: &mut ChainCache,
    ) -> PyResult<Self> {
        let responses = merge_responses(
            py,
            &[level.responses.as_ref(), level.router.responses.as_ref()],
        );
        if freeze {
            level.router.mark_frozen();
        }
        let tags = merge_tags(take(&mut level.tags), &level.router.tags);
        let level = &*level;
        // the routes and the includes of the router copied its dependencies at registration.
        let chain_security = if level.dependencies.is_empty() {
            Vec::new()
        } else {
            security_requirements(
                py,
                chain_nodes(py, &level.dependencies, Vec::new(), chain_cache)?,
            )
        };
        Ok(Self {
            level,
            full_prefix: join_path(&level.prefix, &level.router.prefix),
            tags,
            responses,
            strict_content_type: level
                .router
                .strict_content_type
                .or(level.strict_content_type),
            chain_security,
        })
    }

    /// A route of the router, with the settings of the parent routers applied.
    fn route(
        &self,
        py: Python<'_>,
        mut entry: RouteEntry,
        chain_cache: &mut ChainCache,
    ) -> PyResult<RouteEntry> {
        let level = self.level;
        entry.tags = merge_tags(self.tags.clone(), entry.tags);
        entry.path = join_path(&self.full_prefix, &entry.path);
        entry.handler = handler_for_path(py, &entry)?;
        entry.responses = merge_responses(py, &[self.responses.as_ref(), entry.responses.as_ref()]);
        if entry.generate_unique_id_function.is_none() {
            entry.generate_unique_id_function = level
                .unique_id
                .as_ref()
                .map(|function| function.clone_ref(py));
        }
        entry.include_in_schema &= level.include_in_schema;
        if level.deprecated {
            entry.deprecated = Some(true);
        }
        entry.callbacks = merge_callbacks(level.callbacks.as_ref(), entry.callbacks.as_ref());
        if !entry.explicit_response_class
            && let Some(class) = &level.response_class
        {
            entry.handler = with_response_class(py, &entry.handler, class);
            entry.explicit_response_class = true;
        }

        if entry.handler.payload.body.strict_content_type.is_none()
            && let Some(strict) = self.strict_content_type
        {
            entry.handler = with_strict_content_type(&entry.handler, strict);
        }

        if !level.dependencies.is_empty() {
            entry.handler =
                prepend_chain_dependencies(py, &entry.handler, &level.dependencies, chain_cache)?;
            let mut security = self.chain_security.clone();
            security.append(&mut entry.security);
            entry.security = security;
        }
        Ok(entry)
    }

    /// A WebSocket route of the router, with the prefix and the dependencies of the parent routers.
    /// like FastAPI, a prefix that changes the path parameters makes the route analyze its endpoint again.
    fn websocket(
        &self,
        py: Python<'_>,
        mut ws: WebSocketEntry,
        chain_cache: &mut ChainCache,
    ) -> PyResult<WebSocketEntry> {
        let local_names = extract_path_param_names(&ws.path);
        ws.path = join_path(&self.full_prefix, &ws.path);
        let names = extract_path_param_names(&ws.path);
        if names != local_names {
            let (deps, signature) =
                websocket_plan(py, ws.handler.bind(py), &ws.path, &ws.dependency_markers)?;
            ws.deps = deps;
            ws.websocket_arg = signature.websocket_arg;
            ws.injected = signature.injected;
            ws.params = signature.params;
        }
        if !self.level.dependencies.is_empty() {
            let chain = chain_nodes(py, &self.level.dependencies, names, chain_cache)?;
            ws.deps = merge_dependencies(chain.to_vec(), ws.deps.into_vec()).into();
        }
        Ok(ws)
    }

    /// The level of a router that the router of this level includes.
    fn child(&self, py: Python<'_>, sub: SubRouterMount) -> PyResult<Level> {
        let level = self.level;
        let router = &level.router;
        let sub_router = sub.router.bind(py).borrow().clone();

        let mut sub_deps = level.dependencies.clone();
        sub_deps.extend(sub.dependencies.iter().map(|marker| marker.clone_ref(py)));

        let sub_callbacks = sub
            .callbacks
            .as_ref()
            .map(|callbacks| parse_callbacks_to_json(py, callbacks.bind(py), collect_router_routes))
            .transpose()?
            .flatten();
        Ok(Level {
            router: sub_router,
            prefix: join_path(&self.full_prefix, &sub.prefix),
            tags: merge_tags(self.tags.clone(), sub.tags),
            dependencies: sub_deps,
            unique_id: sub
                .generate_unique_id_function
                .as_ref()
                .or(router.generate_unique_id_function.as_ref())
                .or(level.unique_id.as_ref())
                .map(|function| function.clone_ref(py)),
            responses: merge_responses(py, &[self.responses.as_ref(), sub.responses.as_ref()]),
            callbacks: merge_callbacks(level.callbacks.as_ref(), sub_callbacks.as_ref()),
            include_in_schema: level.include_in_schema
                && router.include_in_schema
                && sub.include_in_schema,
            deprecated: level.deprecated
                || sub.deprecated == Some(true)
                || router.deprecated == Some(true),
            response_class: sub
                .default_response_class
                .as_ref()
                .or(router.default_response_class.as_ref())
                .or(level.response_class.as_ref())
                .map(|class| class.clone_ref(py)),
            strict_content_type: self.strict_content_type,
        })
    }
}

fn with_strict_content_type(handler: &Arc<RouteHandler>, strict: bool) -> Arc<RouteHandler> {
    let mut updated = (**handler).clone();
    updated.payload.body.strict_content_type = Some(strict);
    Arc::new(updated)
}

/// How a route renders plain return values with `class` as its `response_class`.
pub(crate) fn response_class_type(py: Python<'_>, class: &Bound<'_, PyAny>) -> ResponseType {
    match get_response_type_from_class(py, class) {
        ResponseType::Auto => ResponseType::Custom,
        builtin => builtin,
    }
}

fn with_response_class(
    py: Python<'_>,
    handler: &Arc<RouteHandler>,
    class: &Py<PyAny>,
) -> Arc<RouteHandler> {
    let mut updated = (**handler).clone();
    updated.response.response_type = response_class_type(py, class.bind(py));
    updated.response.response_class = Some(class.clone_ref(py));
    Arc::new(updated)
}

fn merge_callbacks(base: Option<&JsonValue>, extra: Option<&JsonValue>) -> Option<JsonValue> {
    match (base, extra) {
        (None, None) => None,
        (Some(only), None) | (None, Some(only)) => Some(only.clone()),
        (Some(base), Some(extra)) => {
            let mut merged = base.clone();
            deep_merge_json(&mut merged, extra.clone());
            Some(merged)
        }
    }
}

/// The markers of several dependency lists in order, read now: FastAPI copies them at registration.
pub(crate) fn chained_markers(
    py: Python<'_>,
    layers: &[Option<&Py<PyAny>>],
) -> PyResult<Vec<Py<PyAny>>> {
    let lists = layers
        .iter()
        .map(|layer| collect_dependency_markers(py, *layer))
        .collect::<PyResult<Vec<_>>>()?;
    Ok(lists.into_iter().flatten().collect())
}

/// The markers of the `dependencies` lists in `layers`, in order, without a check.
pub(crate) fn listed_markers(
    py: Python<'_>,
    layers: &[Option<&Py<PyAny>>],
) -> PyResult<Vec<Py<PyAny>>> {
    let lists = layers
        .iter()
        .map(|layer| listed_dependency_markers(py, *layer))
        .collect::<PyResult<Vec<_>>>()?;
    Ok(lists.into_iter().flatten().collect())
}

pub fn validate_dependencies(py: Python<'_>, dependencies: Option<&Py<PyAny>>) -> PyResult<()> {
    let markers = collect_dependency_markers(py, dependencies)?;
    if !markers.is_empty() {
        parse_external_dependencies(py, &markers, &[])?;
    }
    Ok(())
}

/// The routes of a router tree, in Starlette's order of matching.
#[derive(Default)]
struct FlatRoutes {
    routes: Vec<RouteEntry>,
    low_priority: Vec<RouteEntry>,
    websockets: Vec<WebSocketEntry>,
}

pub fn flatten_router(
    py: Python<'_>,
    root: &PyAPIRouter,
    freeze: bool,
) -> PyResult<(Vec<RouteEntry>, Vec<WebSocketEntry>)> {
    let mut flat = FlatRoutes::default();
    flatten_level(py, Level::root(root), freeze, &mut flat)?;
    // Like FastAPI's `_low_priority_routes`, they are tried after every other route.
    flat.routes.append(&mut flat.low_priority);
    Ok((flat.routes, flat.websockets))
}

/// Adds the routes of one router and of the routers it includes. Like Starlette, which
/// matches in order, the routes of an included router come where it was included.
fn flatten_level(
    py: Python<'_>,
    mut level: Level,
    freeze: bool,
    flat: &mut FlatRoutes,
) -> PyResult<()> {
    let mut chain_cache = ChainCache::new();
    let scope = Scope::enter(py, &mut level, freeze, &mut chain_cache)?;
    let router = &scope.level.router;

    for entry in router.low_priority_entries(py)? {
        flat.low_priority
            .push(scope.route(py, entry, &mut chain_cache)?);
    }
    let ws_entries = router.websocket_entries.lock().clone();
    let mut routes = router.route_entries.lock().clone().into_iter();
    let mut websockets = ws_entries.into_iter();
    let (mut routes_taken, mut websockets_taken) = (0, 0);
    let subs = router.sub_routers.lock().clone();
    for sub in subs {
        for entry in routes
            .by_ref()
            .take(sub.routes_before.saturating_sub(routes_taken))
        {
            flat.routes.push(scope.route(py, entry, &mut chain_cache)?);
        }
        for ws in websockets
            .by_ref()
            .take(sub.websockets_before.saturating_sub(websockets_taken))
        {
            flat.websockets
                .push(scope.websocket(py, ws, &mut chain_cache)?);
        }
        routes_taken = routes_taken.max(sub.routes_before);
        websockets_taken = websockets_taken.max(sub.websockets_before);
        flatten_level(py, scope.child(py, sub)?, freeze, flat)?;
    }
    for entry in routes {
        flat.routes.push(scope.route(py, entry, &mut chain_cache)?);
    }
    for ws in websockets {
        flat.websockets
            .push(scope.websocket(py, ws, &mut chain_cache)?);
    }
    Ok(())
}

/// The handler of `entry` for its full path.
/// like FastAPI, a prefix that changes the path parameters makes the route analyze its endpoint again.
fn handler_for_path(py: Python<'_>, entry: &RouteEntry) -> PyResult<Arc<RouteHandler>> {
    let handler = &entry.handler;
    let names = extract_path_param_names(&entry.path);
    let known = &handler.payload.path_param_names;
    if names
        .iter()
        .map(String::as_str)
        .eq(known.iter().map(AsRef::as_ref))
    {
        return Ok(Arc::clone(handler));
    }
    let markers = listed_markers(py, &[entry.dependency_markers.as_ref()])?;
    rebound_handler(py, handler, &entry.path, &markers).map(Arc::new)
}

fn chain_nodes<'c>(
    py: Python<'_>,
    chain: &[Py<PyAny>],
    path_param_names: Vec<String>,
    cache: &'c mut HashMap<Vec<String>, Vec<DependencyNode>>,
) -> PyResult<&'c [DependencyNode]> {
    let nodes = match cache.entry(path_param_names) {
        Entry::Occupied(entry) => entry.into_mut(),
        Entry::Vacant(entry) => {
            let nodes = parse_external_dependencies(py, chain, entry.key())?;
            entry.insert(nodes)
        }
    };
    Ok(nodes.as_slice())
}

fn prepend_chain_dependencies(
    py: Python<'_>,
    handler: &Arc<RouteHandler>,
    chain: &[Py<PyAny>],
    cache: &mut HashMap<Vec<String>, Vec<DependencyNode>>,
) -> PyResult<Arc<RouteHandler>> {
    let path_param_names: Vec<String> = handler
        .payload
        .path_param_names
        .iter()
        .map(ToString::to_string)
        .collect();

    let externals = chain_nodes(py, chain, path_param_names, cache)?;
    if externals.is_empty() {
        return Ok(handler.clone());
    }

    let mut merged = <RouteHandler>::clone(handler);
    merged.payload.dependencies =
        merge_dependencies(externals.to_vec(), merged.payload.dependencies);

    merged.payload.needs_kwargs = true;
    merged.payload.refresh_dependency_flags();
    merged.assign_execution_mode();

    Ok(Arc::new(merged))
}
