//! Extracts and validates the request data for a route.
//! This module converts raw path, query, header, cookie, form, and body values into Python arguments for the endpoint.
//! When a value is not valid, it makes a 422 error response.

mod body;
mod errors;
mod fast;
mod form;
mod params;

pub use body::apply_dependency_body;
pub use errors::{Errors, Rejection};
pub use params::request_param_value;

use crate::route::RouteHandler;
use body::apply_body;
use body::received_body;
use fastrapi_core::body::BodyPayload;
use fastrapi_http::request::create_py_request;
use fastrapi_http::request_input::RequestInput;
use fastrapi_pyutil::call::CallArgs;
use pyo3::prelude::*;

pub fn apply_request_data(
    py: Python,
    handler: &RouteHandler,
    request_input: &RequestInput<'_>,
    payload: Option<&BodyPayload>,
    kwargs: &mut CallArgs,
) -> Result<(), Rejection> {
    if handler.payload.has_multiple_query_params {
        request_input.get_all_query_params();
    }

    if let Some(name) = &handler.payload.request_param {
        let request = create_py_request(py, request_input, payload.map(|p| p.raw().clone()))?;
        if let Some(connection) = &handler.payload.connection_param {
            kwargs.set(py, connection, request.bind(py))?;
        }
        kwargs.set(py, name, request)?;
    }

    let mut errors = Errors::new(py);
    for &index in &handler.payload.request_param_indices {
        let param = &handler.payload.parsed_params[index];
        if let Some(value) = request_param_value(py, param, request_input, &mut errors)? {
            kwargs.set(py, &param.name_py, value)?;
        }
    }

    apply_body(
        py,
        handler,
        payload,
        request_input.headers,
        kwargs,
        &mut errors,
    )?;
    if errors.is_empty() {
        return Ok(());
    }
    let body = || received_body(py, handler.payload.body, payload, request_input.headers);
    if handler.payload.dependencies.is_empty() && !handler.execution.operation_spans {
        Err(errors.reject(request_input, body))
    } else {
        Err(Rejection::Python(errors.into_error(body)))
    }
}
