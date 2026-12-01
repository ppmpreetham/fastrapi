//! The options of a route decorator, read from its keyword arguments.

use super::{merge_tags, parse_tags};
use fastrapi_pyutil::json::py_any_to_json;
use hyper::StatusCode;
use pyo3::Bound;
use pyo3::exceptions::PyTypeError;
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyInt, PyString, PyTuple};
use simd_json::OwnedValue;
use std::num::NonZeroU32;

/// Reads a route option. A missing option and `None` both count as not given.
pub(super) fn option<'py>(
    kwargs: Option<&Bound<'py, PyDict>>,
    key: &str,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    let Some(kwargs) = kwargs else {
        return Ok(None);
    };
    Ok(kwargs.get_item(key)?.filter(|value| !value.is_none()))
}

fn wrong_type(key: &str, expected: &str, value: &Bound<'_, PyAny>) -> PyErr {
    let found = value
        .get_type()
        .name()
        .map_or_else(|_| "object".to_owned(), |name| name.to_string());
    PyTypeError::new_err(format!("{key} must be {expected}, not '{found}'"))
}

/// Reads a text option. FastAPI stores any value here without a check, so a value that is not
/// a string is not an error; it is left out.
fn text_option(kwargs: Option<&Bound<'_, PyDict>>, key: &str) -> PyResult<Option<String>> {
    Ok(option(kwargs, key)?.and_then(|value| value.extract().ok()))
}

/// Reads an option that FastAPI only tests for truth, so every value is accepted.
fn truth_option(kwargs: Option<&Bound<'_, PyDict>>, key: &str) -> PyResult<Option<bool>> {
    let Some(kwargs) = kwargs else {
        return Ok(None);
    };
    kwargs
        .get_item(key)?
        .map(|value| value.is_truthy())
        .transpose()
}

/// Reads a boolean option that only fastrapi has.
fn bool_option(kwargs: Option<&Bound<'_, PyDict>>, key: &str) -> PyResult<Option<bool>> {
    option(kwargs, key)?
        .map(|value| {
            value
                .extract()
                .map_err(|_| wrong_type(key, "a bool", &value))
        })
        .transpose()
}

/// Reads an integer option; a value of another type is a `TypeError`, and `range` is the
/// `ValueError` for an integer that does not fit.
fn int_option<'py, T>(
    kwargs: Option<&Bound<'py, PyDict>>,
    key: &str,
    range: &'static str,
) -> PyResult<Option<T>>
where
    T: for<'a> FromPyObject<'a, 'py>,
{
    option(kwargs, key)?
        .map(|value| {
            if !value.is_instance_of::<PyInt>() {
                return Err(wrong_type(key, "an int", &value));
            }
            value.extract().map_err(|_| PyValueError::new_err(range))
        })
        .transpose()
}

/// The keyword options of the route decorators such as `FastAPI.get` and of `FastAPI.add_api_route`.
const ROUTE_OPTIONS: [&str; 24] = [
    "response_model",
    "status_code",
    "tags",
    "dependencies",
    "summary",
    "description",
    "response_description",
    "responses",
    "deprecated",
    "operation_id",
    "response_model_include",
    "response_model_exclude",
    "response_model_by_alias",
    "response_model_exclude_unset",
    "response_model_exclude_defaults",
    "response_model_exclude_none",
    "include_in_schema",
    "response_class",
    "name",
    "callbacks",
    "openapi_extra",
    "generate_unique_id_function",
    "cache_resp",
    "rate_limit",
];

/// The options that only `APIRouter.add_api_route` takes.
const ROUTER_ADD_API_ROUTE_OPTIONS: [&str; 2] = ["route_class_override", "strict_content_type"];

/// The positional parameters of the route decorators, with `self`.
const DECORATOR_POSITIONALS: usize = 2;

/// Which keyword options a route method takes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RouteOptionSet {
    /// The route decorators and `FastAPI.add_api_route`.
    Decorator,
    /// `APIRouter.add_api_route`, which also takes `route_class_override` and `strict_content_type`.
    RouterAddApiRoute,
}

impl RouteOptionSet {
    fn takes(self, name: &str) -> bool {
        ROUTE_OPTIONS.contains(&name)
            || (self == Self::RouterAddApiRoute && ROUTER_ADD_API_ROUTE_OPTIONS.contains(&name))
    }
}

/// Raises the `TypeError` Python gives when a route method such as `FastAPI.get` receives an option it does not have.
pub(crate) fn ensure_route_options(
    callable: &str,
    kwargs: Option<&Bound<'_, PyDict>>,
    options: RouteOptionSet,
) -> PyResult<()> {
    for key in kwargs.into_iter().flat_map(PyDictMethods::keys) {
        let name: String = key.extract()?;
        if !options.takes(&name) {
            return Err(PyTypeError::new_err(format!(
                "{callable}() got an unexpected keyword argument '{name}'"
            )));
        }
    }
    Ok(())
}

/// Raises the `TypeError` Python gives when `callable` receives `given` positional arguments
/// and `keywords` keyword-only arguments, but takes `required` to `most` positional
/// arguments. Like Python, the counts include `self`.
pub(crate) fn ensure_positional_count(
    callable: &str,
    (required, most): (usize, usize),
    given: usize,
    keywords: usize,
) -> PyResult<()> {
    if given <= most {
        return Ok(());
    }
    Err(too_many_positionals(
        callable,
        (required, most),
        given,
        keywords,
    ))
}

#[cold]
fn too_many_positionals(
    callable: &str,
    (required, most): (usize, usize),
    given: usize,
    keywords: usize,
) -> PyErr {
    let plural = |count: usize| if count == 1 { "" } else { "s" };
    let takes = if required == most {
        most.to_string()
    } else {
        format!("from {required} to {most}")
    };
    let given = match keywords {
        0 => format!("{given} were"),
        _ => format!(
            "{given} positional argument{} (and {keywords} keyword-only argument{}) were",
            plural(given),
            plural(keywords)
        ),
    };
    PyTypeError::new_err(format!(
        "{callable}() takes {takes} positional argument{} but {given} given",
        plural(most)
    ))
}

/// Checks the arguments of a route decorator such as `FastAPI.get(path, *, ...)` as Python does:
/// first the keyword options, then the number of positional arguments.
pub(crate) fn ensure_decorator_arguments(
    callable: &str,
    args: &Bound<'_, PyTuple>,
    kwargs: Option<&Bound<'_, PyDict>>,
) -> PyResult<()> {
    ensure_route_options(callable, kwargs, RouteOptionSet::Decorator)?;
    ensure_positional_count(
        callable,
        (DECORATOR_POSITIONALS, DECORATOR_POSITIONALS),
        DECORATOR_POSITIONALS + args.len(),
        kwargs.map_or(0, PyDictMethods::len),
    )
}

/// The options of an `add_api_route` call, without the options set to `None` (but `response_model`).
pub(crate) fn add_api_route_kwargs<'py>(
    py: Python<'py>,
    callable: &str,
    kwargs: Option<&Bound<'py, PyDict>>,
    options: RouteOptionSet,
) -> PyResult<Bound<'py, PyDict>> {
    let route_kwargs = PyDict::new(py);
    let Some(kwargs) = kwargs else {
        return Ok(route_kwargs);
    };
    ensure_route_options(callable, Some(kwargs), options)?;
    for (key, value) in kwargs.iter() {
        let name: String = key.extract()?;
        if !value.is_none() || name == "response_model" {
            route_kwargs.set_item(key, value)?;
        }
    }
    Ok(route_kwargs)
}

#[inline]
fn extract_py(kwargs: Option<&Bound<'_, PyDict>>, key: &str) -> Option<Py<PyAny>> {
    let kw = kwargs?;
    let obj = kw.get_item(key).ok()??;
    Some(obj.unbind())
}

#[inline]
pub(super) fn extract_bound<'py>(
    kwargs: Option<&Bound<'py, PyDict>>,
    key: &str,
) -> Option<Bound<'py, PyAny>> {
    let kw = kwargs?;
    kw.get_item(key).ok()?
}

const STATUS_CODE_RANGE: &str = "status_code must be between 100 and 599";
const RATE_LIMIT_RANGE: &str = "rate_limit must be greater than 0";

pub(super) struct RouteOptions {
    pub(super) name: Option<String>,
    pub(super) generate_unique_id_function: Option<Py<PyAny>>,
    pub(super) dependencies: Option<Py<PyAny>>,
    pub(super) default_status: Option<StatusCode>,
    pub(super) response_model: Option<Py<PyAny>>,
    pub(super) response_class: Option<Py<PyAny>>,
    pub(super) summary: Option<String>,
    pub(super) description: Option<String>,
    pub(super) include_in_schema: bool,
    pub(super) strict_content_type: Option<bool>,
    pub(super) cache_resp: bool,
    pub(super) rate_limit: Option<NonZeroU32>,
    pub(super) response_description: Option<String>,
    pub(super) operation_id: Option<String>,
    pub(super) responses: Option<Py<PyAny>>,
    pub(super) openapi_extra: Option<OwnedValue>,
    pub(super) callback_routes: Option<Py<PyAny>>,
    pub(super) bypass_serialization: bool,
    pub(super) merged_tags: Vec<String>,
    pub(super) resolved_deprecated: Option<bool>,
    pub(super) dump_options: Option<Py<PyDict>>,
}

impl RouteOptions {
    pub(super) fn from_kwargs(
        py: Python<'_>,
        kwargs: Option<&Bound<'_, PyDict>>,
        parent_tags: &[String],
        parent_deprecated: Option<bool>,
    ) -> PyResult<Self> {
        let name = text_option(kwargs, "name")?;
        // FastAPI stores any `status_code` without a check, so a value that is not an int is left out.
        let status_code =
            option(kwargs, "status_code")?.and_then(|value| value.extract::<u16>().ok());
        let summary = text_option(kwargs, "summary")?;
        let description = description_option(kwargs)?;
        let include_in_schema = truth_option(kwargs, "include_in_schema")?.unwrap_or(true);
        let strict_content_type = bool_option(kwargs, "strict_content_type")?;
        let cache_resp = bool_option(kwargs, "cache_resp")?.unwrap_or(false);
        let rate_limit = int_option::<u32>(kwargs, "rate_limit", RATE_LIMIT_RANGE)?
            .map(|rps| NonZeroU32::new(rps).ok_or_else(|| PyValueError::new_err(RATE_LIMIT_RANGE)))
            .transpose()?;
        let response_description = text_option(kwargs, "response_description")?;
        let operation_id = text_option(kwargs, "operation_id")?;
        let deprecated = truth_option(kwargs, "deprecated")?;
        let default_status = status_code
            .map(|c| StatusCode::from_u16(c).map_err(|_| PyValueError::new_err(STATUS_CODE_RANGE)))
            .transpose()?;
        let response_model = extract_py(kwargs, "response_model");
        let dump_options = build_dump_options(py, kwargs)?;
        let openapi_extra = extract_bound(kwargs, "openapi_extra").map(|d| py_any_to_json(py, &d));
        let callback_routes = extract_bound(kwargs, "callbacks").filter(|routes| !routes.is_none());

        Ok(Self {
            name,
            generate_unique_id_function: extract_bound(kwargs, "generate_unique_id_function")
                .filter(|function| !function.is_none())
                .map(Bound::unbind),
            dependencies: extract_py(kwargs, "dependencies"),
            default_status,
            bypass_serialization: response_model
                .as_ref()
                .is_some_and(|rm| rm.bind(py).is_none()),
            response_model,
            response_class: extract_py(kwargs, "response_class"),
            summary,
            description,
            include_in_schema,
            strict_content_type,
            cache_resp,
            rate_limit,
            response_description,
            operation_id,
            responses: extract_bound(kwargs, "responses")
                .filter(|responses| !responses.is_none())
                .map(Bound::unbind),
            openapi_extra,
            callback_routes: callback_routes.map(Bound::unbind),
            merged_tags: merge_tags(
                parent_tags.to_vec(),
                parse_tags(extract_bound(kwargs, "tags").as_ref()),
            ),
            resolved_deprecated: deprecated.filter(|&flag| flag).or(parent_deprecated),
            dump_options,
        })
    }
}

/// Reads the `description` option. FastAPI calls `description.split` when the route is defined.
fn description_option(kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<Option<String>> {
    option(kwargs, "description")?
        .filter(|description| {
            description.is_instance_of::<PyString>() || description.is_truthy().unwrap_or(true)
        })
        .map(|description| {
            description
                .extract::<String>()
                .map_err(|_| match description.getattr("split") {
                    Ok(_) => wrong_type("description", "a str", &description),
                    Err(err) => err,
                })
        })
        .transpose()
}

fn build_dump_options(
    py: Python<'_>,
    kwargs: Option<&Bound<'_, PyDict>>,
) -> PyResult<Option<Py<PyDict>>> {
    let include = extract_py(kwargs, "response_model_include");
    let exclude = extract_py(kwargs, "response_model_exclude");
    let by_alias = truth_option(kwargs, "response_model_by_alias")?.unwrap_or(true);
    let exclude_unset = truth_option(kwargs, "response_model_exclude_unset")?.unwrap_or(false);
    let exclude_defaults =
        truth_option(kwargs, "response_model_exclude_defaults")?.unwrap_or(false);
    let exclude_none = truth_option(kwargs, "response_model_exclude_none")?.unwrap_or(false);

    if include.is_none()
        && exclude.is_none()
        && !by_alias
        && !exclude_unset
        && !exclude_defaults
        && !exclude_none
    {
        return Ok(None);
    }

    let options = PyDict::new(py);
    if let Some(inc) = include {
        options.set_item("include", inc)?;
    }
    if let Some(exc) = exclude {
        options.set_item("exclude", exc)?;
    }
    if by_alias {
        options.set_item("by_alias", true)?;
    }
    if exclude_unset {
        options.set_item("exclude_unset", true)?;
    }
    if exclude_defaults {
        options.set_item("exclude_defaults", true)?;
    }
    if exclude_none {
        options.set_item("exclude_none", true)?;
    }

    Ok(Some(options.unbind()))
}

/// The number of keyword-only arguments of an `api_route` or `add_api_route` call.
pub(crate) fn keyword_count(
    methods: Option<&Bound<'_, PyAny>>,
    kwargs: Option<&Bound<'_, PyDict>>,
) -> usize {
    usize::from(methods.is_some()) + kwargs.map_or(0, PyDictMethods::len)
}

/// Checks the arguments of `api_route(path, *, methods=None, ...)` as Python does.
pub(crate) fn ensure_api_route_arguments(
    callable: &str,
    args: &Bound<'_, PyTuple>,
    methods: Option<&Bound<'_, PyAny>>,
    kwargs: Option<&Bound<'_, PyDict>>,
) -> PyResult<()> {
    ensure_route_options(callable, kwargs, RouteOptionSet::Decorator)?;
    ensure_positional_count(
        callable,
        (2, 2),
        2 + args.len(),
        keyword_count(methods, kwargs),
    )
}

/// Checks the arguments of `websocket(path, name=None, *, dependencies=None)` as Python does.
pub(crate) fn ensure_websocket_arguments(
    callable: &str,
    args: &Bound<'_, PyTuple>,
    dependencies: Option<&Py<PyAny>>,
) -> PyResult<()> {
    ensure_positional_count(
        callable,
        (2, 3),
        3 + args.len(),
        usize::from(dependencies.is_some()),
    )
}
