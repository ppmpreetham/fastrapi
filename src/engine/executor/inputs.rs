//! The inputs of a route handler: the request input, the handler arguments and the
//! dependency values.

use crate::engine::handler_errors::python_error_to_response_in;
use crate::engine::pending_validation::PendingValidation;
use axum::http::request::Parts;
use axum::response::Response;
use fastrapi_core::body::{BodyPayload, BodyView};
use fastrapi_core::params::PathParamRange;
use fastrapi_http::request::input::{PathParams, RequestInput};
use fastrapi_http::request::py_request::create_py_request;
use fastrapi_pyutil::call::CallArgs;
use fastrapi_routing::dependencies::ResolvedDependencies;
use fastrapi_routing::request_data::Rejection;
use fastrapi_routing::route::RouteHandler;
use fastrapi_runtime::server_state::EventLoop;
use pyo3::prelude::*;
use std::sync::Arc;

pub(crate) fn build_request_input_from_parts<'a>(
    parts: &'a Parts,
    param_ranges: &[PathParamRange],
    names: &'a [Arc<str>],
    server: EventLoop,
) -> RequestInput<'a> {
    let path_str = parts.uri.path();
    let path_params: PathParams<'a> = param_ranges
        .iter()
        .map(|r| {
            let name = names.get(r.name_index).map_or("", |n| &**n);
            (name, &path_str[r.start..r.end])
        })
        .collect();
    RequestInput::new(
        &parts.method,
        &parts.uri,
        &parts.headers,
        &parts.extensions,
        Some(server),
    )
    .with_path_params(path_params)
}

/// The request input of a route that runs dependencies: its dependencies read their body fields from it.
#[inline(always)]
pub(crate) fn dependency_request_input<'a>(
    parts: &'a Parts,
    param_ranges: &[PathParamRange],
    handler: &'a RouteHandler,
    payload: Option<&'a BodyPayload>,
    server: EventLoop,
) -> RequestInput<'a> {
    build_request_input_from_parts(
        parts,
        param_ranges,
        &handler.payload.path_param_names,
        server,
    )
    .with_body(BodyView {
        payload,
        rules: handler.payload.body,
    })
}

#[inline(always)]
fn request_kwargs(
    py: Python<'_>,
    handler: &RouteHandler,
    request_input: &RequestInput<'_>,
    payload: Option<&BodyPayload>,
) -> Result<CallArgs, Rejection> {
    let mut kwargs = CallArgs::new();
    handler.apply_request_data(py, request_input, payload, &mut kwargs)?;
    Ok(kwargs)
}

fn rejection_response(
    py: Python<'_>,
    rejection: Rejection,
    request_input: &RequestInput<'_>,
) -> Response {
    match rejection {
        Rejection::Python(err) => python_error_to_response_in(py, &err, Some(request_input)),
        Rejection::Response(response) => response,
    }
}

#[inline(always)]
pub(crate) fn prepare_kwargs_and_payload(
    py: Python<'_>,
    handler: &RouteHandler,
    request_input: &RequestInput<'_>,
    payload: Option<&BodyPayload>,
) -> Result<CallArgs, Response> {
    request_kwargs(py, handler, request_input, payload)
        .map_err(|rejection| rejection_response(py, rejection, request_input))
}

/// Builds the handler arguments, or holds a validation error until the dependencies have run.
#[inline(always)]
pub(crate) fn kwargs_or_pending(
    py: Python<'_>,
    handler: &RouteHandler,
    request_input: &RequestInput<'_>,
    payload: Option<&BodyPayload>,
) -> Result<(CallArgs, Option<PendingValidation>), Response> {
    match request_kwargs(py, handler, request_input, payload) {
        Ok(kwargs) => Ok((kwargs, None)),
        Err(rejection) => PendingValidation::hold(py, handler, rejection)
            .map(|pending| (CallArgs::new(), Some(pending)))
            .map_err(|rejection| rejection_response(py, rejection, request_input)),
    }
}

pub(crate) fn request_object(
    py: Python<'_>,
    handler: &RouteHandler,
    kwargs: &CallArgs,
    request_input: &RequestInput<'_>,
    payload: Option<&BodyPayload>,
) -> PyResult<Py<PyAny>> {
    if let Some(name) = &handler.payload.request_param
        && let Some(existing) = kwargs.get(py, name)
    {
        return Ok(existing.unbind());
    }
    create_py_request(py, request_input, payload_raw_bytes(payload))
}

/// Adds the resolved dependency values to the handler arguments.
#[inline(always)]
pub(crate) fn inject_dependencies(
    py: Python<'_>,
    kwargs: &mut CallArgs,
    values: ResolvedDependencies,
) -> PyResult<()> {
    values
        .into_iter()
        .try_for_each(|(name, value)| kwargs.set(py, &name, value.bind(py)))
}

fn payload_raw_bytes(payload: Option<&BodyPayload>) -> Option<bytes::Bytes> {
    payload.map(|payload| payload.raw().clone())
}
