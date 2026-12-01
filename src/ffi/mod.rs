//! The Python bindings (FFI) of fastrapi.
//! They contain the router decorators, the encoders, the OpenAPI functions and the routing classes.

pub(crate) mod compat;
pub mod decorators;
pub(crate) mod docs;
pub mod encoders;
pub(crate) mod frontend;
pub(crate) mod namespace;
pub mod openapi;
pub mod routing;
