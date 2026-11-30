//! The `fastrapi-routing` crate contains the route model, the parameter analysis, the dependency system, and the request validation for FastrAPI.
//! It also contains the Python classes for parameters, dependencies, and security schemes.
//! The main `fastrapi` crate uses these parts to register and run routes.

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

pub mod analysis;
pub mod annotations;
pub mod dependencies;
pub mod kernel_params;
pub mod kernel_validation;
mod kernel_values;
mod macros;
pub mod model_plan;
pub mod params;
pub mod pydantic;
pub mod request_data;
pub mod route;
pub mod security;
