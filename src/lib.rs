//! The `fastrapi` crate builds the Python extension module of fastrapi.
//! fastrapi is a web framework that is compatible with FastAPI. It uses pyo3, axum and tokio.
//! The crate contains the server engine, the Python bindings and the module registration.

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

pub mod engine;
pub mod ffi;
pub mod macros;
mod python_module;

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;
