//! The construction of the server of a `FastrAPI` app: the axum router of its routes, mounts,
//! documentation pages and middleware, and the entry points that run it (`serve()` and ASGI).

pub(crate) mod asgi;
pub(crate) mod blueprint;
mod docs_routes;
mod middleware_stack;
mod prometheus;
mod routes;
pub(crate) mod serve;
