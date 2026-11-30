//! The `fastrapi-http` crate contains the HTTP layer of fastrapi.
//! It gives the Python classes for requests, responses, WebSockets, forms, files, exceptions, and middleware.
//! These classes are compatible with FastAPI and starlette.

#![expect(
    clippy::result_large_err,
    reason = "an error on the request path is a complete axum response"
)]
#![expect(
    clippy::too_many_arguments,
    reason = "the pyo3 functions keep the keyword arguments of FastAPI and Starlette"
)]

mod config;
mod macros;

pub mod asgi;
pub mod background;
pub mod exceptions;
pub mod form;
pub mod middleware;
pub mod render;
pub mod request;
pub mod response;
pub mod staticfiles;
pub mod status;
pub mod templating;
pub mod websocket;
