//! The `fastrapi-http` crate contains the HTTP layer of fastrapi.
//! It gives the Python classes for requests, responses, WebSockets, forms, files, exceptions, and middleware.
//! These classes are compatible with FastAPI and starlette.

#![expect(
    clippy::result_large_err,
    reason = "an error on the request path is a complete axum response"
)]
#![expect(
    clippy::type_complexity,
    reason = "the shared handler and callback types are written in full where they are used"
)]
#![expect(
    clippy::too_many_arguments,
    reason = "the pyo3 functions keep the keyword arguments of FastAPI and Starlette"
)]

mod config;
mod macros;
mod md5;

pub mod background;
pub mod exceptions;
pub mod form;
pub mod form_data;
pub mod middleware;
pub mod request;
pub mod request_input;
pub mod response_api;
pub mod response_convert;
pub mod response_file;
mod response_file_range;
pub mod response_type;
pub mod responses;
pub mod sse;
pub mod staticfiles;
pub mod status;
pub mod stream;
pub mod templating;
pub mod upload_file;
pub mod url;
pub mod websocket;
