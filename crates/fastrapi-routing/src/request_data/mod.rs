//! Extracts and validates the request data of a route and of its dependencies.
//! This module converts raw path, query, header, cookie, form, and body values into Python arguments for the endpoint.
//! When a value is not valid, it makes a 422 error response.

mod body;
mod errors;
mod fast;
mod form;
mod params;

pub use body::{BodyFields, apply_body, received_body};
pub use errors::{Errors, Rejection};
pub use params::request_param_value;
