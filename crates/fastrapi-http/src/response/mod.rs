//! The responses of the HTTP layer. From the lowest layer to the highest:
//! `model` and `object` read what a route returns, `file` streams files, `classes` and `sse`
//! are the Python response classes, `stream` streams the body of a generator, `convert` turns
//! any return value into an axum response, and `send` sends a response through ASGI `send`.

pub mod classes;
pub mod convert;
pub mod file;
mod file_range;
mod md5;
pub mod model;
pub mod object;
pub mod send;
pub mod sse;
pub mod stream;
