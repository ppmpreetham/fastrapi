//! This module builds the ASGI scope of a WebSocket connection, with the keys that uvicorn and
//! Starlette's router give it.

use super::input::RequestInput;
use super::scope::{
    complete_scope, decode_path, header_list, path_params, request_state, set_caller_items,
    set_mount_items,
};
use axum::http::header::SEC_WEBSOCKET_PROTOCOL;
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict, PyList};

/// Builds the scope of a WebSocket connection to `route`, an `APIWebSocketRoute` of `app`.
/// The path and the path parameters are decoded, and `raw_path` keeps the path as sent.
pub fn websocket_scope<'py>(
    py: Python<'py>,
    input: &RequestInput<'_>,
    app: &Bound<'py, PyAny>,
    route: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyDict>> {
    let scope = PyDict::new(py);
    scope.set_item(intern!(py, "type"), intern!(py, "websocket"))?;
    let asgi = PyDict::new(py);
    asgi.set_item(intern!(py, "version"), intern!(py, "3.0"))?;
    asgi.set_item(intern!(py, "spec_version"), intern!(py, "2.4"))?;
    scope.set_item(intern!(py, "asgi"), asgi)?;
    scope.set_item(intern!(py, "scheme"), intern!(py, "ws"))?;
    let mount = input.mount();
    let raw_path = mount.map_or(input.path, |mount| &mount.path);
    scope.set_item(intern!(py, "path"), decode_path(raw_path))?;
    scope.set_item(
        intern!(py, "raw_path"),
        PyBytes::new(py, raw_path.as_bytes()),
    )?;
    if let Some(mount) = mount {
        set_mount_items(&scope, mount)?;
    }
    // starlette's router sets itself unless an outer router came first.
    if mount.is_none_or(|mount| mount.router.is_none()) {
        scope.set_item(intern!(py, "router"), app.getattr(intern!(py, "router"))?)?;
    }
    scope.set_item(
        intern!(py, "query_string"),
        PyBytes::new(py, input.query_string.as_bytes()),
    )?;
    scope.set_item(intern!(py, "headers"), header_list(py, input)?)?;
    scope.set_item(intern!(py, "subprotocols"), subprotocols(py, input)?)?;
    let extensions = PyDict::new(py);
    extensions.set_item(intern!(py, "websocket.http.response"), PyDict::new(py))?;
    scope.set_item(intern!(py, "extensions"), extensions)?;
    scope.set_item(intern!(py, "path_params"), path_params(py, input)?)?;
    scope.set_item(intern!(py, "app"), app)?;
    scope.set_item(intern!(py, "route"), route)?;
    scope.set_item(
        intern!(py, "endpoint"),
        route.getattr(intern!(py, "endpoint"))?,
    )?;
    // uvicorn gives each connection a copy of the lifespan state, an empty one without it.
    let state = input
        .server()
        .and_then(|server| server.lifespan_state(py))
        .map_or_else(
            || Ok(PyDict::new(py).into_any()),
            |state| request_state(state.bind(py)),
        )?;
    scope.set_item(intern!(py, "state"), state)?;
    match input.asgi_caller() {
        Some(caller) => set_caller_items(&scope, caller)?,
        None => scope.set_item(intern!(py, "client"), input.peer_client())?,
    }
    complete_scope(scope.as_any(), input.server_addr())?;
    Ok(scope)
}

/// The subprotocols that the client offers in its `Sec-WebSocket-Protocol` headers.
fn subprotocols<'py>(py: Python<'py>, input: &RequestInput<'_>) -> PyResult<Bound<'py, PyList>> {
    let subprotocols = PyList::empty(py);
    for value in input.get_header_values(SEC_WEBSOCKET_PROTOCOL.as_str()) {
        for subprotocol in value
            .split(',')
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            subprotocols.append(subprotocol)?;
        }
    }
    Ok(subprotocols)
}
