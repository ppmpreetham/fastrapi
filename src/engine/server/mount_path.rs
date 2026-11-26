//! Starlette's `Mount` matching for the apps and directories that `app.mount()` attaches.
//! axum's `nest_service` also serves the mount path itself and joins the slashes after it,
//! so these functions give the requests their Starlette form.

use super::routes::request_scheme;
use axum::extract::{OriginalUri, Request};
use axum::http::header::{HOST, LOCATION};
use axum::http::{HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};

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
