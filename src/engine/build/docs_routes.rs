//! The documentation routes of an app: `/openapi.json`, the Swagger UI, ReDoc and the extra
//! docs pages of fastrapi, and the metrics page.
//! The document and the pages are made once at startup. Only a request under another root
//! path than the startup one makes its own copy, like FastAPI's routes that read the scope.

use crate::engine::config::{DOCS_SPEC_URL, FastrAPI, ROOT_PATH_SLOT};
use crate::engine::handler_errors::log_python_error;
use crate::engine::metrics::prometheus_handle;
use crate::engine::server::dispatch::{
    dispatch_or_not_found, finish_method_not_allowed, has_method_route,
};
use crate::engine::server::responses::{
    json_body, method_not_allowed_response, not_found_response,
};
use crate::engine::server::state::AppState;
use crate::ffi::docs;
use ahash::AHashSet;
use axum::Router;
use axum::extract::{Extension, Request};
use axum::handler::Handler;
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{MethodRouter, get};
use bytes::Bytes;
use fastrapi_core::method::HttpMethod;
use fastrapi_http::exceptions::server_error_response;
use fastrapi_http::request::input::AsgiMount;
use fastrapi_openapi::spec::with_root_path_server;
use fastrapi_pyutil::json::write_py_json;
use pyo3::intern;
use pyo3::prelude::*;
use serde_json::Value;
use std::sync::Arc;

/// What the `/openapi.json` route serves.
pub(crate) enum ServedOpenapi {
    /// The app has no `openapi_url`, so there is no route.
    Off,
    /// The document, made once at startup.
    Document(Py<PyAny>),
    /// Like FastAPI, where `app.openapi()` raises on each request, a document that cannot be
    /// made gives a 500 response.
    Failed(Arc<PyErr>),
}

/// The document that `/openapi.json` serves: like FastAPI, the result of `app.openapi()`,
/// which also fills `app.openapi_schema`. A failing replacement of `openapi` is logged and
/// the built-in document is served.
pub(crate) fn served_openapi(py: Python<'_>, app: &Bound<'_, FastrAPI>) -> ServedOpenapi {
    if app.borrow().docs_paths.openapi.is_none() {
        return ServedOpenapi::Off;
    }
    let replaced = app
        .getattr(intern!(py, "__dict__"))
        .and_then(|attributes| attributes.get_item(intern!(py, "openapi")))
        .is_ok();
    let document = app
        .call_method0(intern!(py, "openapi"))
        .map(Bound::unbind)
        .or_else(|err| {
            if !replaced {
                return Err(err);
            }
            log_python_error(py, "Custom openapi() failed", &err);
            app.borrow().openapi(py)
        });
    match document {
        Ok(document) => ServedOpenapi::Document(document),
        Err(err) => ServedOpenapi::Failed(Arc::new(err)),
    }
}

pub(crate) fn register_docs_endpoints(
    mut app: Router,
    py: Python<'_>,
    state: &'static AppState,
    app_config: &FastrAPI,
    openapi: ServedOpenapi,
) -> PyResult<Router> {
    // like FastAPI, the paths are the ones of init and the pages read the current settings.
    let paths = &app_config.docs_paths;
    let Some(openapi_path) = paths.openapi.as_deref() else {
        return register_metrics_endpoint(app, app_config, &AHashSet::new());
    };
    let route = match openapi {
        ServedOpenapi::Off => return register_metrics_endpoint(app, app_config, &AHashSet::new()),
        ServedOpenapi::Document(document) => {
            openapi_route(py, state, app_config, document.bind(py))
        }
        ServedOpenapi::Failed(err) => failed_openapi_route(state, err),
    };
    let mut taken = AHashSet::new();
    app = add_docs_route(app, state, &mut taken, openapi_path, &route);
    let openapi_url = app_config.openapi_url.as_deref().unwrap_or(openapi_path);
    let spec_url = format!("{ROOT_PATH_SLOT}{openapi_url}");
    let title = &app_config.title;
    if let Some(path) = &paths.docs {
        match swagger_html(py, app_config, &spec_url) {
            Ok(html) => app = html_route(app, state, &mut taken, path, &html),
            Err(err) => log_python_error(py, "Swagger UI page setup failed", &err),
        }
    }
    if let Some(path) = &paths.oauth2_redirect {
        app = html_route(app, state, &mut taken, path, docs::OAUTH2_REDIRECT_HTML);
    }
    if let Some(path) = &paths.redoc {
        let html = docs::redoc_page(
            &spec_url,
            &format!("{title} - ReDoc"),
            docs::REDOC_JS_URL,
            docs::FAVICON_URL,
            true,
        );
        app = html_route(app, state, &mut taken, path, &html);
    }
    if let Some(path) = &app_config.scalar_url {
        let html = include_str!("../../../static/scalar.html").replace(DOCS_SPEC_URL, &spec_url);
        app = html_route(app, state, &mut taken, path, &html);
    }
    if let Some(path) = &app_config.elements_url {
        let html = include_str!("../../../static/elements.html").replace(DOCS_SPEC_URL, &spec_url);
        app = html_route(app, state, &mut taken, path, &html);
    }
    register_metrics_endpoint(app, app_config, &taken)
}

/// The root path that FastAPI's docs routes read from the scope: the `root_path` of the app,
/// else the root path of the request. `None` when it is the startup one, which the
/// prepared document and pages already use.
fn request_root_path<'a>(state: &AppState, mount: Option<&'a AsgiMount>) -> Option<&'a str> {
    let root_path = mount?.root_path.trim_end_matches('/');
    (state.root_path.is_empty() && root_path != startup_root_path(state)).then_some(root_path)
}

/// The root path of the app at startup: its `root_path`, else its mount path.
fn startup_root_path(state: &AppState) -> &str {
    if state.root_path.is_empty() {
        &state.mount_prefix
    } else {
        &state.root_path
    }
}

/// The `/openapi.json` route. Like FastAPI, the root path is listed first in `servers`.
fn openapi_route(
    py: Python<'_>,
    state: &'static AppState,
    app_config: &FastrAPI,
    openapi: &Bound<'_, PyAny>,
) -> MethodRouter {
    let mut body = Vec::new();
    let document = match write_py_json(py, openapi, &mut body) {
        Ok(()) => serde_json::from_slice::<Value>(&body).ok(),
        Err(err) => {
            log_python_error(py, "The OpenAPI document is not JSON", &err);
            None
        }
    };
    let root_path_in_servers = app_config.root_path_in_servers;
    let document = document.map(|document| {
        let rooted = root_path_in_servers
            .then(|| with_root_path_server(&document, startup_root_path(state)))
            .flatten();
        Arc::new(rooted.unwrap_or(document))
    });
    let body = document
        .as_deref()
        .and_then(|document| serde_json::to_vec(document).ok())
        .map(Bytes::from);
    docs_get(state, move |mount: Option<Extension<AsgiMount>>| {
        let rooted = request_root_path(state, mount.as_deref())
            .filter(|_| root_path_in_servers)
            .zip(document.as_deref())
            .and_then(|(root_path, document)| with_root_path_server(document, root_path))
            .map(|document| serde_json::to_vec(&document).ok().map(Bytes::from));
        let body = rooted.unwrap_or_else(|| body.clone());
        async move { openapi_response(body) }
    })
}

/// The `/openapi.json` route of a document that cannot be made: like the exception of
/// FastAPI's route, the error is logged and gives a 500 response for each request.
fn failed_openapi_route(state: &'static AppState, err: Arc<PyErr>) -> MethodRouter {
    docs_get(state, move || {
        let response = Python::attach(|py| {
            log_python_error(py, "OpenAPI document error", &err);
            server_error_response(py, &err, None)
        });
        async move { response }
    })
}

fn openapi_response(body: Option<Bytes>) -> Response {
    body.map_or_else(
        || StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        |body| json_body(StatusCode::OK, body),
    )
}

/// The Swagger UI page of the app, with the current settings of the app.
fn swagger_html(py: Python<'_>, app_config: &FastrAPI, spec_url: &str) -> PyResult<String> {
    let oauth2_redirect_url = app_config
        .swagger_ui_oauth2_redirect_url
        .as_deref()
        .map(|url| format!("{ROOT_PATH_SLOT}{url}"));
    let page = docs::SwaggerPage {
        openapi_url: spec_url,
        title: &format!("{} - Swagger UI", app_config.title),
        swagger_js_url: docs::SWAGGER_JS_URL,
        swagger_css_url: docs::SWAGGER_CSS_URL,
        swagger_favicon_url: docs::FAVICON_URL,
        oauth2_redirect_url: oauth2_redirect_url.as_deref(),
        init_oauth: app_config
            .swagger_ui_init_oauth
            .as_ref()
            .map(|init| init.bind(py)),
        swagger_ui_parameters: app_config
            .swagger_ui_parameters
            .as_ref()
            .map(|params| params.bind(py)),
    };
    docs::swagger_ui_page(py, &page)
}

/// A docs route answers `GET` and `HEAD`, and any other method with FastAPI's 405.
fn docs_get<H, T>(state: &'static AppState, handler: H) -> MethodRouter
where
    H: Handler<T, ()>,
    T: 'static,
{
    let allowed = HttpMethod::GET.bit() | HttpMethod::HEAD.bit();
    get(handler).fallback(move |req: Request| async move {
        // like Starlette, a route of the app for another method on the path still matches.
        if let Some(router) = state.router.get().copied()
            && has_method_route(router, state, &req)
        {
            return dispatch_or_not_found(router, state, req)
                .await
                .unwrap_or_else(|_| not_found_response());
        }
        let response = method_not_allowed_response(state, &req, allowed);
        finish_method_not_allowed(response, allowed).await
    })
}

/// A docs page. `template` has the root path slot, which the startup root path fills once.
fn html_route(
    app: Router,
    state: &'static AppState,
    taken: &mut AHashSet<String>,
    path: &str,
    template: &str,
) -> Router {
    let page = Bytes::from(template.replace(ROOT_PATH_SLOT, startup_root_path(state)));
    let template: Option<Arc<str>> = template.contains(ROOT_PATH_SLOT).then(|| template.into());
    let route = docs_get(state, move |mount: Option<Extension<AsgiMount>>| {
        let html = template
            .as_deref()
            .zip(request_root_path(state, mount.as_deref()))
            .map_or_else(
                || page.clone(),
                |(template, root_path)| Bytes::from(template.replace(ROOT_PATH_SLOT, root_path)),
            );
        async move { Html(html) }
    });
    add_docs_route(app, state, taken, path, &route)
}

/// Adds a docs route on `path` and on the same path under the root path. Like Starlette,
/// which matches in order, a path that an earlier docs route took keeps that route.
fn add_docs_route(
    app: Router,
    state: &AppState,
    taken: &mut AHashSet<String>,
    path: &str,
    route: &MethodRouter,
) -> Router {
    root_paths(state, path)
        .into_iter()
        .filter(|path| taken.insert(path.clone()))
        .fold(app, |app, path| app.route(&path, route.clone()))
}

/// A docs path, and the same path under the app's `root_path`, which FastAPI serves too.
pub(super) fn root_paths(state: &AppState, path: &str) -> Vec<String> {
    let mut paths = vec![path.to_owned()];
    if !state.root_path.is_empty() {
        paths.push(format!("{}{path}", state.root_path));
    }
    paths
}

fn register_metrics_endpoint(
    mut app: Router,
    app_config: &FastrAPI,
    taken: &AHashSet<String>,
) -> PyResult<Router> {
    if let Some(config) = &app_config.prometheus_config
        && !taken.contains(&config.metrics_path)
    {
        let handle = prometheus_handle()?;
        app = app.route(
            &config.metrics_path,
            get(move || {
                let handle = handle.clone();
                async move { handle.render() }
            }),
        );
    }

    Ok(app)
}
