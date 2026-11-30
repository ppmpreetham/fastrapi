//! Analysis of a Python endpoint function when FastrAPI registers a route.
//! This module reads the function signature and makes the route metadata: the parameters, the dependencies, and the response type.
//! It also selects the serialization hint for the return value.

use super::pydantic::is_pydantic_model;
use crate::annotations::{ConnectionKind, connection_kind};
use crate::dependencies::{self, DependencyNode};
use crate::kernel_validation::ModelKernel;
use crate::params;
use crate::params::{ParsedParameter, PydanticValidator};
use crate::route::WebSocketInjections;
use fastrapi_core::params::ParameterSource;
use fastrapi_http::response::classes::{
    PyFileResponse, PyHTMLResponse, PyJSONResponse, PyPlainTextResponse, PyRedirectResponse,
};
use fastrapi_http::response::model::ResponseType;
use fastrapi_pyutil::call::{ArgName, is_coroutine_code};
use fastrapi_pyutil::json::SerializationHint;
use pyo3::prelude::*;
use pyo3::types::{PyAny, PyDict, PyString, PyTuple};
use pyo3::{Bound, Py, intern};
use std::collections::HashSet;

pub struct ParsedRouteMetadata {
    pub param_validators: Vec<PydanticValidator>,
    pub response_type: ResponseType,
    pub serialization_hint: SerializationHint,
    pub body_param_names: Vec<Py<PyString>>,
    pub request_param: Option<ArgName>,
    /// an `HTTPConnection` parameter next to the `Request` parameter: it gets the same request.
    pub connection_param: Option<ArgName>,
    pub response_param: Option<ArgName>,
    pub dependencies: Vec<DependencyNode>,
    pub parsed_params: Vec<ParsedParameter>,
    pub is_async: bool,
    pub inline_async: bool,
    pub is_fast_path: bool,
}

const SUSPEND_OPS: &[&str] = &[
    "GET_AWAITABLE",
    "SEND",
    "YIELD_VALUE",
    "GET_AITER",
    "GET_ANEXT",
    "BEFORE_ASYNC_WITH",
    "END_ASYNC_FOR",
];

const LOOP_NAMES: &[&str] = &[
    "asyncio",
    "anyio",
    "sniffio",
    "trio",
    "get_running_loop",
    "get_event_loop",
    "current_task",
    "all_tasks",
    "create_task",
    "ensure_future",
    "run_coroutine_threadsafe",
    "call_soon",
    "call_soon_threadsafe",
    "call_later",
    "call_at",
    "create_future",
    "run_in_executor",
    "to_thread",
    "run_in_threadpool",
    "TaskGroup",
    "gather",
    "wait",
    "wait_for",
    "shield",
    "timeout",
    "sleep",
    "Event",
    "Lock",
    "Semaphore",
    "Condition",
    "Queue",
    "Future",
    "Task",
];

fn code_avoids_loop(
    py: Python<'_>,
    code: &Bound<'_, PyAny>,
    globals: &Bound<'_, PyAny>,
    depth: u8,
    check_suspend: bool,
) -> PyResult<bool> {
    let names: Vec<String> = code.getattr(intern!(py, "co_names"))?.extract()?;
    if names.iter().any(|n| LOOP_NAMES.contains(&n.as_str())) {
        return Ok(false);
    }
    if check_suspend {
        let dis = py.import(intern!(py, "dis"))?;
        for ins in dis
            .call_method1(intern!(py, "get_instructions"), (code,))?
            .try_iter()?
        {
            let op: String = ins?.getattr(intern!(py, "opname"))?.extract()?;
            if SUSPEND_OPS.contains(&op.as_str()) {
                return Ok(false);
            }
        }
    }
    let code_type = code.get_type();
    for constant in code.getattr(intern!(py, "co_consts"))?.try_iter()? {
        let constant = constant?;
        if constant.get_type().is(&code_type)
            && !code_avoids_loop(py, &constant, globals, depth, false)?
        {
            return Ok(false);
        }
    }
    if depth == 0 {
        return Ok(true);
    }
    let function_type = py
        .import(intern!(py, "types"))?
        .getattr(intern!(py, "FunctionType"))?;
    for name in &names {
        let Ok(target) = globals.get_item(name) else {
            continue;
        };
        if target.is_instance(&function_type)? {
            let helper_code = target.getattr(intern!(py, "__code__"))?;
            let helper_globals = target.getattr(intern!(py, "__globals__"))?;
            if !code_avoids_loop(py, &helper_code, &helper_globals, depth - 1, false)? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn never_suspends(py: Python<'_>, func: &Bound<'_, PyAny>) -> bool {
    (|| -> PyResult<bool> {
        let function_type = py
            .import(intern!(py, "types"))?
            .getattr(intern!(py, "FunctionType"))?;
        if !func.is_instance(&function_type)? {
            return Ok(false);
        }
        let code = func.getattr(intern!(py, "__code__"))?;
        if !is_coroutine_code(&code)? {
            return Ok(false);
        }
        let globals = func.getattr(intern!(py, "__globals__"))?;
        code_avoids_loop(py, &code, &globals, 2, true)
    })()
    .unwrap_or(false)
}

/// like FastAPI, only the last `BackgroundTasks` and the last `SecurityScopes` parameter get a value.
fn keep_last_injected(params: &mut Vec<ParsedParameter>) {
    for source in [
        ParameterSource::BackgroundTasks,
        ParameterSource::SecurityScopes,
    ] {
        let Some(last) = params.iter().rposition(|param| param.source == source) else {
            continue;
        };
        let mut index = 0;
        params.retain(|param| {
            let keep = param.source != source || index == last;
            index += 1;
            keep
        });
    }
}

pub fn parse_route_metadata(
    py: Python,
    func: &Bound<PyAny>,
    path: &str,
) -> PyResult<ParsedRouteMetadata> {
    let response_type = get_response_type(py, func);
    let serialization_hint = get_serialization_hint(py, func);

    let is_async = params::CallableKind::Coroutine.matches(func)?;
    let inline_async = is_async && never_suspends(py, func);

    let path_param_names = fastrapi_core::path::extract_path_param_names(path);
    let convertors = params::typed_path_convertors(path);
    let dependencies = dependencies::parse_dependencies(py, func, &path_param_names)?;

    let dep_param_names: HashSet<String> = dependencies
        .iter()
        .flat_map(|d| d.bindings.iter().map(|n| n.bind(py).to_string()))
        .collect();

    let mut param_validators = Vec::new();
    let mut body_param_names = Vec::new();
    let mut parsed_params = Vec::new();
    let mut request_param: Option<ArgName> = None;
    let mut connection_param: Option<ArgName> = None;
    let mut response_param = None;

    {
        let signature = params::resolved_signature(func)?;
        let parameters = signature.getattr("parameters")?;
        let items = parameters.call_method0("items")?;

        for item in items.try_iter()? {
            let item_bound = item?;
            let pair = item_bound.cast::<PyTuple>()?;

            let param_name: String = pair.get_item(0)?.cast::<PyString>()?.to_string();
            let param_obj = pair.get_item(1)?;

            if param_name == "return" || dep_param_names.contains(&param_name) {
                continue;
            }

            let raw_ann = param_obj
                .getattr("annotation")
                .ok()
                .filter(|a| !params::is_inspect_empty(py, a));
            if let Some(ann) = &raw_ann {
                if dependencies::is_response_annotation(py, ann) {
                    response_param = Some(ArgName::intern(py, &param_name));
                    continue;
                }
                match connection_kind(py, ann) {
                    Some(ConnectionKind::Request) => {
                        request_param = Some(ArgName::intern(py, &param_name));
                        continue;
                    }
                    Some(ConnectionKind::HttpConnection) => {
                        connection_param = Some(ArgName::intern(py, &param_name));
                        continue;
                    }
                    Some(ConnectionKind::WebSocket) | None => {}
                }
            }

            let mut parsed_param =
                params::parse_parameter_spec(py, &param_name, &param_obj, &path_param_names)?;
            params::apply_path_convertor(py, &mut parsed_param, &convertors)?;

            if parsed_param.source == ParameterSource::Body {
                body_param_names.push(parsed_param.name.clone());
                if parsed_param.is_pydantic_model
                    && !parsed_param.is_form
                    && let Some(ann) = &parsed_param.annotation
                {
                    let validator_idx = param_validators.len();
                    parsed_param.validator_index = Some(validator_idx);

                    let ann_bound = ann.bind(py);
                    let core_validator = ann_bound
                        .getattr(intern!(py, "__pydantic_validator__"))
                        .ok()
                        .map(Bound::unbind);
                    let validate_json = ann_bound
                        .getattr(intern!(py, "model_validate_json"))
                        .ok()
                        .map(Bound::unbind);
                    let validate_python = ann_bound
                        .getattr(intern!(py, "model_validate"))
                        .map_or_else(|_| ann.clone_ref(py), Bound::unbind);
                    let validate_json_method = core_validator.as_ref().and_then(|core| {
                        core.bind(py)
                            .getattr(intern!(py, "validate_json"))
                            .ok()
                            .map(Bound::unbind)
                    });
                    param_validators.push(PydanticValidator {
                        name: parsed_param.name.clone(),
                        model_class: ann.clone_ref(py),
                        kernel: ModelKernel::default(),
                        validate_json,
                        validate_python,
                        core_validator,
                        validate_json_method,
                    });
                }
            }

            parsed_params.push(parsed_param);
        }
    }

    keep_last_injected(&mut parsed_params);
    // a lone `HTTPConnection` parameter takes the place of the `Request` parameter.
    let (request_param, connection_param) = match (request_param, connection_param) {
        (None, connection) => (connection, None),
        both => both,
    };
    let is_fast_path = parsed_params.is_empty() && dependencies.is_empty() && !is_async;

    let intern_all = |names: Vec<String>| -> Vec<Py<PyString>> {
        names
            .into_iter()
            .map(|n| PyString::new(py, &n).unbind())
            .collect()
    };
    let body_param_names = intern_all(body_param_names);

    Ok(ParsedRouteMetadata {
        param_validators,
        response_type,
        serialization_hint,
        body_param_names,
        request_param,
        connection_param,
        response_param,
        dependencies,
        parsed_params,
        is_async,
        inline_async,
        is_fast_path,
    })
}

pub struct WebSocketSignature {
    pub websocket_arg: Option<Py<PyString>>,
    pub injected: WebSocketInjections,
    pub params: Vec<ParsedParameter>,
}

fn is_websocket_annotation(py: Python<'_>, annotation: &Bound<'_, PyAny>) -> bool {
    connection_kind(py, annotation) == Some(ConnectionKind::WebSocket)
}

pub fn parse_websocket_signature(
    py: Python<'_>,
    func: &Bound<'_, PyAny>,
    path: &str,
    dependencies: &[DependencyNode],
) -> PyResult<WebSocketSignature> {
    let path_param_names = fastrapi_core::path::extract_path_param_names(path);
    let dep_param_names: HashSet<String> = dependencies
        .iter()
        .flat_map(|d| d.bindings.iter().map(|n| n.bind(py).to_string()))
        .collect();
    let signature = params::resolved_signature(func)?;
    let mut parameters = Vec::new();
    for item in signature
        .getattr("parameters")?
        .call_method0("items")?
        .try_iter()?
    {
        let (name, param) = item?.extract::<(String, Bound<'_, PyAny>)>()?;
        parameters.push((name, param));
    }
    let keyword = parameters.iter().find_map(|(name, param)| {
        param
            .getattr("annotation")
            .ok()
            .filter(|ann| !params::is_inspect_empty(py, ann))
            .filter(|ann| is_websocket_annotation(py, ann))
            .map(|_| name.clone())
    });
    let mut parsed = Vec::new();
    let mut injected = WebSocketInjections::default();
    for (index, (name, param)) in parameters.iter().enumerate() {
        if dep_param_names.contains(name)
            || keyword.as_deref() == Some(name.as_str())
            || (keyword.is_none() && index == 0)
            || injected.take(py, name, param)
        {
            continue;
        }
        parsed.push(params::parse_parameter_spec(
            py,
            name,
            param,
            &path_param_names,
        )?);
    }
    Ok(WebSocketSignature {
        websocket_arg: keyword.map(|name| PyString::new(py, &name).unbind()),
        injected,
        params: parsed,
    })
}

#[must_use]
pub fn get_response_type_from_class(py: Python<'_>, cls: &Bound<'_, PyAny>) -> ResponseType {
    if cls.is(py.get_type::<PyJSONResponse>()) {
        ResponseType::Json
    } else if cls.is(py.get_type::<PyPlainTextResponse>()) {
        ResponseType::PlainText
    } else if cls.is(py.get_type::<PyHTMLResponse>()) {
        ResponseType::Html
    } else if cls.is(py.get_type::<PyRedirectResponse>()) {
        ResponseType::Redirect
    } else if cls.is(py.get_type::<PyFileResponse>()) {
        ResponseType::File
    } else {
        ResponseType::Auto
    }
}

#[must_use]
pub fn get_serialization_hint(py: Python<'_>, func: &Bound<'_, PyAny>) -> SerializationHint {
    let result: PyResult<SerializationHint> = (|| {
        let annotations = func.getattr(intern!(py, "__annotations__"))?;
        let dict = annotations.cast::<PyDict>()?;

        let Some(ann) = dict.get_item(intern!(py, "return"))? else {
            return Ok(SerializationHint::PlainDict);
        };

        if self::is_pydantic_model(py, &ann) {
            return Ok(SerializationHint::PydanticModel);
        }

        let type_name = ann
            .getattr(intern!(py, "__name__"))
            .or_else(|_| ann.str().map(Bound::into_any))?;
        let name_str = type_name.cast::<PyString>()?.to_str()?;

        Ok(match name_str {
            "dict" | "list" | "set" => SerializationHint::PlainDict,
            _ if ann
                .hasattr(intern!(py, "__dataclass_fields__"))
                .unwrap_or(false) =>
            {
                SerializationHint::Dataclass
            }
            _ => SerializationHint::Unknown,
        })
    })();

    result.unwrap_or(SerializationHint::Unknown)
}

#[must_use]
pub fn get_response_type(py: Python<'_>, func: &Bound<'_, PyAny>) -> ResponseType {
    let result: PyResult<ResponseType> = (|| {
        let annotations = func.getattr(intern!(py, "__annotations__"))?;
        let dict = annotations.cast::<PyDict>()?;

        let Some(ann) = dict.get_item(intern!(py, "return"))? else {
            return Ok(ResponseType::Json);
        };

        Ok(match get_response_type_from_class(py, &ann) {
            ResponseType::Auto => ResponseType::Json,
            response_type => response_type,
        })
    })();

    result.unwrap_or(ResponseType::Json)
}
