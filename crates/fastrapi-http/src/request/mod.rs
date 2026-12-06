//! The requests of the HTTP layer. From the lowest layer to the highest: `url` and `session`
//! hold parts of a request, `cookies` reads its `Cookie` header, `input` is the Rust view of a request, `scope` builds the ASGI scope
//! from it, `websocket_scope` builds the scope of a WebSocket connection, `connection` is the
//! `HTTPConnection` class, and `py_request` is the `Request` class.

pub mod connection;
pub mod cookies;
pub mod input;
pub mod py_request;
pub mod scope;
pub mod session;
pub mod url;
pub mod websocket_scope;
