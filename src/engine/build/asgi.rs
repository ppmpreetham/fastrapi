//! The ASGI entry point of a built app: it serves the HTTP, WebSocket and lifespan calls of
//! an ASGI server with the native router of the app.

use crate::engine::deferred::take_request_work;
use crate::engine::server::asgi_app::AsgiApp;
use crate::engine::server::websocket::{AsgiSocket, WebSocketOutcome};
use axum::body::Body;
use axum::http::header::HOST;
use axum::http::{HeaderName, HeaderValue, Request, Version};
use fastrapi_core::path::is_url_host;
use fastrapi_http::asgi::{
    ResponseMessages, asgi_call, payload_too_large, send_response, send_response_as,
};
use fastrapi_http::background::AfterResponse;
use fastrapi_http::exceptions::UnhandledError;
use fastrapi_http::request::input::{
    AppRootPath, AsgiCaller, AsgiMount, CallerScheme, ScopeAddress,
};
use fastrapi_runtime::blocking::run_python;
use fastrapi_runtime::py_bridge::{self, TaskLocals};
use fastrapi_runtime::server_state::on_caller_loop;
use pyo3::exceptions::{PyAssertionError, PyKeyError, PyRuntimeError, PyValueError};
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict, PySequence, PyString};
use std::sync::Arc;
use tower::ServiceExt;

/// Serves one ASGI call with the ASGI app of an app. Like FastAPI, the coroutines of the call run on
/// the loop of the caller.
pub(crate) fn call<'py>(
    asgi: Arc<AsgiApp>,
    scope: &Bound<'py, PyDict>,
    receive: Bound<'py, PyAny>,
    send: Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = scope.py();
    let locals = py_bridge::get_current_locals(py)?;
    let receive = receive.unbind();
    let send = send.unbind();
    let kind = scope
        .get_item(intern!(py, "type"))?
        .ok_or_else(|| PyKeyError::new_err("type"))?;
    match kind.cast::<PyString>()?.to_str()? {
        "http" => {
            let request = http_request(scope, "http")?;
            py_bridge::future_into_py_with_locals(
                py,
                locals.clone(),
                on_caller_loop(
                    Some(locals.clone()),
                    http(asgi, locals, request, receive, send),
                ),
            )
        }
        "websocket" => {
            let mut request = http_request(scope, "ws")?;
            // like FastAPI, the endpoint runs in the context of the ASGI caller.
            request
                .extensions_mut()
                .insert(py_bridge::RequestContext::capture(py)?);
            let denials = supports_denial_response(scope)?;
            let (socket, caller) = AsgiSocket::new(locals.clone(), receive, send);
            let session = py_bridge::future_into_py_with_locals(
                py,
                locals.clone(),
                on_caller_loop(Some(locals), websocket(asgi, socket, request, denials)),
            )?;
            caller.shield(session)
        }
        "lifespan" => py_bridge::future_into_py_with_locals(
            py,
            locals.clone(),
            on_caller_loop(Some(locals.clone()), lifespan(asgi, locals, receive, send)),
        ),
        _ => Err(PyAssertionError::new_err(())),
    }
}

/// The axum request of an HTTP or WebSocket scope, whose default scheme is `default_scheme`.
fn http_request<'py>(scope: &Bound<'py, PyDict>, default_scheme: &str) -> PyResult<Request<Body>> {
    let py = scope.py();
    let item = |key: &Bound<'py, PyString>| -> PyResult<Option<Bound<'py, PyAny>>> {
        Ok(scope.get_item(key)?.filter(|value| !value.is_none()))
    };
    let path = match item(intern!(py, "raw_path"))? {
        Some(raw) => raw.cast::<PyBytes>()?.as_bytes().to_vec(),
        None => item(intern!(py, "path"))?
            .ok_or_else(|| PyValueError::new_err("ASGI scope has no path"))?
            .extract::<String>()?
            .into_bytes(),
    };
    let root_path: String =
        item(intern!(py, "root_path"))?.map_or(Ok(String::new()), |root| root.extract())?;
    let mut target = route_path(&path, root_path.as_bytes()).to_vec();
    if let Some(query) = item(intern!(py, "query_string"))?
        .map(Bound::cast_into::<PyBytes>)
        .transpose()?
        .filter(|query| !query.as_bytes().is_empty())
    {
        target.push(b'?');
        target.extend_from_slice(query.as_bytes());
    }
    let method: String =
        item(intern!(py, "method"))?.map_or(Ok("GET".to_owned()), |method| method.extract())?;
    let version = match item(intern!(py, "http_version"))?
        .map(|version| version.extract::<String>())
        .transpose()?
        .as_deref()
    {
        Some("1.0") => Version::HTTP_10,
        Some("2" | "2.0") => Version::HTTP_2,
        _ => Version::HTTP_11,
    };
    let mut builder = Request::builder().method(method.as_str()).version(version);
    if let Some(headers) = item(intern!(py, "headers"))? {
        for pair in headers.try_iter()? {
            let (name, value) = pair?.extract::<(Bound<'py, PyBytes>, Bound<'py, PyBytes>)>()?;
            builder = builder.header(
                HeaderName::from_bytes(name.as_bytes())
                    .map_err(|err| PyValueError::new_err(err.to_string()))?,
                HeaderValue::from_bytes(value.as_bytes())
                    .map_err(|err| PyValueError::new_err(err.to_string()))?,
            );
        }
    }
    let has_url_host = builder
        .headers_ref()
        .and_then(|headers| headers.get(HOST))
        .and_then(|host| host.to_str().ok())
        .is_some_and(is_url_host);
    builder = builder.uri(target);
    if let Some(caller) = asgi_caller(scope, default_scheme, has_url_host)? {
        builder = builder.extension(caller);
    }
    if !root_path.is_empty() {
        // a scope without `app_root_path` is the top app, whose root path Starlette reads instead.
        let app_root_path = item(intern!(py, "app_root_path"))?
            .map(Bound::cast_into::<PyString>)
            .transpose()?
            .map_or(AppRootPath::Absent, |path| {
                AppRootPath::Caller(path.unbind())
            });
        builder = builder.extension(AsgiMount {
            root_path: root_path.into_boxed_str(),
            path: String::from_utf8_lossy(&path).into(),
            app_root_path,
            router: item(intern!(py, "router"))?.map(Bound::unbind),
        });
    }
    builder
        .body(Body::empty())
        .map_err(|err| PyValueError::new_err(err.to_string()))
}

/// What the scope says about the connection beyond its headers: its `client`, a scheme
/// other than `default_scheme` (`https`, `wss`), and, without a valid `Host` header, its `server`.
fn asgi_caller(
    scope: &Bound<'_, PyDict>,
    default_scheme: &str,
    has_url_host: bool,
) -> PyResult<Option<AsgiCaller>> {
    let py = scope.py();
    let item = |key| -> PyResult<Option<Bound<'_, PyAny>>> {
        Ok(scope.get_item(key)?.filter(|value| !value.is_none()))
    };
    let client = item(intern!(py, "client"))?.and_then(|client| scope_address(&client));
    let scheme = item(intern!(py, "scheme"))?
        .map(Bound::cast_into::<PyString>)
        .transpose()?
        .filter(|scheme| scheme.to_str().is_ok_and(|scheme| scheme != default_scheme))
        .map(CallerScheme::new);
    let server = if has_url_host {
        None
    } else {
        item(intern!(py, "server"))?.and_then(|server| scope_address(&server))
    };
    Ok(
        (client.is_some() || scheme.is_some() || server.is_some()).then_some(AsgiCaller {
            client,
            scheme,
            server,
        }),
    )
}

/// A `(host, port)` pair of a scope, which can be any sequence of two items, like the list
/// that Starlette's `TestClient` gives.
fn scope_address(value: &Bound<'_, PyAny>) -> Option<ScopeAddress> {
    let pair = value.cast::<PySequence>().ok()?;
    if pair.len().ok()? != 2 {
        return None;
    }
    let host = pair.get_item(0).ok()?.extract::<String>().ok()?;
    let port = pair.get_item(1).ok()?.extract::<u16>().ok()?;
    Some((host.into_boxed_str(), port))
}

fn route_path<'a>(path: &'a [u8], root_path: &[u8]) -> &'a [u8] {
    match path.strip_prefix(root_path) {
        Some([]) if !root_path.is_empty() => b"/",
        Some(rest) if !root_path.is_empty() && rest.first() == Some(&b'/') => rest,
        _ => path,
    }
}

async fn http(
    asgi: Arc<AsgiApp>,
    locals: TaskLocals,
    mut request: Request<Body>,
    receive: Py<PyAny>,
    send: Py<PyAny>,
) -> PyResult<()> {
    let Some(body) = asgi.receive_body(&locals, &receive).await? else {
        return send_response(&locals, &send, payload_too_large()).await;
    };
    *request.body_mut() = Body::from(body);
    let mut response = match asgi.router().oneshot(request).await {
        Ok(response) => response,
        Err(never) => match never {},
    };
    let unhandled = response.extensions_mut().remove::<UnhandledError>();
    let deferred = take_request_work(&response);
    send_response(&locals, &send, response).await?;
    if let Some(work) = deferred {
        work.run().await?;
    }
    unhandled.map_or(Ok(()), |UnhandledError(err)| {
        Err(Python::attach(|py| err.clone_ref(py)))
    })
}

fn supports_denial_response(scope: &Bound<'_, PyDict>) -> PyResult<bool> {
    let py = scope.py();
    Ok(scope
        .get_item(intern!(py, "extensions"))?
        .and_then(|extensions| extensions.cast_into::<PyDict>().ok())
        .is_some_and(|extensions| {
            extensions
                .contains(intern!(py, "websocket.http.response"))
                .unwrap_or(false)
        }))
}

async fn websocket(
    asgi: Arc<AsgiApp>,
    socket: AsgiSocket,
    mut request: Request<Body>,
    denials: bool,
) -> PyResult<()> {
    socket.receive().await?;
    request.extensions_mut().insert(socket.clone());
    let mut response = match asgi.router().oneshot(request).await {
        Ok(response) => response,
        Err(never) => match never {},
    };
    match response.extensions_mut().remove::<WebSocketOutcome>() {
        Some(WebSocketOutcome::Handled) => Ok(()),
        Some(WebSocketOutcome::Denied) if denials => {
            send_response_as(
                socket.locals(),
                socket.send_callable(),
                response,
                ResponseMessages::WebSocketDenial,
            )
            .await
        }
        Some(WebSocketOutcome::Close(code, reason)) => socket.close(code, &reason).await,
        _ => socket.close(1000, "").await,
    }
}

async fn lifespan(
    asgi: Arc<AsgiApp>,
    locals: TaskLocals,
    receive: Py<PyAny>,
    send: Py<PyAny>,
) -> PyResult<()> {
    let mut entered = None;
    loop {
        match message_type(&locals, &receive).await?.as_str() {
            "lifespan.startup" => {
                // the state of an earlier startup is cleared before the new startup sets its state.
                drop(entered.take());
                let app = asgi.clone();
                let started = run_python(move |py| app.startup(py))
                    .await
                    .map_err(|panic| PyRuntimeError::new_err(panic.to_string()))?;
                match started {
                    Ok(lifespan) => {
                        entered = lifespan;
                        reply(&locals, &send, "lifespan.startup.complete", None).await?;
                    }
                    Err(err) => {
                        reply(&locals, &send, "lifespan.startup.failed", Some(&err)).await?;
                        return Err(err);
                    }
                }
            }
            "lifespan.shutdown" => {
                let app = asgi.clone();
                let entered = entered.take();
                let stopped = run_python(move |py| app.shutdown(py, entered))
                    .await
                    .map_err(|panic| PyRuntimeError::new_err(panic.to_string()))?;
                asgi.flush_telemetry();
                return match stopped {
                    Ok(()) => reply(&locals, &send, "lifespan.shutdown.complete", None).await,
                    Err(err) => {
                        reply(&locals, &send, "lifespan.shutdown.failed", Some(&err)).await?;
                        Err(err)
                    }
                };
            }
            _ => return Ok(()),
        }
    }
}

async fn message_type(locals: &TaskLocals, receive: &Py<PyAny>) -> PyResult<String> {
    let message =
        Python::attach(|py| py_bridge::into_future_with_locals(locals, receive.bind(py).call0()?))?
            .await?;
    Python::attach(|py| message.bind(py).get_item(intern!(py, "type"))?.extract())
}

async fn reply(
    locals: &TaskLocals,
    send: &Py<PyAny>,
    kind: &str,
    error: Option<&PyErr>,
) -> PyResult<()> {
    let message = Python::attach(|py| -> PyResult<Py<PyAny>> {
        let message = PyDict::new(py);
        message.set_item(intern!(py, "type"), kind)?;
        if let Some(error) = error {
            message.set_item(intern!(py, "message"), error.value(py).str()?)?;
        }
        Ok(message.into_any().unbind())
    })?;
    asgi_call(locals, send, message).await
}
