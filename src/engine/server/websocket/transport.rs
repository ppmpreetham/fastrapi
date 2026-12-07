//! The transports of a WebSocket session: the native socket, and the error and trait
//! that the ASGI transport also uses.

use bytes::Bytes;
use fastrapi_http::websocket::WSMessage;
use fastrapi_runtime::py_bridge::PyTaskFuture;
use fastwebsockets::{
    FragmentCollectorRead, Frame, OpCode, Payload, WebSocketError, WebSocketWrite, upgrade,
};
use hyper::upgrade::Upgraded;
use hyper_util::rt::TokioIo;
use pyo3::{Py, PyAny, PyErr, PyResult};
use std::ops::ControlFlow;
use tokio::io::{ReadHalf, WriteHalf};
use tokio::sync::mpsc;

#[derive(Debug, thiserror::Error)]
pub(super) enum SocketPumpError {
    #[error("WebSocket Error: {0}")]
    WebSocket(#[from] fastwebsockets::WebSocketError),
    #[error("Python Error: {0}")]
    Python(#[from] PyErr),
}

/// How a pump ended.
pub(super) enum Pumped {
    /// the handler returned, and every message taken from the queue was sent.
    Returned(PyResult<Py<PyAny>>),
    /// the client left, or the handler sent a close.
    Closed,
}

/// Sends messages to a WebSocket client and pumps them between the client and the handler.
pub(super) trait SessionIo {
    /// Moves messages both ways until either side closes or `handler` returns.
    fn pump(
        &mut self,
        handler: &mut PyTaskFuture,
        tx_to_python: mpsc::Sender<WSMessage>,
        rx_from_python: &mut mpsc::Receiver<WSMessage>,
    ) -> impl Future<Output = Result<Pumped, SocketPumpError>> + Send;

    /// Sends one message to the client.
    fn send(
        &mut self,
        message: WSMessage,
    ) -> impl Future<Output = Result<(), SocketPumpError>> + Send;

    /// Awaits the handler after the pump has ended.
    fn finish(&self, handler: PyTaskFuture) -> impl Future<Output = PyResult<Py<PyAny>>> + Send {
        handler
    }
}

pub(super) struct NativeSocket {
    reader: Option<SocketReader>,
    writer: SocketWriter,
}

impl NativeSocket {
    /// Waits for the upgrade and splits the socket into its read half and write half.
    pub(super) async fn open(upgrade: upgrade::UpgradeFut) -> Result<Self, SocketPumpError> {
        let (read_half, write_half) = upgrade.await?.split(tokio::io::split);
        Ok(Self {
            reader: Some(FragmentCollectorRead::new(read_half)),
            writer: tokio::sync::Mutex::new(write_half),
        })
    }
}

impl SessionIo for NativeSocket {
    async fn pump(
        &mut self,
        handler: &mut PyTaskFuture,
        tx_to_python: mpsc::Sender<WSMessage>,
        rx_from_python: &mut mpsc::Receiver<WSMessage>,
    ) -> Result<Pumped, SocketPumpError> {
        let Some(reader) = self.reader.take() else {
            return Ok(Pumped::Closed);
        };
        let writer = &self.writer;
        tokio::select! {
            result = read_loop(reader, writer, tx_to_python) => result.map(|()| Pumped::Closed),
            result = write_loop(writer, handler, rx_from_python) => result,
        }
    }

    async fn send(&mut self, message: WSMessage) -> Result<(), SocketPumpError> {
        write_message(&self.writer, message).await
    }
}

type SocketReader = FragmentCollectorRead<ReadHalf<TokioIo<Upgraded>>>;
type SocketWriter = tokio::sync::Mutex<WebSocketWrite<WriteHalf<TokioIo<Upgraded>>>>;

/// Waits for the next message to the client, or breaks with the handler's result once it
/// returns. This wait is the only part of a write loop that races the handler, and it is
/// cancel safe: a message taken from the queue is always sent in full, as a frame cut off
/// halfway would be lost or break the stream. Queued messages go out before the return.
pub(super) async fn next_outgoing(
    handler: &mut PyTaskFuture,
    rx_from_python: &mut mpsc::Receiver<WSMessage>,
) -> ControlFlow<PyResult<Py<PyAny>>, WSMessage> {
    tokio::select! {
        biased;
        Some(message) = rx_from_python.recv() => ControlFlow::Continue(message),
        result = handler => ControlFlow::Break(result),
    }
}

/// Reads frames from the client until it closes. `read_frame` is not cancel safe, so
/// this loop must never be one branch of a `select!` that restarts.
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

/// Sends the handler's messages to the client until it sends a close or returns.
async fn write_loop(
    writer: &SocketWriter,
    handler: &mut PyTaskFuture,
    rx_from_python: &mut mpsc::Receiver<WSMessage>,
) -> Result<Pumped, SocketPumpError> {
    loop {
        let message = match next_outgoing(handler, rx_from_python).await {
            ControlFlow::Continue(message) => message,
            ControlFlow::Break(result) => return Ok(Pumped::Returned(result)),
        };
        let close = matches!(message, WSMessage::Close(..));
        write_message(writer, message).await?;
        if close {
            return Ok(Pumped::Closed);
        }
    }
}

async fn write_message(writer: &SocketWriter, message: WSMessage) -> Result<(), SocketPumpError> {
    Ok(writer
        .lock()
        .await
        .write_frame(message_frame(message))
        .await?)
}

fn close_code(frame: &Frame<'_>) -> (u16, String) {
    let payload: &[u8] = frame.payload.as_ref();
    let code = payload
        .first_chunk::<2>()
        .map_or(1000, |prefix| u16::from_be_bytes(*prefix));
    let reason = payload
        .get(2..)
        .map_or_default(|reason| String::from_utf8_lossy(reason).into_owned());
    (code, reason)
}

fn close_reason(reason: &str) -> &[u8] {
    let mut end = reason.len().min(123);
    while !reason.is_char_boundary(end) {
        end -= 1;
    }
    &reason.as_bytes()[..end]
}

fn message_frame(message: WSMessage) -> Frame<'static> {
    match message {
        WSMessage::Text(bytes) => Frame::text(bytes_into_payload(bytes)),
        WSMessage::Binary(data) => Frame::binary(bytes_into_payload(data)),
        WSMessage::Close(code, reason) => Frame::close(code, close_reason(&reason)),
    }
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
