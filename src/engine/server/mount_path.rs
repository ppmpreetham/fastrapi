//! Starlette's `Mount` matching for the apps and directories that `app.mount()` attaches.
//! axum's `nest_service` also serves the mount path itself and joins the slashes after it,
//! so these functions give the requests their Starlette form.

use super::responses::request_scheme;
use axum::Router;
use axum::extract::{OriginalUri, Request};
use axum::http::header::{HOST, LOCATION};
use axum::http::{HeaderValue, StatusCode, Uri};
use axum::middleware::map_request;
use axum::response::{IntoResponse, Response};
use std::convert::Infallible;
use tower::{Layer, Service};

/// The 307 redirect of `request` to `path`, with the query of the request. With a `Host`
/// header the location is an absolute URL, as Starlette's `RedirectResponse` gives it.
pub(crate) fn temporary_redirect(request: &Request, path: &str) -> Option<Response> {
    let host = request
        .headers()
        .get(HOST)
        .and_then(|value| value.to_str().ok());
    let mut location = host.map_or_else(
        || path.to_owned(),
        |host| format!("{}://{host}{path}", request_scheme(request)),
    );
    if let Some(query) = request.uri().query() {
        location.push('?');
        location.push_str(query);
    }
    let location = HeaderValue::from_str(&location).ok()?;
    Some((StatusCode::TEMPORARY_REDIRECT, [(LOCATION, location)]).into_response())
}

/// Like Starlette's `Mount`, which only matches `{path}/...`, a request for the mount path
/// itself is redirected to `{path}/` when the parent app redirects slashes. Inside the
/// nested service such a request has the path `/`, and its original path has no end slash.
pub(crate) fn mount_path_redirect(request: &Request, redirect_slashes: bool) -> Option<Response> {
    if !redirect_slashes || request.uri().path() != "/" {
        return None;
    }
    let original = request.extensions().get::<OriginalUri>()?.path();
    if original.ends_with('/') {
        return None;
    }
    temporary_redirect(request, &format!("{original}/"))
}

/// Like Starlette's `Mount`, the mounted app sees all of the path after the mount path:
/// `/m//i` gives `//i`, where axum's `nest_service` gives `/i`.
pub(crate) fn keep_mounted_slashes(request: &mut Request) {
    let Some(original) = request.extensions().get::<OriginalUri>() else {
        return;
    };
    let original = original.path();
    let Some(head) = original
        .strip_suffix(request.uri().path())
        .filter(|head| head.ends_with('/'))
    else {
        return;
    };
    let tail = &original[head.trim_end_matches('/').len()..];
    let path_and_query = match request.uri().query() {
        Some(query) => format!("{tail}?{query}"),
        None => tail.to_owned(),
    };
    if let Ok(uri) = Uri::try_from(path_and_query) {
        *request.uri_mut() = uri;
    }
}

#[inline]
pub(crate) fn is_root_mount(path: &str) -> bool {
    path == "/"
}

/// Mounts `service` at `path`. axum cannot nest at the root, so a mount at `/` becomes the
/// fallback of `app`; the server keeps such a router for the requests that no route matches.
/// Like Starlette's `Mount`, a request for `path` itself redirects to `{path}/` when the
/// app redirects slashes.
pub(crate) fn mount_service<S>(
    app: Router,
    path: &str,
    service: S,
    redirect_slashes: bool,
) -> Router
where
    S: Service<Request, Error = Infallible> + Clone + Send + Sync + 'static,
    S::Response: IntoResponse,
    S::Future: Send + 'static,
{
    if is_root_mount(path) {
        return app.fallback_service(service);
    }
    let guarded = map_request(move |request: Request| {
        let redirect = mount_path_redirect(&request, redirect_slashes);
        async move { redirect.map_or(Ok(request), Err) }
    })
    .layer(service);
    app.nest_service(path, guarded)
}
