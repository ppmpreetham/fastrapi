//! The HTTP server of fastrapi, which uses axum and tokio.
//! It contains the request dispatch, the routes, the middleware stack, the lifespan and the WebSocket support.

pub(crate) mod asgi_app;
pub(crate) mod asgi_websocket;
pub(crate) mod custom_route;
pub mod dispatch;
mod docs_routes;
pub mod files;
pub mod lifecycle;
pub(crate) mod middleware_stack;
pub(crate) mod mount_path;
pub mod payload;
pub mod routes;
pub mod serve;
pub(crate) mod telemetry;
pub mod websocket;
