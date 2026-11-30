//! The WebSocket support of the server.
//! It accepts WebSocket connections, matches the path parameters and moves messages between the socket and the Python handler.

use crate::engine::executor::{build_request_input_from_parts, schedule_python_coroutine};
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use fastrapi_core::params::PathParamRange;
use fastrapi_routing::dependencies::{self, execute_teardowns_async};
use fastrapi_routing::params::ParsedParameter;
use fastrapi_routing::request_data::{Errors, request_param_value};
use fastrapi_routing::route::WebSocketInjections;
use fastrapi_runtime::py_bridge;
use fastrapi_runtime::py_bridge::RequestContext;
use fastrapi_runtime::server_state::EventLoop;
use fastwebsockets::{
    FragmentCollectorRead, Frame, OpCode, Payload, WebSocketError, WebSocketWrite, upgrade,
};
use hyper::upgrade::Upgraded;
use hyper_util::rt::TokioIo;
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::types::{IntoPyDict, PyDict, PyList, PyString};
use std::sync::Arc;
use tokio::io::{ReadHalf, WriteHalf};
use tokio::sync::{mpsc, oneshot};
use tracing::error;

#[derive(Debug, thiserror::Error)]
pub(crate) enum SocketPumpError {
    #[error("WebSocket Error: {0}")]
    WebSocket(#[from] fastwebsockets::WebSocketError),
    #[error("Python Error: {0}")]
    Python(#[from] PyErr),
}

use super::asgi_websocket::AsgiSocket;
use crate::engine::exception_dispatch::find_handler;
use axum::extract::{FromRequestParts, Request};
use axum::http::StatusCode;
use axum::http::header::{HOST, UPGRADE};
use axum::http::request::Parts;
use fastrapi_core::path::host_without_port;
use fastrapi_http::exceptions::{
    PyWebSocketDisconnect, request_validation_error_type, websocket_validation_error,
    websocket_validation_error_type,
};
use fastrapi_http::request::{PyHTTPConnection, request_state};
use fastrapi_http::request_input::{AsgiMount, RequestInput};
use fastrapi_http::websocket::PyWebSocket;
use fastrapi_http::websocket::{WSDecision, WSMessage};
use fastrapi_pyutil::json::py_any_to_json;
use fastrapi_runtime::tokio_runtime::PYTHON_RUNTIME;
use parking_lot::Mutex;
use smallvec::SmallVec;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

#[derive(Clone)]
pub(crate) struct WsRouteState {
    pub(crate) handler: Arc<Py<PyAny>>,
    pub(crate) websocket_arg: Option<Py<PyString>>,
    pub(crate) injected: WebSocketInjections,
    pub(crate) app: Py<PyAny>,
    /// the `APIWebSocketRoute` that `scope["route"]` holds.
    pub(crate) route: Py<PyAny>,
    pub(crate) params: Arc<[ParsedParameter]>,
    pub(crate) deps: Arc<Vec<dependencies::DependencyNode>>,
    pub(crate) layout: WsPathLayout,
    pub(crate) param_names: Arc<[Arc<str>]>,
    pub(crate) event_loop: EventLoop,
    pub(crate) dependency_overrides: Option<Py<PyAny>>,
    pub(crate) override_cache: Arc<dependencies::OverrideCache>,
    pub(crate) host: Option<Box<str>>,
}

/// Whether `request` opens a WebSocket: an `Upgrade: websocket` request, or a WebSocket
/// scope of the ASGI entry point. Like Starlette, a WebSocket route does not match another request.
#[inline]
pub(crate) fn is_websocket_request(request: &Request) -> bool {
    request.extensions().get::<AsgiSocket>().is_some()
        || request
            .headers()
            .get(UPGRADE)
            .is_some_and(|value| value.as_bytes().eq_ignore_ascii_case(b"websocket"))
}

/// Where a WebSocket connection's messages travel: a native socket or ASGI callables.
pub(crate) enum WsTransport {
    Native(upgrade::IncomingUpgrade),
    Asgi(AsgiSocket),
}

impl WsTransport {
    async fn take(parts: &mut Parts) -> Result<Self, StatusCode> {
        if let Some(socket) = parts.extensions.remove::<AsgiSocket>() {
            return Ok(Self::Asgi(socket));
        }
        upgrade::IncomingUpgrade::from_request_parts(parts, &())
            .await
            .map(Self::Native)
    }
}

/// How the ASGI entry point finishes a WebSocket request after the handler returns.
#[derive(Clone)]
pub(crate) enum WebSocketOutcome {
    Handled,
    Close(u16, String),
    Denied,
}

pub(crate) fn with_outcome(mut response: Response, outcome: WebSocketOutcome) -> Response {
    response.extensions_mut().insert(outcome);
    response
}

/// Sends messages to a WebSocket client and pumps them between the client and the handler.
pub(crate) trait SessionIo {
    /// Moves messages both ways until either side closes.
    fn pump(
        &mut self,
        tx_to_python: mpsc::Sender<WSMessage>,
        rx_from_python: &mut mpsc::Receiver<WSMessage>,
    ) -> impl Future<Output = Result<(), SocketPumpError>> + Send;

    /// Sends one message to the client.
    fn send(
        &mut self,
        message: WSMessage,
    ) -> impl Future<Output = Result<(), SocketPumpError>> + Send;
}

struct NativeSocket {
    reader: Option<SocketReader>,
    writer: SocketWriter,
}

impl SessionIo for NativeSocket {
    async fn pump(
        &mut self,
        tx_to_python: mpsc::Sender<WSMessage>,
        rx_from_python: &mut mpsc::Receiver<WSMessage>,
    ) -> Result<(), SocketPumpError> {
        match self.reader.take() {
            Some(reader) => socket_pump(reader, &self.writer, tx_to_python, rx_from_python).await,
            None => Ok(()),
        }
    }

    async fn send(&mut self, message: WSMessage) -> Result<(), SocketPumpError> {
        let (frame, _) = message_frame(message);
        Ok(self.writer.lock().await.write_frame(frame).await?)
    }
}

pub(crate) async fn ws_host_handler(
    State(routes): State<Arc<[Arc<WsRouteState>]>>,
    request: Request,
) -> Response {
    let host = request
        .headers()
        .get(HOST)
        .and_then(|value| value.to_str().ok())
        .map(host_without_port);
    let route = routes.iter().find(|route| {
        route
            .host
            .as_deref()
            .is_none_or(|expected| host == Some(expected))
    });
    match route {
        Some(route) => ws_handler(State(route.clone()), request).await,
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Runs a WebSocket connection in its own `contextvars` context: the context of the ASGI caller
/// when there is one, as FastAPI runs the endpoint in the caller's task.
pub(crate) async fn ws_handler(
    State(route): State<Arc<WsRouteState>>,
    request: Request,
) -> Response {
    let context = request.extensions().get::<RequestContext>().cloned();
    py_bridge::scoped_request_loop(route.event_loop, context, ws_session(route, request)).await
}

async fn ws_session(route: Arc<WsRouteState>, request: Request) -> Response {
    let (mut parts, _) = request.into_parts();
    let ws = match WsTransport::take(&mut parts).await {
        Ok(ws) => ws,
        Err(status) => return status.into_response(),
    };
    let (tx_to_rust, rx_from_python) = mpsc::channel::<WSMessage>(1024);
    let (tx_to_python, rx_from_rust) = mpsc::channel::<WSMessage>(1024);
    let (decision_tx, mut decision_rx) = oneshot::channel();

    let param_ranges = match_path_params(&route, parts.uri.path());
    let request_input =
        build_request_input_from_parts(&parts, &param_ranges, &route.param_names, route.event_loop);

    let plan = match Python::attach(|py| {
        dependencies::request_plan(
            py,
            &route.deps,
            route.dependency_overrides.as_ref(),
            &route.param_names,
            &route.override_cache,
        )
    }) {
        Ok(plan) => plan,
        Err(error) => {
            error!("WebSocket dependency plan error: {error}");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    let py_ws_obj = match Python::attach(|py| {
        let connection = PyHTTPConnection::from_scope(
            build_scope(py, &parts, &request_input, &route)?.into_any(),
            py.None(),
        );
        Py::new(
            py,
            PyClassInitializer::from(connection).add_subclass(PyWebSocket {
                tx: tx_to_rust,
                rx: Arc::new(Mutex::new(Some(rx_from_rust))),
                is_connected: Arc::new(AtomicBool::new(true)),
                decision: Arc::new(Mutex::new(Some(decision_tx))),
                handshake_state: Arc::new(AtomicU8::new(0)),
                connect_delivered: Arc::new(AtomicBool::new(false)),
                denial: Arc::new(Mutex::new(None)),
            }),
        )
    }) {
        Ok(websocket) => websocket,
        Err(error) => {
            error!("WebSocket setup error: {error}");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    let websocket_arg = Python::attach(|py| py_ws_obj.clone_ref(py).into_any());

    let (dependency_results, teardowns) = match dependencies::execute_dependencies(
        route.event_loop,
        plan.nodes(),
        &request_input,
        Some(websocket_arg),
    )
    .await
    {
        Ok(result) => result,
        Err(error) => {
            let error = Python::attach(|py| websocket_error(py, error));
            return rejected(&route, &py_ws_obj, error, &mut decision_rx, None).await;
        }
    };

    let mut python_handler_future = match Python::attach(|py| {
        let kwargs = PyDict::new(py);
        for (name, value) in dependency_results {
            kwargs.set_item(name.bind(py), value.bind(py))?;
        }
        let mut errors = Errors::new(py);
        for param in route.params.iter() {
            if let Some(value) = request_param_value(py, param, &request_input, &mut errors)? {
                kwargs.set_item(param.name_py.bind(py), value)?;
            }
        }
        if let Some(errors) = errors.into_list()? {
            return Ok(Err(websocket_validation_error(py, errors.into_any())));
        }
        route.injected.fill(&kwargs, py_ws_obj.bind(py).as_any())?;

        let coroutine = if let Some(name) = &route.websocket_arg {
            kwargs.set_item(name.bind(py), py_ws_obj.clone_ref(py))?;
            route.handler.bind(py).call((), Some(&kwargs))?
        } else {
            route
                .handler
                .bind(py)
                .call((py_ws_obj.clone_ref(py),), Some(&kwargs))?
        };

        let fut: py_bridge::PyTaskFuture =
            schedule_python_coroutine(py, route.event_loop, coroutine)?;

        Ok::<_, PyErr>(Ok(fut))
    }) {
        Ok(Ok(value)) => value,
        Ok(Err(error)) | Err(error) => {
            return rejected(&route, &py_ws_obj, error, &mut decision_rx, Some(teardowns)).await;
        }
    };

    let handshake = tokio::select! {
        decision = &mut decision_rx => Handshake::Decision(decision.ok()),
        result = &mut python_handler_future => Handshake::Finished(result),
    };
    let (decision, handler_run) = match handshake {
        Handshake::Decision(Some(decision)) => {
            (decision, HandlerRun::Running(python_handler_future))
        }
        Handshake::Decision(None) => {
            // Cancel the handler before its dependencies are torn down under it.
            drop(python_handler_future);
            execute_teardowns_async(route.event_loop, teardowns, None).await;
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        Handshake::Finished(Err(error)) => {
            return rejected(&route, &py_ws_obj, error, &mut decision_rx, Some(teardowns)).await;
        }
        Handshake::Finished(Ok(value)) => {
            let Ok(decision) = decision_rx.try_recv() else {
                error!("Python websocket handler returned before handshake");
                execute_teardowns_async(route.event_loop, teardowns, None).await;
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            };
            (decision, HandlerRun::Finished(Ok(value)))
        }
    };

    match decision {
        WSDecision::Reject(code, reason) => {
            execute_teardowns_async(route.event_loop, teardowns, None).await;
            with_outcome(
                StatusCode::FORBIDDEN.into_response(),
                WebSocketOutcome::Close(code, reason),
            )
        }
        WSDecision::Deny(response) => {
            execute_teardowns_async(route.event_loop, teardowns, None).await;
            with_outcome(response, WebSocketOutcome::Denied)
        }
        WSDecision::Accept(headers) => {
            let session = Session {
                websocket: py_ws_obj,
                handler_run,
                teardowns,
                route: Arc::clone(&route),
                tx_to_python,
                rx_from_python,
            };
            match ws {
                WsTransport::Native(ws) => {
                    let upgraded = ws.upgrade();
                    let context = Python::attach(py_bridge::request_context);
                    let (Ok((mut response, fut)), Ok(context)) = (upgraded, context) else {
                        session.abandon().await;
                        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                    };
                    response.headers_mut().extend(headers);
                    // the connection task keeps the context of the handshake.
                    let context = context.map(RequestContext::from_context);
                    PYTHON_RUNTIME.spawn(py_bridge::scoped_request_context(context, async move {
                        if let Err(error) = handle_connection(fut, session).await {
                            error!("WebSocket error: {error}");
                        }
                    }));
                    response.into_response()
                }
                WsTransport::Asgi(socket) => {
                    if let Err(error) = socket.accept(&headers).await {
                        error!("WebSocket accept error: {error}");
                        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                    }
                    if let Err(error) = session.run(socket).await {
                        error!("WebSocket error: {error}");
                    }
                    with_outcome(StatusCode::OK.into_response(), WebSocketOutcome::Handled)
                }
            }
        }
    }
}

/// An accepted connection: the handler, its dependency cleanup and the message channels.
struct Session {
    websocket: Py<PyWebSocket>,
    handler_run: HandlerRun,
    teardowns: dependencies::TeardownTasks,
    route: Arc<WsRouteState>,
    tx_to_python: mpsc::Sender<WSMessage>,
    rx_from_python: mpsc::Receiver<WSMessage>,
}

enum Handshake {
    Decision(Option<WSDecision>),
    Finished(PyResult<Py<PyAny>>),
}

enum HandlerRun {
    Running(py_bridge::PyTaskFuture),
    Finished(PyResult<Py<PyAny>>),
}

enum HandlerOutcome {
    Disconnected,
    Handled,
    Close(u16, String),
    Unhandled,
}

fastrapi_pyutil::cached_py_import!(
    STARLETTE_WEBSOCKET_EXCEPTION,
    "starlette.exceptions",
    "WebSocketException"
);

fn websocket_error(py: Python<'_>, error: PyErr) -> PyErr {
    let value = error.value(py);
    if !value
        .is_instance(request_validation_error_type(py))
        .unwrap_or(false)
    {
        return error;
    }
    match value.call_method0(pyo3::intern!(py, "errors")) {
        Ok(errors) => websocket_validation_error(py, errors),
        Err(err) => err,
    }
}

fn websocket_exception_close(py: Python<'_>, value: &Bound<'_, PyAny>) -> Option<(u16, String)> {
    let is_websocket_exception = STARLETTE_WEBSOCKET_EXCEPTION
        .get(py)
        .is_ok_and(|class| value.is_instance(class).unwrap_or(false));
    if !is_websocket_exception {
        return None;
    }
    let code = value
        .getattr(pyo3::intern!(py, "code"))
        .ok()?
        .extract::<u16>()
        .ok()?;
    let reason = value
        .getattr(pyo3::intern!(py, "reason"))
        .ok()
        .and_then(|reason| reason.extract::<Option<String>>().ok())
        .flatten()
        .unwrap_or_default();
    Some((code, reason))
}

async fn handle_error(
    route: &WsRouteState,
    websocket: &Py<PyWebSocket>,
    error: PyErr,
) -> HandlerOutcome {
    let pending = Python::attach(|py| -> Result<py_bridge::PyTaskFuture, HandlerOutcome> {
        let value = error.value(py);
        if value.is_instance_of::<PyWebSocketDisconnect>() {
            return Err(HandlerOutcome::Disconnected);
        }
        let handler = route
            .event_loop
            .exception_handlers()
            .and_then(|registry| find_handler(py, registry.bind(py), &error));
        let Some(handler) = handler else {
            if let Some(response) = fastrapi_http::exceptions::http_exception_response(value) {
                if let Err(err) = websocket.borrow(py).deny(py, response) {
                    error!("WebSocket denial response failed: {err}");
                }
                return Err(HandlerOutcome::Handled);
            }
            if let Some((code, reason)) = websocket_exception_close(py, value) {
                return Err(HandlerOutcome::Close(code, reason));
            }
            if value
                .is_instance(websocket_validation_error_type(py))
                .unwrap_or(false)
            {
                let reason = value
                    .call_method0(pyo3::intern!(py, "errors"))
                    .ok()
                    .and_then(|errors| simd_json::to_string(&py_any_to_json(py, &errors)).ok())
                    .unwrap_or_default();
                return Err(HandlerOutcome::Close(1008, reason));
            }
            error.print(py);
            return Err(HandlerOutcome::Unhandled);
        };
        match handler.call1((websocket.clone_ref(py), value)) {
            Ok(result)
                if result
                    .hasattr(pyo3::intern!(py, "__await__"))
                    .unwrap_or(false) =>
            {
                schedule_python_coroutine(py, route.event_loop, result).map_err(|error| {
                    error.print(py);
                    HandlerOutcome::Unhandled
                })
            }
            Ok(response) => {
                deny_with(websocket.bind(py), &response);
                Err(HandlerOutcome::Handled)
            }
            Err(handler_error) => {
                handler_error.print(py);
                Err(HandlerOutcome::Unhandled)
            }
        }
    });
    match pending {
        Ok(future) => match future.await {
            Ok(response) => {
                Python::attach(|py| deny_with(websocket.bind(py), response.bind(py)));
                HandlerOutcome::Handled
            }
            Err(error) => {
                Python::attach(|py| error.print(py));
                HandlerOutcome::Unhandled
            }
        },
        Err(outcome) => outcome,
    }
}

fn deny_with(websocket: &Bound<'_, PyWebSocket>, response: &Bound<'_, PyAny>) {
    if !response.is_none()
        && let Err(err) = websocket.call_method1(
            pyo3::intern!(websocket.py(), "send_denial_response"),
            (response,),
        )
    {
        error!("WebSocket denial response failed: {err}");
    }
}

async fn rejected(
    route: &WsRouteState,
    websocket: &Py<PyWebSocket>,
    error: PyErr,
    decision_rx: &mut oneshot::Receiver<WSDecision>,
    teardowns: Option<dependencies::TeardownTasks>,
) -> Response {
    if let Some(teardowns) = teardowns {
        execute_teardowns_async(route.event_loop, teardowns, Some(&error)).await;
    }
    let outcome = handle_error(route, websocket, error).await;
    let forbidden = |code, reason| {
        with_outcome(
            StatusCode::FORBIDDEN.into_response(),
            WebSocketOutcome::Close(code, reason),
        )
    };
    match decision_rx.try_recv() {
        Ok(WSDecision::Reject(code, reason)) => forbidden(code, reason),
        Ok(WSDecision::Deny(response)) => with_outcome(response, WebSocketOutcome::Denied),
        Ok(WSDecision::Accept(_)) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        Err(_) => match outcome {
            HandlerOutcome::Close(code, reason) => forbidden(code, reason),
            _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        },
    }
}

async fn handle_connection(
    fut: upgrade::UpgradeFut,
    session: Session,
) -> Result<(), SocketPumpError> {
    let (read_half, write_half) = fut.await?.split(tokio::io::split);
    session
        .run(NativeSocket {
            reader: Some(FragmentCollectorRead::new(read_half)),
            writer: tokio::sync::Mutex::new(write_half),
        })
        .await
}

impl Session {
    /// Gives up on a connection that never started: cancels the handler, then runs the
    /// dependency cleanup.
    async fn abandon(self) {
        let Self {
            handler_run,
            teardowns,
            route,
            ..
        } = self;
        // Dropping a running handler's future cancels its Python task.
        drop(handler_run);
        execute_teardowns_async(route.event_loop, teardowns, None).await;
    }

    /// Runs the handler and pumps messages until it returns, then runs the dependency
    /// cleanup and closes the connection. When the client leaves first, the handler keeps
    /// running, as in Starlette, and no close is sent.
    async fn run(self, mut io: impl SessionIo) -> Result<(), SocketPumpError> {
        let Self {
            websocket,
            handler_run,
            teardowns,
            route,
            tx_to_python,
            mut rx_from_python,
        } = self;
        let (result, open) = match handler_run {
            HandlerRun::Finished(result) => (result, true),
            HandlerRun::Running(future) => {
                finish_handler(future, &mut io, tx_to_python, &mut rx_from_python).await
            }
        };
        // like FastAPI, the dependency cleanup runs before the server closes the connection.
        let close = match result {
            Ok(_) => {
                execute_teardowns_async(route.event_loop, teardowns, None).await;
                Some((1000, String::new()))
            }
            Err(error) => {
                execute_teardowns_async(route.event_loop, teardowns, Some(&error)).await;
                match handle_error(&route, &websocket, error).await {
                    HandlerOutcome::Disconnected => None,
                    HandlerOutcome::Handled => Some((1000, String::new())),
                    HandlerOutcome::Close(code, reason) => Some((code, reason)),
                    HandlerOutcome::Unhandled => Some((1011, String::new())),
                }
            }
        };
        if open && let Err(error) = flush_and_close(&mut io, &mut rx_from_python, close).await {
            error!("WebSocket close error: {error}");
        }
        Python::attach(|py| {
            if let Ok(websocket) = websocket.try_borrow(py) {
                websocket.is_connected.store(false, Ordering::Release);
            }
        });
        Ok(())
    }
}

/// Waits for the handler while messages are pumped. The result tells whether the
/// connection is still open. When the pump ends first (the client left or the handler
/// sent a close), the handler is not cancelled: it reads the messages that are still
/// queued, then gets `WebSocketDisconnect`.
async fn finish_handler(
    mut future: py_bridge::PyTaskFuture,
    io: &mut impl SessionIo,
    tx_to_python: mpsc::Sender<WSMessage>,
    rx_from_python: &mut mpsc::Receiver<WSMessage>,
) -> (PyResult<Py<PyAny>>, bool) {
    let pumped = tokio::select! {
        result = &mut future => return (result, true),
        pumped = io.pump(tx_to_python, rx_from_python) => pumped,
    };
    if let Err(error) = pumped {
        error!("Socket pump error: {error}");
    }
    // a send after this fails, as a send on a closed connection does.
    rx_from_python.close();
    (future.await, false)
}

/// Where the path parameters of a WebSocket route sit among the `/` segments of its path.
#[derive(Clone)]
pub(crate) struct WsPathLayout {
    params: Arc<[usize]>,
    segments: usize,
    /// the last parameter has the `path` convertor, so it takes the rest of the path.
    tail: bool,
}

impl WsPathLayout {
    #[must_use]
    pub(crate) fn new(template: &str) -> Self {
        let params: Arc<[usize]> = template
            .split('/')
            .enumerate()
            .filter(|(_, s)| s.starts_with('{') && s.ends_with('}'))
            .map(|(index, _)| index)
            .collect();
        let segments = template.split('/').count();
        let tail = template.ends_with(":path}") && params.last() == Some(&(segments - 1));
        Self {
            params,
            segments,
            tail,
        }
    }
}

#[must_use]
pub fn ws_param_names(template: &str) -> Arc<[Arc<str>]> {
    template
        .split('/')
        .filter(|s| s.starts_with('{') && s.ends_with('}'))
        .map(|s| {
            let name = s.trim_start_matches('{').trim_end_matches('}');
            Arc::from(name.split(':').next().unwrap_or(name))
        })
        .collect()
}

fn match_path_params(
    route: &WsRouteState,
    actual_path: &str,
) -> smallvec::SmallVec<[PathParamRange; 4]> {
    let layout = &route.layout;
    let mut ranges = SmallVec::new();
    let mut params = layout.params.iter().peekable();

    for (index, segment) in actual_path.split('/').enumerate().take(layout.segments) {
        if params.next_if_eq(&&index).is_some() {
            let start = segment.as_ptr() as usize - actual_path.as_ptr() as usize;
            let end = if layout.tail && index + 1 == layout.segments {
                actual_path.len()
            } else {
                start + segment.len()
            };
            ranges.push(PathParamRange {
                name_index: ranges.len(),
                start,
                end,
            });
        }
    }

    ranges
}

fn build_scope(
    py: Python<'_>,
    parts: &Parts,
    input: &RequestInput<'_>,
    route: &WsRouteState,
) -> PyResult<Py<PyDict>> {
    let scope = PyDict::new(py);
    scope.set_item(intern!(py, "type"), "websocket")?;
    scope.set_item(intern!(py, "asgi"), [("version", "3.0")].into_py_dict(py)?)?;
    scope.set_item(intern!(py, "http_version"), "1.1")?;
    scope.set_item(intern!(py, "scheme"), "ws")?;
    let mount = parts.extensions.get::<AsgiMount>();
    let path = mount.map_or_else(|| parts.uri.path(), |mount| &*mount.path);
    scope.set_item(
        intern!(py, "root_path"),
        mount.map_or("", |mount| &*mount.root_path),
    )?;
    scope.set_item(intern!(py, "path"), path)?;
    scope.set_item(intern!(py, "raw_path"), path.as_bytes())?;
    let subprotocols = parts
        .headers
        .get_all("sec-websocket-protocol")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>();
    scope.set_item(intern!(py, "subprotocols"), subprotocols)?;
    let extensions = PyDict::new(py);
    extensions.set_item(intern!(py, "websocket.http.response"), PyDict::new(py))?;
    scope.set_item(intern!(py, "extensions"), extensions)?;
    scope.set_item(
        "query_string",
        parts.uri.query().unwrap_or_default().as_bytes(),
    )?;
    let headers = PyList::empty(py);
    for (name, value) in &parts.headers {
        headers.append((name.as_str().as_bytes(), value.as_bytes()))?;
    }
    scope.set_item(intern!(py, "headers"), headers)?;
    let path_params = PyDict::new(py);
    if let Some(params) = input.path_params.get() {
        for (name, value) in params {
            path_params.set_item(*name, *value)?;
        }
    }
    scope.set_item(intern!(py, "path_params"), path_params)?;
    scope.set_item(intern!(py, "app"), &route.app)?;
    scope.set_item(intern!(py, "route"), &route.route)?;
    if let Some(state) = route.event_loop.lifespan_state(py) {
        scope.set_item(intern!(py, "state"), request_state(state.bind(py))?)?;
    }
    scope.set_item(intern!(py, "client"), input.client())?;
    if let Some(local) = input.server_addr() {
        scope.set_item(
            intern!(py, "server"),
            (local.ip().to_string(), local.port()),
        )?;
    }
    Ok(scope.unbind())
}

type SocketReader = FragmentCollectorRead<ReadHalf<TokioIo<Upgraded>>>;
type SocketWriter = tokio::sync::Mutex<WebSocketWrite<WriteHalf<TokioIo<Upgraded>>>>;

/// Moves frames between the socket and the Python handler until either side closes.
///
/// The read loop and the write loop are separate futures. `read_frame` is not
/// cancel safe, so it must never be one branch of a `select!` that restarts.
async fn socket_pump(
    reader: SocketReader,
    writer: &SocketWriter,
    tx_to_python: mpsc::Sender<WSMessage>,
    rx_from_python: &mut mpsc::Receiver<WSMessage>,
) -> Result<(), SocketPumpError> {
    tokio::select! {
        result = read_loop(reader, writer, tx_to_python) => result,
        result = write_loop(writer, rx_from_python) => result,
    }
}

async fn read_loop(
    mut reader: SocketReader,
    writer: &SocketWriter,
    tx_to_python: mpsc::Sender<WSMessage>,
) -> Result<(), SocketPumpError> {
    let mut send_reply =
        |frame: Frame<'static>| async move { writer.lock().await.write_frame(frame).await };
    loop {
        let frame = reader
            .read_frame::<_, WebSocketError>(&mut send_reply)
            .await?;
        match frame.opcode {
            OpCode::Close => {
                let (code, reason) = close_code(&frame);
                _ = tx_to_python.send(WSMessage::Close(code, reason)).await;
                return Ok(());
            }
            OpCode::Text | OpCode::Binary => {
                let bytes = payload_into_bytes(frame.payload);
                let msg = if frame.opcode == OpCode::Text {
                    WSMessage::Text(bytes)
                } else {
                    WSMessage::Binary(bytes)
                };
                if tx_to_python.send(msg).await.is_err() {
                    return Ok(());
                }
            }
            OpCode::Ping => {
                let pong = Frame::pong(payload_into_owned(frame.payload));
                writer.lock().await.write_frame(pong).await?;
            }
            OpCode::Pong | OpCode::Continuation => {}
        }
    }
}

async fn write_loop(
    writer: &SocketWriter,
    rx_from_python: &mut mpsc::Receiver<WSMessage>,
) -> Result<(), SocketPumpError> {
    while let Some(msg) = rx_from_python.recv().await {
        let (frame, close) = message_frame(msg);
        writer.lock().await.write_frame(frame).await?;
        if close {
            return Ok(());
        }
    }
    std::future::pending().await
}

fn close_code(frame: &Frame<'_>) -> (u16, String) {
    let payload: &[u8] = frame.payload.as_ref();
    let code = payload
        .first_chunk::<2>()
        .map_or(1000, |prefix| u16::from_be_bytes(*prefix));
    let reason = payload
        .get(2..)
        .map(|reason| String::from_utf8_lossy(reason).into_owned())
        .unwrap_or_default();
    (code, reason)
}

fn close_reason(reason: &str) -> &[u8] {
    let mut end = reason.len().min(123);
    while !reason.is_char_boundary(end) {
        end -= 1;
    }
    &reason.as_bytes()[..end]
}

fn message_frame(message: WSMessage) -> (Frame<'static>, bool) {
    match message {
        WSMessage::Text(bytes) => (Frame::text(bytes_into_payload(bytes)), false),
        WSMessage::Binary(data) => (Frame::binary(bytes_into_payload(data)), false),
        WSMessage::Close(code, reason) => (Frame::close(code, close_reason(&reason)), true),
    }
}

async fn flush_and_close(
    io: &mut impl SessionIo,
    rx_from_python: &mut mpsc::Receiver<WSMessage>,
    close: Option<(u16, String)>,
) -> Result<(), SocketPumpError> {
    while let Ok(message) = rx_from_python.try_recv() {
        let is_close = matches!(message, WSMessage::Close(..));
        io.send(message).await?;
        if is_close {
            return Ok(());
        }
    }
    if let Some((code, reason)) = close {
        io.send(WSMessage::Close(code, reason)).await?;
    }
    Ok(())
}

fn payload_into_bytes(payload: Payload<'_>) -> Bytes {
    match payload {
        Payload::Owned(vec) => Bytes::from(vec),
        Payload::Bytes(buf) => buf.freeze(),
        Payload::Borrowed(slice) => Bytes::copy_from_slice(slice),
        Payload::BorrowedMut(slice) => Bytes::copy_from_slice(slice),
    }
}

fn payload_into_owned(payload: Payload<'_>) -> Payload<'static> {
    match payload {
        Payload::Owned(vec) => Payload::Owned(vec),
        Payload::Bytes(buf) => Payload::Bytes(buf),
        Payload::Borrowed(slice) => Payload::Owned(slice.to_vec()),
        Payload::BorrowedMut(slice) => Payload::Owned(slice.to_vec()),
    }
}

fn bytes_into_payload(bytes: Bytes) -> Payload<'static> {
    Payload::Bytes(bytes.into())
}
