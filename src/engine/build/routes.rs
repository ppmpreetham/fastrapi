//! The construction of the axum router from the routes of the app.
//! It registers the route handlers, the documentation endpoints and the cached responses.
//! It also contains the 404 and 405 responses.

use super::blueprint::{AppBlueprint, HostTarget, MountedApp, MountedAsgi};
use super::docs_routes::{register_docs_endpoints, root_paths};
use super::middleware_stack;
use crate::engine::server::custom_route::install_custom_handlers;
use crate::engine::server::dispatch::{dispatch_or_not_found, slash_toggled};
use crate::engine::server::files::{add_static_mount, serve_frontend_mounts};
use crate::engine::server::mount_path::{
    is_root_mount, keep_mounted_slashes, mount_service, temporary_redirect, uri_with_path,
};
use crate::engine::server::responses::{app_not_found, not_found_response};
use crate::engine::server::state::AppState;
use ahash::{AHashMap, AHashSet};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{OriginalUri, Request, State};
use axum::handler::Handler;
use axum::http::header::{CONTENT_TYPE, HOST};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::map_request;
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodFilter, MethodRouter, get, on};
use fastrapi_pyutil::cached_py_import;
use percent_encoding::{CONTROLS, utf8_percent_encode};
use pyo3::exceptions::PyValueError;
use pyo3::intern;
use pyo3::prelude::*;
use regex::{Captures, Regex, RegexBuilder};
use std::borrow::Cow;
use std::convert::Infallible;
use std::future::Future;
use std::sync::Arc;
use std::sync::OnceLock;
use tower::{Layer, ServiceExt};
use tracing::error;

use crate::engine::exception_dispatch::{
    RoutingErrorHandlers, has_custom_handlers, invalidate_handler_cache, resolve_pending_handler,
};
use crate::engine::executor::{
    RequestHead, render_no_request_json_response, render_no_request_response,
    run_py_handler_no_request,
};
use crate::engine::server::websocket::{
    WsPathLayout, WsRouteState, is_websocket_request, ws_handler, ws_host_handler, ws_param_names,
};
use crate::ffi::routing::websocket_route_object;
use fastrapi_core::method::HttpMethod;
use fastrapi_core::path::{host_without_port, strip_root_path};
use fastrapi_core::router::{FrozenRouter, FrozenRouterBuilder, matchit_pattern};
use fastrapi_http::middleware::asgi::mounted_asgi;
use fastrapi_http::middleware::{DeclaredLayer, MiddlewareContainer};
use fastrapi_http::request::input::{AppRootPath, AsgiMount, HostPathParams, RequestInput};
use fastrapi_http::response::model::ResponseType;
use fastrapi_routing::dependencies::OverrideCache;
use fastrapi_routing::params::PathParams;
use fastrapi_routing::route::{ExecutionMode, RouteEntry, RouteHandler, WebSocketEntry};
use fastrapi_runtime::py_bridge::{self, IfMissing};
use fastrapi_runtime::server_state::EventLoop;
use pyo3::types::{PyDict, PyTuple};

pub(super) fn build_router(
    py: Python,
    app_state: &'static AppState,
    blueprint: &AppBlueprint,
    operation_spans: bool,
) -> PyResult<Router> {
    let middlewares = user_middleware_layers(py, blueprint.middleware.user_middleware.bind(py))?;

    let base_router = blueprint.router.bind(py);
    if let Some(handlers) = &blueprint.exception_handlers
        && let Ok(dict) = handlers.bind(py).cast::<PyDict>()
    {
        app_state
            .event_loop
            .set_exception_handlers(dict.clone().unbind());
        invalidate_handler_cache();
        _ = app_state
            .routing_handlers
            .set(RoutingErrorHandlers::resolve(py, dict)?);
    }

    let base_ref = base_router.borrow();
    base_ref.freeze(py)?;
    let base_flat = base_ref.flatten(py)?;

    let (routes, ws_routes) = served_routes(
        py,
        blueprint.dependency_overrides.as_ref(),
        &base_flat,
        operation_spans,
    );
    let routes: &'static [RouteEntry] = Vec::leak(routes);
    let frozen_router = build_frozen_router(routes);
    _ = app_state.router.set(frozen_router);
    install_custom_handlers(py, routes, frozen_router, app_state)?;

    let host_apps = host_apps(py, app_state, blueprint)?;
    let app = Router::new();
    let app = register_routes(
        app,
        py,
        app_state,
        blueprint,
        routes,
        &ws_routes,
        frozen_router,
        host_apps,
    )?;
    let app = register_docs_endpoints(app, py, app_state, blueprint)?;
    let app = nest_sub_apps(py, app, app_state, blueprint)?;
    middleware_stack::build_stack(app, blueprint, middlewares, app_state.event_loop)
}

/// The routes that the server serves: the routes of the app, a copy of each route that has an
/// encoded path, and the dependency overrides and the operation spans of the app.
fn served_routes(
    py: Python<'_>,
    dependency_overrides: Option<&Py<PyAny>>,
    flat: &(Vec<RouteEntry>, Vec<WebSocketEntry>),
    operation_spans: bool,
) -> (Vec<RouteEntry>, Vec<WebSocketEntry>) {
    let mut routes = flat.0.clone();
    let mut ws_routes = flat.1.clone();
    let encoded_routes: Vec<RouteEntry> = routes
        .iter()
        .filter_map(|route| {
            encoded_path(&route.path).map(|path| RouteEntry {
                path,
                ..route.clone()
            })
        })
        .collect();
    routes.extend(encoded_routes);
    let encoded_ws: Vec<WebSocketEntry> = ws_routes
        .iter()
        .filter_map(|ws| encoded_path(&ws.path).map(|path| WebSocketEntry { path, ..ws.clone() }))
        .collect();
    ws_routes.extend(encoded_ws);
    if let Some(overrides) = dependency_overrides {
        for route in &mut routes {
            if !route.handler.payload.dependencies.is_empty() {
                let mut handler = (*route.handler).clone();
                handler.payload.dependency_overrides = Some(overrides.clone_ref(py));
                route.handler = Arc::new(handler);
            }
        }
        for ws in &mut ws_routes {
            ws.dependency_overrides = Some(overrides.clone_ref(py));
        }
    }
    if operation_spans {
        for route in &mut routes {
            let mut handler = (*route.handler).clone();
            handler.execution.operation_spans = true;
            handler.execution.execution_mode = ExecutionMode::Managed;
            route.handler = Arc::new(handler);
        }
    }
    (routes, ws_routes)
}

/// The router that matches a request to its handler. Each route knows the methods of its `APIRoute`.
fn build_frozen_router(routes: &'static [RouteEntry]) -> &'static FrozenRouter<RouteHandler> {
    let mut route_methods: AHashMap<RouteKey<'_>, u8> = AHashMap::new();
    for route in routes {
        *route_methods.entry(RouteKey::of(route)).or_default() |= route.method.bit();
    }
    let mut frozen_router_builder = FrozenRouterBuilder::<RouteHandler>::new();
    for route in routes {
        frozen_router_builder.add_route(
            route.method,
            &route.path,
            &route.handler,
            route.host.as_deref(),
            route_methods[&RouteKey::of(route)],
        );
    }
    Box::leak(Box::new(frozen_router_builder.build()))
}

/// What the entries of one `APIRoute` share: fastrapi keeps an entry for each
/// of its methods, all with the route's path, host and endpoint.
#[derive(PartialEq, Eq, Hash)]
struct RouteKey<'a> {
    path: &'a str,
    host: Option<&'a str>,
    endpoint: *mut pyo3::ffi::PyObject,
}

impl<'a> RouteKey<'a> {
    fn of(route: &'a RouteEntry) -> Self {
        Self {
            path: &route.path,
            host: route.host.as_deref(),
            endpoint: route.handler.execution.func.as_ptr(),
        }
    }
}

fn nest_sub_apps(
    py: Python<'_>,
    app: Router,
    parent: &'static AppState,
    blueprint: &AppBlueprint,
) -> PyResult<Router> {
    blueprint
        .mounts
        .apps
        .iter()
        .filter(|mount| !is_root_mount(&mount.path))
        .try_fold(app, |app, mount| {
            // the slashes are kept before the mounted app routes the request.
            let service = map_request(|mut request: Request| {
                keep_mounted_slashes(&mut request);
                async move { request }
            })
            .layer(sub_app_service(py, parent, mount)?);
            Ok(mount_service(app, &mount.path, service, parent))
        })
}

/// The router of a mounted app, which tells the app its mount path.
fn sub_app_service(
    py: Python<'_>,
    parent: &'static AppState,
    mount: &MountedApp,
) -> PyResult<Router> {
    let prefix: Arc<str> = mount_prefix(&mount.path).into();
    Ok(
        sub_app_router(py, parent, &prefix, &mount.app)?.layer(map_request(
            move |mut request: Request| {
                mark_mounted(&mut request, &prefix);
                async move { request }
            },
        )),
    )
}

/// The `root_path` that a mount at `path` gives its app: Starlette strips the `/` of a root mount.
fn mount_prefix(path: &str) -> &str {
    if is_root_mount(path) { "" } else { path }
}

/// The first app mounted at `/`. Like Starlette's `Mount("/")`, it answers each request that
/// no route, other mount or host of the app matches, so the 404 of the app never comes.
fn root_mount(
    py: Python<'_>,
    app_state: &'static AppState,
    blueprint: &AppBlueprint,
) -> PyResult<Option<Router>> {
    let mounts = &blueprint.mounts;
    if let Some(mount) = mounts.apps.iter().find(|mount| is_root_mount(&mount.path)) {
        return sub_app_service(py, app_state, mount).map(Some);
    }
    if let Some(mount) = mounts
        .static_files
        .iter()
        .find(|mount| is_root_mount(&mount.path))
    {
        let handlers =
            has_custom_handlers(py, app_state.event_loop).then_some(app_state.event_loop);
        return Ok(Some(add_static_mount(
            Router::new(),
            mount,
            handlers,
            app_state,
        )));
    }
    Ok(mounts
        .asgi_apps
        .iter()
        .find(|mount| is_root_mount(&mount.path))
        .map(|mount| add_asgi_mount(Router::new(), app_state, mount)))
}

/// An app mounted with `app.host()`, which serves every request for its host
/// that the parent app has no route for, like Starlette's `Host` route.
struct HostApp {
    pattern: Regex,
    convertors: Option<Py<PyDict>>,
    router: Router,
}

impl HostApp {
    /// Compiles the host pattern with Starlette's `compile_path`, like its `Host` route.
    fn new(py: Python<'_>, host: &str, router: Router) -> PyResult<Self> {
        let compiled = STARLETTE_COMPILE_PATH.get(py)?.call1((host,))?;
        let regex = compiled.get_item(0)?.getattr(intern!(py, "pattern"))?;
        let pattern = RegexBuilder::new(regex.extract::<&str>()?)
            .build()
            .map_err(|err| PyValueError::new_err(err.to_string()))?;
        let convertors = compiled.get_item(2)?.cast_into::<PyDict>()?;
        Ok(Self {
            pattern,
            convertors: (!convertors.is_empty()).then(|| convertors.unbind()),
            router,
        })
    }

    /// The path parameters of `host` when the host pattern matches it, as Starlette's `Host.matches`.
    fn match_host(&self, host: &str) -> Option<PyResult<Option<HostPathParams>>> {
        let captures = self.pattern.captures(host)?;
        Some(self.path_params(&captures))
    }

    async fn serve(&self, request: Request) -> Response {
        match self.router.clone().oneshot(request).await {
            Ok(response) => response,
            Err(never) => match never {},
        }
    }

    fn path_params(&self, captures: &Captures<'_>) -> PyResult<Option<HostPathParams>> {
        let Some(convertors) = &self.convertors else {
            return Ok(None);
        };
        Python::attach(|py| {
            let params = PyDict::new(py);
            for (name, convertor) in convertors.bind(py) {
                let value = captures
                    .name(name.extract::<&str>()?)
                    .map_or("", |found| found.as_str());
                params.set_item(
                    &name,
                    convertor.call_method1(intern!(py, "convert"), (value,))?,
                )?;
            }
            Ok(Some(HostPathParams(params.unbind())))
        })
    }
}

cached_py_import!(STARLETTE_COMPILE_PATH, "starlette.routing", "compile_path");

fn host_apps(
    py: Python<'_>,
    parent: &'static AppState,
    blueprint: &AppBlueprint,
) -> PyResult<&'static [HostApp]> {
    let apps = blueprint
        .mounts
        .hosts
        .iter()
        .map(|mount| {
            let router = match &mount.app {
                HostTarget::App(app) => sub_app_router(py, parent, "", app)?,
                HostTarget::Asgi(app) => add_asgi_mount(Router::new(), parent, app),
            };
            HostApp::new(py, &mount.host, router)
        })
        .collect::<PyResult<Vec<_>>>()?;
    Ok(Vec::leak(apps))
}

async fn serve_host_app(
    host_apps: &'static [HostApp],
    mut request: Request,
) -> Result<Response, Request> {
    if host_apps.is_empty() {
        return Err(request);
    }
    let Some(host) = request
        .headers()
        .get(HOST)
        .and_then(|value| value.to_str().ok())
        .map(host_without_port)
    else {
        return Err(request);
    };
    let Some((app, params)) = host_apps
        .iter()
        .find_map(|app| app.match_host(host).map(|params| (app, params)))
    else {
        return Err(request);
    };
    match params {
        Ok(Some(params)) => {
            request.extensions_mut().insert(params);
        }
        Ok(None) => {}
        Err(err) => Python::attach(|py| err.print(py)),
    }
    Ok(app.serve(request).await)
}

/// The server state of the app of `blueprint`.
pub(super) fn app_state(
    py: Python<'_>,
    event_loop: EventLoop,
    blueprint: &AppBlueprint,
) -> AppState {
    let settings = &blueprint.settings;
    AppState {
        event_loop,
        sync_to_threadpool: settings.sync_to_threadpool,
        max_body_size: settings.max_body_size,
        max_field_size: settings.max_field_size,
        max_file_size: settings.max_file_size,
        reject_unknown_multipart_fields: settings.reject_unknown_multipart_fields,
        root_path: settings.root_path.trim_end_matches('/').into(),
        mount_prefix: Box::default(),
        metrics_enabled: blueprint.metrics_path.is_some(),
        redirect_slashes: settings.redirect_slashes,
        app: blueprint.app.clone_ref(py),
        router: OnceLock::new(),
        routing_handlers: OnceLock::new(),
    }
}

fn sub_app_router(
    py: Python<'_>,
    parent: &'static AppState,
    mount_prefix: &str,
    blueprint: &AppBlueprint,
) -> PyResult<Router> {
    let event_loop = parent
        .event_loop
        .sibling(blueprint.app.clone_ref(py), blueprint.debug);
    let mut state = app_state(py, event_loop, blueprint);
    state.mount_prefix = mount_prefix.into();
    build_router(py, state.leak(), blueprint, false)
}

fn mark_mounted(request: &mut Request, prefix: &str) {
    let path = request.extensions().get::<OriginalUri>().map_or_else(
        || request.uri().path().into(),
        |original| original.path().into(),
    );
    let mount = AsgiMount {
        root_path: prefix.into(),
        path,
        app_root_path: AppRootPath::RootPrefix(0),
        router: None,
    };
    if let Some(outer) = request.extensions_mut().insert(mount) {
        mount_inside(request, outer, prefix);
    }
}

/// Like Starlette's `Mount` under a `root_path` or under another mount: the root path of the
/// mounted app is the outer root path and `prefix`, and the app keeps the outer path and
/// `app_root_path`. When the path is not under that root path, the app routes the full path.
fn mount_inside(request: &mut Request, outer: AsgiMount, prefix: &str) {
    let root_path = format!("{}{prefix}", outer.root_path);
    if strip_root_path(&root_path, &outer.path).is_none()
        && let Some(uri) = uri_with_path(request.uri(), &outer.path)
    {
        *request.uri_mut() = uri;
    }
    request.extensions_mut().insert(AsgiMount {
        app_root_path: outer.app_root_path.inside(&outer.root_path),
        root_path: root_path.into(),
        path: outer.path,
        router: None,
    });
}

fn register_routes(
    app: Router,
    py: Python<'_>,
    app_state: &'static AppState,
    blueprint: &AppBlueprint,
    routes: &'static [RouteEntry],
    ws_routes: &[WebSocketEntry],
    frozen_router: &'static FrozenRouter<RouteHandler>,
    host_apps: &'static [HostApp],
) -> PyResult<Router> {
    let frontend_mounts = Arc::new(blueprint.mounts.frontends.clone());
    let root_mount = root_mount(py, app_state, blueprint)?;
    let docs_paths = Arc::new(served_docs_paths(app_state, blueprint));
    let reserved = docs_paths
        .iter()
        .cloned()
        .chain(ws_routes.iter().map(|ws| ws.path.clone()))
        .collect();

    // A route registered directly in axum answers only its own methods, so a
    // request for another method on its path goes through the frozen router too.
    let unmatched = move |req: Request| async move {
        let req = match dispatch_or_not_found(frozen_router, app_state, req).await {
            Ok(response) => return response,
            Err(req) => req,
        };
        let req = match serve_host_app(host_apps, req).await {
            Ok(response) => return response,
            Err(req) => req,
        };
        if let Some(root_mount) = root_mount {
            return match root_mount.oneshot(req).await {
                Ok(response) => response,
                Err(never) => match never {},
            };
        }
        if let Some(redirect) = slash_redirect(frozen_router, app_state, &docs_paths, &req) {
            return redirect;
        }
        if !frontend_mounts.is_empty() {
            // The mounts consume their request, and the 404 handler below needs the original.
            let mut head = Request::new(Body::empty());
            *head.method_mut() = req.method().clone();
            *head.uri_mut() = req.uri().clone();
            *head.headers_mut() = req.headers().clone();
            if let Some(response) = serve_frontend_mounts(frontend_mounts.clone(), head).await {
                return response;
            }
        }
        app_not_found(app_state, &req).await
    };
    let app = register_direct_routes(app, app_state, routes, frozen_router, &reserved);
    let app = register_websocket_routes(app, py, app_state, ws_routes, &unmatched)?;
    let app = register_mounts(app, py, app_state, blueprint);
    Ok(app
        .method_not_allowed_fallback(unmatched.clone())
        .fallback(unmatched))
}

/// The paths of the docs pages and the metrics page, also under the app's `root_path`.
/// Each has an axum route of its own, as have the WebSocket routes. A route of the app on
/// such a path goes through the frozen router, since two axum routes for one path and
/// method panic.
fn served_docs_paths(state: &AppState, blueprint: &AppBlueprint) -> AHashSet<String> {
    docs_route_paths(blueprint)
        .flat_map(|path| root_paths(state, path))
        .collect()
}

/// The paths of the docs routes, in the order of FastAPI's `setup`, then the extra docs
/// pages and the metrics page of fastrapi.
fn docs_route_paths(blueprint: &AppBlueprint) -> impl Iterator<Item = &str> {
    let docs = &blueprint.docs;
    let paths = &docs.paths;
    let pages = paths.openapi.as_ref().map(|openapi| {
        [
            Some(openapi),
            paths.docs.as_ref(),
            paths.oauth2_redirect.as_ref(),
            paths.redoc.as_ref(),
            docs.scalar_url.as_ref(),
            docs.elements_url.as_ref(),
        ]
    });
    pages
        .into_iter()
        .flatten()
        .flatten()
        .chain(blueprint.metrics_path.as_ref())
        .map(String::as_str)
}

/// A route without a host, a rate limit, a custom handler or path parameters, on a path that
/// no other route has. Such a route can be registered directly in axum.
fn is_direct_route(route: &RouteEntry, shared_paths: &AHashSet<&str>) -> bool {
    route.host.is_none()
        && route.handler.execution.rate_limit_per_second.is_none()
        && route.handler.execution.custom_handler.get().is_none()
        && !route.path.contains('{')
        && !shared_paths.contains(route.path.as_str())
}

/// Registers in axum the routes that need no request data: the cached routes and the routes
/// without arguments.
fn register_direct_routes(
    mut app: Router,
    app_state: &'static AppState,
    routes: &'static [RouteEntry],
    frozen_router: &'static FrozenRouter<RouteHandler>,
    reserved: &AHashSet<String>,
) -> Router {
    // A path with several routes can't use the direct axum route: a request
    // for another method on it would get axum's 405 instead of running.
    let mut seen_paths = AHashSet::new();
    let shared_paths: AHashSet<&str> = routes
        .iter()
        .map(|route| route.path.as_str())
        .filter(|path| !seen_paths.insert(*path))
        .chain(reserved.iter().map(String::as_str))
        .collect();
    let head_dispatch = on(MethodFilter::HEAD, move |req: Request| async move {
        dispatch_or_not_found(frozen_router, app_state, req)
            .await
            .unwrap_or_else(|_| not_found_response())
    });

    app = group_and_register_routes(app, routes, &head_dispatch, |route| {
        let execution = &route.handler.execution;
        (is_direct_route(route, &shared_paths)
            && execution.cache_response
            && matches!(execution.execution_mode, ExecutionMode::SyncNoArgs))
        .then(|| {
            (
                route.path.as_str(),
                cached_method_router(route.method, &route.handler, app_state.event_loop),
            )
        })
    });

    group_and_register_routes(app, routes, &head_dispatch, |route| {
        let execution = &route.handler.execution;
        (is_direct_route(route, &shared_paths)
            && !execution.cache_response
            && matches!(
                execution.execution_mode,
                ExecutionMode::SyncNoArgs | ExecutionMode::AsyncNoArgs
            ))
        .then(|| {
            (
                route.path.as_str(),
                no_request_method_router(route.method, &route.handler, app_state),
            )
        })
    })
}

fn register_websocket_routes<H, F>(
    mut app: Router,
    py: Python<'_>,
    app_state: &'static AppState,
    ws_routes: &[WebSocketEntry],
    http: &H,
) -> PyResult<Router>
where
    H: FnOnce(Request) -> F + Clone + Send + Sync + 'static,
    F: Future<Output = Response> + Send + 'static,
{
    let mut ws_groups: Vec<(Cow<'_, str>, Vec<Arc<WsRouteState>>)> = Vec::new();
    // like Starlette, a path without the leading `/` is registered but never matches.
    for ws in ws_routes.iter().filter(|ws| ws.path.starts_with('/')) {
        let route = websocket_route_object(py, ws)?.unbind();
        let state = Arc::new(WsRouteState {
            handler: Arc::new(ws.handler.clone_ref(py)),
            websocket_arg: ws.websocket_arg.as_ref().map(|name| name.clone_ref(py)),
            injected: ws.injected.clone(),
            app: app_state.app.clone_ref(py),
            route,
            params: Arc::from(ws.params.clone()),
            deps: Arc::new(ws.deps.to_vec()),
            layout: WsPathLayout::new(&ws.path),
            param_names: ws_param_names(&ws.path),
            event_loop: app_state.event_loop,
            dependency_overrides: ws
                .dependency_overrides
                .as_ref()
                .map(|overrides| overrides.clone_ref(py)),
            override_cache: Arc::new(OverrideCache::new(PathParams::new(&ws.path))),
            host: ws.host.as_deref().map(Into::into),
        });
        let pattern = matchit_pattern(&ws.path);
        match ws_groups.iter_mut().find(|(path, _)| *path == pattern) {
            Some((_, group)) => group.push(state),
            None => ws_groups.push((pattern, vec![state])),
        }
    }
    for (path, mut group) in ws_groups {
        app = if let [state] = group.as_slice()
            && state.host.is_none()
        {
            app.merge(websocket_router(
                &path,
                state.clone(),
                ws_handler,
                http.clone(),
            ))
        } else {
            group.sort_by_key(|state| state.host.is_none());
            let group: Arc<[Arc<WsRouteState>]> = group.into();
            app.merge(websocket_router(
                &path,
                group,
                ws_host_handler,
                http.clone(),
            ))
        };
    }
    Ok(app)
}

/// A router for the WebSocket route on `path`. Like Starlette, where a `WebSocketRoute` does
/// not match an HTTP request, a request that opens no WebSocket goes to `http`.
fn websocket_router<T, W, WF, H, HF>(path: &str, state: T, ws: W, http: H) -> Router
where
    T: Clone + Send + Sync + 'static,
    W: FnOnce(State<T>, Request) -> WF + Clone + Send + Sync + 'static,
    WF: Future<Output = Response> + Send + 'static,
    H: FnOnce(Request) -> HF + Clone + Send + Sync + 'static,
    HF: Future<Output = Response> + Send + 'static,
{
    let route = get(move |state: State<T>, request: Request| async move {
        if is_websocket_request(&request) {
            ws(state, request).await
        } else {
            http(request).await
        }
    });
    Router::new().route(path, route).with_state(state)
}

/// Mounts the static directories and the ASGI apps.
fn register_mounts(
    app: Router,
    py: Python<'_>,
    app_state: &'static AppState,
    blueprint: &AppBlueprint,
) -> Router {
    let mounts = &blueprint.mounts;
    let handlers = has_custom_handlers(py, app_state.event_loop).then_some(app_state.event_loop);
    let app = mounts
        .static_files
        .iter()
        .filter(|mount| !is_root_mount(&mount.path))
        .fold(app, |current_app, mount| {
            add_static_mount(current_app, mount, handlers, app_state)
        });
    mounts
        .asgi_apps
        .iter()
        .filter(|mount| !is_root_mount(&mount.path))
        .fold(app, |current_app, mount| {
            add_asgi_mount(current_app, app_state, mount)
        })
}

fn add_asgi_mount(app: Router, app_state: &'static AppState, mount: &MountedAsgi) -> Router {
    let max_body_size = app_state.max_body_size.unwrap_or(usize::MAX);
    let mounted = Arc::clone(&mount.app);
    let prefix: Arc<str> = mount_prefix(&mount.path).into();
    mount_service(
        app,
        &mount.path,
        tower::service_fn(move |req: Request| {
            let response = mounted_asgi(
                Arc::clone(&mounted),
                Arc::clone(&prefix),
                req,
                app_state.event_loop,
                max_body_size,
            );
            async move { Ok::<_, Infallible>(response.await) }
        }),
        app_state,
    )
}

/// Starlette's `redirect_slashes`: a path that no route matches is redirected to the same
/// path with the end slash added or removed when a route, or a docs page, matches that one.
fn slash_redirect(
    router: &FrozenRouter<RouteHandler>,
    state: &AppState,
    docs_paths: &AHashSet<String>,
    request: &Request,
) -> Option<Response> {
    let toggled = slash_toggled(state, request.uri().path())?;
    let host = request
        .headers()
        .get(HOST)
        .and_then(|value| value.to_str().ok());
    let lookup = strip_root_path(&state.root_path, &toggled).unwrap_or(&toggled);
    let host_name = host.map(host_without_port);
    if router.allowed_methods(lookup, host_name) == 0 && !docs_paths.contains(&toggled) {
        return None;
    }
    let mount_prefix = request
        .extensions()
        .get::<AsgiMount>()
        .map_or("", |mount| mount.root_path.as_ref());
    temporary_redirect(request, &format!("{mount_prefix}{toggled}"))
}

/// The layers of the app's `user_middleware` list, innermost first. Like Starlette's
/// `build_middleware_stack`, the live list is read when the stack is built, and a
/// malformed entry raises instead of being skipped.
fn user_middleware_layers(
    py: Python<'_>,
    user_middleware: &Bound<'_, PyAny>,
) -> PyResult<MiddlewareContainer> {
    let mut container = MiddlewareContainer::default();
    let items = user_middleware.try_iter()?.collect::<PyResult<Vec<_>>>()?;
    for item in items.iter().rev() {
        apply_declared_middleware(py, item, &mut container)?;
    }
    Ok(container)
}

fn apply_declared_middleware(
    py: Python<'_>,
    middleware_item: &Bound<'_, PyAny>,
    container: &mut MiddlewareContainer,
) -> PyResult<()> {
    if let Some(layer) = DeclaredLayer::from_instance(middleware_item)? {
        container.order.push(layer);
        return Ok(());
    }

    let cls = middleware_item.getattr(intern!(py, "cls"))?;
    let kwargs = middleware_item
        .getattr(intern!(py, "kwargs"))?
        .cast_into::<PyDict>()?;
    let args = middleware_item
        .getattr(intern!(py, "args"))?
        .cast_into::<PyTuple>()?;
    container.register(cls, args, kwargs)
}
fn method_router<H, T>(method: HttpMethod, handler: H) -> MethodRouter
where
    H: Handler<T, ()>,
    T: 'static,
{
    let filter = match method {
        HttpMethod::GET => MethodFilter::GET,
        HttpMethod::POST => MethodFilter::POST,
        HttpMethod::PUT => MethodFilter::PUT,
        HttpMethod::DELETE => MethodFilter::DELETE,
        HttpMethod::PATCH => MethodFilter::PATCH,
        HttpMethod::OPTIONS => MethodFilter::OPTIONS,
        HttpMethod::HEAD => MethodFilter::HEAD,
        HttpMethod::TRACE => MethodFilter::TRACE,
    };
    on(filter, handler)
}

/// Serves a `cache_response` route. The response is rendered on the first
/// request, so after the lifespan startup has run, and kept only when it is a
/// 2xx: an error response is never cached and the handler runs again.
fn cached_method_router(
    method: HttpMethod,
    handler: &'static RouteHandler,
    server: EventLoop,
) -> MethodRouter {
    let cell: &'static OnceLock<CachedResponse> = Box::leak(Box::new(OnceLock::new()));
    method_router(method, move || async move {
        if let Some(cached) = cell.get() {
            return cached.to_response();
        }
        render_cached_response(handler, server, cell).await
    })
}

async fn render_cached_response(
    handler: &RouteHandler,
    server: EventLoop,
    cell: &'static OnceLock<CachedResponse>,
) -> Response {
    let response = Python::attach(|py| render_no_request_response(py, handler, server));
    if !response.status().is_success() {
        return response;
    }
    let (parts, body) = response.into_parts();
    let body = match to_bytes(body, usize::MAX).await {
        Ok(body) => body,
        Err(err) => {
            error!("Failed to buffer the cached response: {err}");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    let cached = cell.get_or_init(|| CachedResponse {
        status: parts.status,
        headers: cached_headers(&parts.headers),
        body,
    });
    cached.to_response()
}

fn no_request_method_router(
    method: HttpMethod,
    handler: &'static RouteHandler,
    state: &'static AppState,
) -> MethodRouter {
    if matches!(handler.execution.execution_mode, ExecutionMode::SyncNoArgs)
        && !state.sync_to_threadpool
        && handler.response.response_class.is_none()
        && handler.response.response_model.is_none()
        && matches!(handler.response.response_type, ResponseType::Json)
    {
        return sync_no_request_method_router(method, handler, state.event_loop);
    }

    method_router(method, move |request: Request| async move {
        let event_loop = state.event_loop;
        let context = request
            .extensions()
            .get::<py_bridge::RequestContext>()
            .cloned();
        let (request_parts, _) = request.into_parts();
        let response = py_bridge::scoped_request_loop(
            event_loop,
            context,
            run_py_handler_no_request(
                event_loop,
                state.sync_to_threadpool,
                handler,
                Some(RequestHead::new(request_parts, false)),
            ),
        )
        .await;
        resolve_pending_handler(response).await
    })
}

fn sync_no_request_method_router(
    method: HttpMethod,
    handler: &'static RouteHandler,
    server: EventLoop,
) -> MethodRouter {
    method_router(method, move |request: Request| async move {
        let context = request
            .extensions()
            .get::<py_bridge::RequestContext>()
            .cloned();
        py_bridge::scoped_request_context(context, async move {
            let input = RequestInput::new(
                request.method(),
                request.uri(),
                request.headers(),
                request.extensions(),
                Some(server),
            );
            let response = Python::attach(|py| {
                let _entered = py_bridge::enter_request_copy(py, IfMissing::Create);
                render_no_request_json_response(py, handler, &input, server)
            });
            resolve_pending_handler(response).await
        })
        .await
    })
}

struct CachedResponse {
    status: StatusCode,
    headers: CachedHeaders,
    body: bytes::Bytes,
}

#[derive(Clone)]
pub(crate) enum CachedHeaders {
    Empty,
    ContentType(HeaderValue),
    Full(HeaderMap),
}

impl CachedResponse {
    fn to_response(&self) -> Response {
        let mut response = Body::from(self.body.clone()).into_response();
        *response.status_mut() = self.status;
        match &self.headers {
            CachedHeaders::Empty => {}
            CachedHeaders::ContentType(content_type) => {
                response
                    .headers_mut()
                    .insert(CONTENT_TYPE, content_type.clone());
            }
            CachedHeaders::Full(headers) => {
                *response.headers_mut() = headers.clone();
            }
        }
        response
    }
}

pub(crate) fn cached_headers(headers: &HeaderMap) -> CachedHeaders {
    if headers.is_empty() {
        return CachedHeaders::Empty;
    }

    if headers.len() == 1
        && let Some(content_type) = headers.get(CONTENT_TYPE)
    {
        return CachedHeaders::ContentType(content_type.clone());
    }

    CachedHeaders::Full(headers.clone())
}

pub(crate) fn group_and_register_routes<'a, F>(
    mut app: Router,
    routes: &'a [RouteEntry],
    head_dispatch: &MethodRouter,
    mut builder: F,
) -> Router
where
    F: FnMut(&'a RouteEntry) -> Option<(&'a str, MethodRouter)>,
{
    let mut grouped_routes: AHashMap<&'a str, (MethodRouter, bool, bool)> = AHashMap::new();
    for route in routes {
        if let Some((path, method_router)) = builder(route) {
            let is_get = route.method == HttpMethod::GET;
            let is_head = route.method == HttpMethod::HEAD;
            grouped_routes
                .entry(path)
                .and_modify(|(existing, has_get, has_head)| {
                    *existing = existing.clone().merge(method_router.clone());
                    *has_get |= is_get;
                    *has_head |= is_head;
                })
                .or_insert((method_router, is_get, is_head));
        }
    }
    for (path, (method_router, has_get, has_head)) in grouped_routes {
        let method_router = if has_get && !has_head {
            method_router.merge(head_dispatch.clone())
        } else {
            method_router
        };
        app = app.route(path, method_router);
    }
    app
}

fn encoded_path(path: &str) -> Option<String> {
    (!path.is_ascii()).then(|| utf8_percent_encode(path, CONTROLS).to_string())
}
