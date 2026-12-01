//! The HTTP server runtime of fastrapi, which uses axum and tokio. It serves the requests of
//! a built app: the request dispatch, the payloads, the files, the lifespan, the telemetry and
//! the WebSocket support. It does not read the `FastrAPI` class; the `build` module does.

pub(crate) mod custom_route;
pub(crate) mod dispatch;
pub(crate) mod files;
pub(crate) mod lifecycle;
pub(crate) mod mount_path;
pub(crate) mod payload;
pub(crate) mod responses;
pub(crate) mod state;
pub(crate) mod telemetry;
pub(crate) mod websocket;
