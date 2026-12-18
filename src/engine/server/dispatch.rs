//! The dispatch of HTTP requests to the route handlers.
//! The dispatch finds the route, applies the rate limit and returns a 404 response if no route matches.

use super::payload::{body_read_error_response, extract_payload};
use super::state::AppState;
use fastrapi_core::rate_limit::is_rate_limited;

use axum::body::to_bytes;
use axum::extract::Request;
use axum::http::StatusCode;
use axum::http::header::{ALLOW, HOST};
use axum::response::{IntoResponse, Response};
use smallvec::SmallVec;

use super::responses::method_not_allowed_response;
use crate::engine::exception_dispatch::resolve_pending_handler;
use crate::engine::executor::{
    RequestHead, build_request_input, run_py_handler, run_py_handler_no_request,
};
use crate::engine::handler_errors::python_error_to_response_in;
use fastrapi_core::method::{HttpMethod, allow_header};
use fastrapi_core::params::PathParamRange;
use fastrapi_core::path::{host_without_port, strip_root_path};
use fastrapi_core::router::{FrozenRouter, RouteMatch, RoutePattern};
use fastrapi_http::request::py_request::{ReadBody, create_py_request};
use fastrapi_http::response::convert::convert_auto_response;
use fastrapi_routing::route::{ExecutionMode, RouteHandler};
use fastrapi_runtime::py_bridge;
use pyo3::prelude::*;
use std::ptr;

/// Completes the 405 `response` for a path that allows the methods in `allowed`.
pub(crate) async fn finish_method_not_allowed(response: Response, allowed: u8) -> Response {
    let mut response = resolve_pending_handler(response).await;
    // Without it axum adds its own `Allow` (e.g. `GET,HEAD,HEAD`) to a handler response.
    response
        .headers_mut()
        .entry(ALLOW)
        .or_insert(allow_header(allowed));
    response
}

/// The host of `req` without its port, when a route of `router` has a host.
#[inline]
pub(crate) fn request_host<'r>(
    router: &FrozenRouter<RouteHandler>,
    req: &'r Request,
) -> Option<&'r str> {
    if !router.has_host_routes() {
        return None;
    }
    req.headers()
        .get(HOST)
        .and_then(|h| h.to_str().ok())
        .map(host_without_port)
}

/// Whether a route of `router` answers the method and the path of `req`.
pub(crate) fn has_method_route(
    router: &FrozenRouter<RouteHandler>,
    state: &AppState,
    req: &Request,
) -> bool {
    HttpMethod::try_from(req.method()).is_ok_and(|method| {
        router
            .resolve(
                method,
                dispatch_path(state, req.uri().path()),
                request_host(router, req),
            )
            .is_some()
    })
}

/// Sends a request to its route handler.
pub(crate) async fn dispatch_or_not_found(
    router: &'static FrozenRouter<RouteHandler>,
    state: &'static AppState,
    req: Request,
) -> Result<Response, Request> {
    let path_str = dispatch_path(state, req.uri().path());
    let request_host = request_host(router, &req);
    // A method no route can declare (e.g. `PROPFIND`) matches no route, so it
    // gets Starlette's partial-match answer: a 405 with `Allow` when the path
    // exists, else the normal not-found handling.
    let route_match = HttpMethod::try_from(req.method())
        .ok()
        .and_then(|method| router.resolve(method, path_str, request_host));
    let Some(route_match) = route_match else {
        let allowed = router.allowed_methods(path_str, request_host);
        if allowed != 0 {
            let response = method_not_allowed_response(state, &req, allowed);
            return Ok(finish_method_not_allowed(response, allowed).await);
        }
        return Err(req);
    };

    let (target, params_iter) = match route_match {
        RouteMatch::Static(target) => (target, None),
        RouteMatch::Params(target, params) => (target, Some(params)),
    };
    let handler: &'static RouteHandler = target.handler;
    let pattern: &'static str = &target.pattern;

    let metrics_enabled = state.metrics_enabled;
    let tag = move |mut resp: Response| {
        if metrics_enabled {
            resp.extensions_mut().insert(RoutePattern(pattern));
        }
        resp
    };

    if let Some(limit) = handler.execution.rate_limit_per_second
        && is_rate_limited(&req, ptr::from_ref(handler) as usize, limit)
    {
        return Ok(tag(StatusCode::TOO_MANY_REQUESTS.into_response()));
    }

    let event_loop = state.event_loop;

    let full_path = req.uri().path();
    let path_base = full_path.as_ptr() as usize;
    let mut param_ranges: SmallVec<[PathParamRange; 4]> = params_iter.map_or_default(|params| {
        params
            .iter()
            .enumerate()
            .map(|(i, (_k, v))| {
                let start = v.as_ptr() as usize - path_base;
                debug_assert!(
                    start <= full_path.len(),
                    "matchit returned a string outside the input path"
                );
                PathParamRange {
                    name_index: i,
                    start,
                    end: start + v.len(),
                }
            })
            .collect()
    });
    if let Some(name_index) = target.empty_tail {
        param_ranges.push(PathParamRange {
            name_index,
            start: full_path.len(),
            end: full_path.len(),
        });
    }

    if let Some(custom) = handler.execution.custom_handler.get()
        && req.extensions().get::<BypassCustomHandler>().is_none()
    {
        let response = run_custom_handler(custom, handler, state, req, param_ranges).await;
        return Ok(tag(resolve_pending_handler(response).await));
    }

    let context = req.extensions().get::<py_bridge::RequestContext>().cloned();
    py_bridge::scoped_request_loop(event_loop, context, async move {
        let (request_parts, body) = req.into_parts();
        if matches!(
            handler.execution.execution_mode,
            ExecutionMode::SyncNoArgs | ExecutionMode::AsyncNoArgs
        ) {
            let response = run_py_handler_no_request(
                event_loop,
                state.sync_to_threadpool,
                handler,
                Some(RequestHead::new(request_parts, false)),
            )
            .await;
            return Ok(tag(resolve_pending_handler(response).await));
        }

        let payload = if handler.payload.needs_body {
            match extract_payload(&request_parts.headers, body, handler, state).await {
                Ok(p) => p,
                Err(resp) => return Ok(resp),
            }
        } else {
            None
        };

        let response = run_py_handler(
            event_loop,
            state.sync_to_threadpool,
            handler,
            RequestHead::new(request_parts, handler.payload.makes_request()),
            param_ranges,
            payload,
        )
        .await;
        Ok(tag(resolve_pending_handler(response).await))
    })
    .await
}

pub(crate) fn dispatch_path<'a>(state: &AppState, original_path: &'a str) -> &'a str {
    strip_root_path(&state.root_path, original_path).unwrap_or(original_path)
}

/// The path that Starlette's `redirect_slashes` tries for `path`: the same path with the end
/// slash added or removed. `None` when the app does not redirect slashes or `path` is `/`.
pub(crate) fn slash_toggled(state: &AppState, path: &str) -> Option<String> {
    (state.redirect_slashes && path != "/").then(|| {
        path.strip_suffix('/')
            .map_or_else(|| format!("{path}/"), str::to_owned)
    })
}

#[derive(Clone, Copy)]
pub(crate) struct BypassCustomHandler;

pub(crate) async fn run_custom_handler(
    custom: &Py<PyAny>,
    handler: &'static RouteHandler,
    state: &'static AppState,
    request: Request,
    param_ranges: SmallVec<[PathParamRange; 4]>,
) -> Response {
    let (parts, body) = request.into_parts();
    let body = match to_bytes(body, state.max_body_size.unwrap_or(usize::MAX)).await {
        Ok(body) => body,
        Err(err) => return body_read_error_response(&err),
    };
    let event_loop = state.event_loop;
    let head = RequestHead::new(parts, true);
    let input = build_request_input(
        &head,
        &param_ranges,
        &handler.payload.path_param_names,
        event_loop,
    );
    let scheduled = Python::attach(|py| {
        let request = create_py_request(py, &input, Some(ReadBody::Ahead(body)))?;
        let coroutine = custom.bind(py).call1((request,))?;
        py_bridge::schedule_task(py, event_loop, coroutine)
    });
    let result = match scheduled {
        Ok(pending) => pending.await,
        Err(err) => Err(err),
    };
    Python::attach(|py| match result {
        Ok(value) => convert_auto_response(py, value.bind(py)),
        Err(err) => python_error_to_response_in(py, &err, Some(&input)),
    })
}
