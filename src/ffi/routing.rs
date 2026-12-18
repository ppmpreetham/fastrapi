//! The native `fastrapi.routing` Python module, with the behavior of starlette and FastAPI.
//!
//! Path matching uses the canonical parameter parser of the crate

use super::helpers::py_dependant;
use fastrapi_pyutil::cached_py_import;
use std::str::FromStr;
use std::sync::Arc;

use pyo3::exceptions::PyValueError;
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::types::{
    IntoPyDict, PyAny, PyAnyMethods, PyDict, PyDictMethods, PyList, PyMapping, PyModule, PySet,
    PyString, PyTuple, PyType,
};

use fastrapi_core::method::{DeclaredMethods, HttpMethod};
use fastrapi_core::path::extract_path_param_names;
use fastrapi_pyutil::json::json_to_py_object;
use fastrapi_pyutil::lazy::LazyPyAttr;
use fastrapi_pyutil::subclass::NativeSubclass;

cached_py_import!(pub(crate) COMPILE_PATH, "starlette.routing", "compile_path");
cached_py_import!(GET_ROUTE_PATH, "starlette.routing", "get_route_path");
cached_py_import!(STARLETTE_ROUTE, "starlette.routing", "Route");
cached_py_import!(
    STARLETTE_WEBSOCKET_ROUTE,
    "starlette.routing",
    "WebSocketRoute"
);
cached_py_import!(
    DEFAULT_PLACEHOLDER,
    "fastrapi.datastructures",
    "DefaultPlaceholder"
);
cached_py_import!(
    pub(crate) GENERATE_UNIQUE_ID,
    "fastrapi.utils",
    "generate_unique_id"
);
cached_py_import!(JSON_RESPONSE, "fastrapi.responses", "JSONResponse");
use fastrapi_routing::route::{
    RouteEntry, StarletteRoute, WebSocketEntry, WebSocketRouteClass, method_names,
};
use pyo3::Bound;

/// Matches a scope against a route, as `starlette.routing.Route.matches` and FastAPI's
/// `APIRoute.matches` do: with the compiled `path_regex` and the convertors of the route.
/// The function returns `(Match, child_scope)`. It reads the attributes of the route at each call.
/// Thus Python subclasses that change these attributes in `__init__` get the updated behavior.
pub(crate) fn route_matches<'py>(
    route: &Bound<'py, PyAny>,
    scope: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = scope.py();
    let none = || match_result(py, "NONE");
    if scope
        .get_item(intern!(py, "type"))?
        .ne(intern!(py, "http"))?
    {
        return none();
    }
    let route_path = GET_ROUTE_PATH.get(py)?.call1((scope,))?;
    let matched = route
        .getattr(intern!(py, "path_regex"))?
        .call_method1(intern!(py, "match"), (route_path,))?;
    if matched.is_none() {
        return none();
    }
    let convertors = route.getattr(intern!(py, "param_convertors"))?;
    let path_params = PyDict::new(py);
    let inherited = scope.call_method1(intern!(py, "get"), (intern!(py, "path_params"),))?;
    if !inherited.is_none() {
        path_params.update(inherited.cast::<PyMapping>()?)?;
    }
    let groups = matched.call_method0(intern!(py, "groupdict"))?;
    for (name, value) in groups.cast::<PyDict>()?.iter() {
        let converted = convertors
            .get_item(&name)?
            .call_method1(intern!(py, "convert"), (value,))?;
        path_params.set_item(name, converted)?;
    }

    let child_scope = PyDict::new(py);
    child_scope.set_item(
        intern!(py, "endpoint"),
        route.getattr(intern!(py, "endpoint"))?,
    )?;
    child_scope.set_item(intern!(py, "path_params"), path_params)?;
    child_scope.set_item(intern!(py, "route"), route)?;
    let methods = route.getattr(intern!(py, "methods"))?;
    let partial =
        methods.is_truthy()? && !methods.contains(scope.get_item(intern!(py, "method"))?)?;
    let matched = match_enum(py)?.getattr(if partial { "PARTIAL" } else { "FULL" })?;
    Ok(PyTuple::new(py, [matched, child_scope.into_any()])?.into_any())
}

/// Returns the `Match` enum of starlette, which is also available as `fastrapi.routing.Match`.
/// Thus `is` checks and annotations in user code have the same behavior.
fn match_enum(py: Python<'_>) -> PyResult<&Bound<'_, PyAny>> {
    static MATCH_ENUM: LazyPyAttr = LazyPyAttr::new("starlette.routing", "Match");
    MATCH_ENUM.get(py)
}

/// Returns the `(member, child_scope)` pair that the `matches` method of starlette returns.
fn match_result<'py>(py: Python<'py>, member: &str) -> PyResult<Bound<'py, PyAny>> {
    let matched = match_enum(py)?.getattr(member)?;
    Ok(PyTuple::new(py, [matched, PyDict::new(py).into_any()])?.into_any())
}

/// Validates a `methods` iterable against the canonical `HttpMethod` set of the crate.
/// For example, starlette gives `["GET"]`.
fn validate_http_methods(methods: &Bound<'_, PyAny>) -> PyResult<()> {
    for method in methods.try_iter()? {
        parse_http_method(&method?.extract::<String>()?)?;
    }
    Ok(())
}

/// Reads the name of an HTTP method in any letter case. An unknown name is a `ValueError`.
pub(crate) fn parse_http_method(method: &str) -> PyResult<HttpMethod> {
    HttpMethod::from_str(&method.to_ascii_uppercase())
        .map_err(|_| PyValueError::new_err(format!("Invalid HTTP method: {method}")))
}

/// The methods of an `api_route` or `add_api_route` call, in the declared order. Like
/// FastAPI, `methods` is any iterable of names (a `str` gives its letters), and `None` is `GET`.
pub(crate) fn declared_methods(methods: Option<&Bound<'_, PyAny>>) -> PyResult<DeclaredMethods> {
    let Some(methods) = methods.filter(|methods| !methods.is_none()) else {
        return Ok(HttpMethod::GET.into());
    };
    methods
        .try_iter()?
        .map(|method| parse_http_method(&method?.extract::<String>()?))
        .collect()
}

/// The public `APIRoute` class, which is also a Starlette `Route`, as in FastAPI.
static PUBLIC_ROUTE: NativeSubclass =
    NativeSubclass::new("starlette.routing", "Route", "fastrapi.routing");
/// The public `APIWebSocketRoute` class, which is also a Starlette `WebSocketRoute`.
static PUBLIC_WEBSOCKET_ROUTE: NativeSubclass =
    NativeSubclass::new("starlette.routing", "WebSocketRoute", "fastrapi.routing");

/// The public `APIRoute` class that users see and that the route objects use.
pub(crate) fn api_route_type(py: Python<'_>) -> PyResult<&Bound<'_, PyType>> {
    PUBLIC_ROUTE.get::<PyAPIRoute>(py)
}

/// The public `APIWebSocketRoute` class that users see and that the route objects use.
fn api_websocket_route_type(py: Python<'_>) -> PyResult<&Bound<'_, PyType>> {
    PUBLIC_WEBSOCKET_ROUTE.get::<PyAPIWebSocketRoute>(py)
}

#[pyclass(name = "APIRoute", module = "fastrapi.routing", subclass, dict)]
pub struct PyAPIRoute {
    /// The route path with `{param}` placeholders.
    /// `#[pyo3(get, set)]` lets Python read and change it, as the FastAPI `APIRoute` contract requires.
    #[pyo3(get, set)]
    pub path: String,
}

#[pymethods]
impl PyAPIRoute {
    /// Creates the route object, as the `Route.__init__` method of starlette does.
    /// `tp_new` and `tp_init` receive all the arguments. Thus Python subclasses that call
    /// `super().__init__(path, endpoint, **kwargs)` work the same as with FastAPI.
    /// `__new__` keeps the subtype allocation of pyo3, and `__init__` sets the state.
    #[new]
    #[pyo3(signature = (*args, **kwargs), text_signature = "(path, endpoint, *, response_model=None, status_code=None, tags=None, dependencies=None, summary=None, description=None, response_description='Successful Response', responses=None, deprecated=None, name=None, methods=None, operation_id=None, response_model_include=None, response_model_exclude=None, response_model_by_alias=True, response_model_exclude_unset=False, response_model_exclude_defaults=False, response_model_exclude_none=False, include_in_schema=True, response_class=None, dependency_overrides_provider=None, callbacks=None, openapi_extra=None, generate_unique_id_function=None, strict_content_type=None)")]
    const fn py_new(
        #[expect(unused_variables, reason = "`__init__` reads the arguments")] args: &Bound<
            '_,
            PyTuple,
        >,
        #[expect(unused_variables, reason = "`__init__` reads the arguments")] kwargs: Option<
            &Bound<'_, PyDict>,
        >,
    ) -> Self {
        Self {
            path: String::new(),
        }
    }

    #[pyo3(signature = (path, endpoint=None, *, methods=None, name=None, include_in_schema=true, **kwargs))]
    fn __init__(
        slf: &Bound<'_, Self>,
        path: &str,
        endpoint: Option<&Bound<'_, PyAny>>,
        methods: Option<&Bound<'_, PyAny>>,
        name: Option<&Bound<'_, PyAny>>,
        include_in_schema: bool,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<()> {
        let py = slf.py();
        let methods = match methods {
            Some(methods) if !methods.is_none() => {
                validate_http_methods(methods)?;
                let upper = PySet::empty(slf.py())?;
                for method in methods.try_iter()? {
                    upper.add(method?.call_method0(intern!(slf.py(), "upper"))?)?;
                }
                upper.into_any().unbind()
            }
            _ => PySet::new(slf.py(), ["GET"])?.into_any().unbind(),
        };
        let attrs = route_attributes(py, path, endpoint, name)?;
        attrs.set_item("methods", &methods)?;
        attrs.set_item("include_in_schema", include_in_schema)?;
        let placeholder = DEFAULT_PLACEHOLDER.get(py)?;
        attrs.set_item(
            "response_class",
            placeholder.call1((JSON_RESPONSE.get(py)?,))?,
        )?;
        attrs.set_item(
            "generate_unique_id_function",
            placeholder.call1((GENERATE_UNIQUE_ID.get(py)?,))?,
        )?;
        attrs.set_item("strict_content_type", placeholder.call1((true,))?)?;
        attrs.set_item("response_model_by_alias", true)?;
        for key in [
            "response_model_exclude_unset",
            "response_model_exclude_defaults",
            "response_model_exclude_none",
        ] {
            attrs.set_item(key, false)?;
        }
        for key in [
            "summary",
            "operation_id",
            "deprecated",
            "response_model",
            "status_code",
            "openapi_extra",
            "callbacks",
            "response_model_include",
            "response_model_exclude",
            "dependency_overrides_provider",
        ] {
            attrs.set_item(key, py.None())?;
        }
        attrs.set_item("tags", PyList::empty(slf.py()))?;
        attrs.set_item("dependencies", PyList::empty(slf.py()))?;
        attrs.set_item("responses", PyDict::new(slf.py()))?;
        attrs.set_item("response_description", "Successful Response")?;
        let description = endpoint
            .and_then(|endpoint| endpoint.getattr("__doc__").ok())
            .filter(|doc| !doc.is_none())
            .map(|doc| {
                slf.py()
                    .import("inspect")?
                    .call_method1("cleandoc", (doc,))?
                    .call_method1("split", ("\x0c",))?
                    .get_item(0)
            })
            .transpose()?
            .filter(|doc| doc.is_truthy().unwrap_or(false));
        attrs.set_item("description", &description)?;
        attrs.set_item(
            "param_names",
            extract_path_param_names(path).into_pyobject(slf.py())?,
        )?;
        if let Some(kwargs) = kwargs {
            attrs.update(kwargs.as_mapping())?;
        }
        // Like FastAPI's `description or ...`, `tags or []` and `responses or {}`: a falsy
        // argument keeps the default, which `add_api_route` relies on when it passes `None`.
        let falsy = |key: &str| -> PyResult<bool> {
            Ok(attrs
                .get_item(key)?
                .is_none_or(|value| !value.is_truthy().unwrap_or(true)))
        };
        if falsy("description")? {
            match &description {
                Some(description) => attrs.set_item("description", description)?,
                None => attrs.set_item("description", "")?,
            }
        }
        if falsy("tags")? {
            attrs.set_item("tags", PyList::empty(py))?;
        }
        if falsy("dependencies")? {
            attrs.set_item("dependencies", PyList::empty(py))?;
        }
        if falsy("responses")? {
            attrs.set_item("responses", PyDict::new(py))?;
        }
        slf.borrow_mut().path = path.to_string();
        let instance_dict = slf.as_any().getattr("__dict__")?;
        instance_dict.call_method1("update", (&attrs,))?;
        let operation_id = attrs.get_item("operation_id")?.filter(|id| !id.is_none());
        let unique_id = if let Some(operation_id) = operation_id {
            operation_id
        } else {
            let generate = match attrs
                .get_item("generate_unique_id_function")?
                .filter(|function| !function.is_none())
            {
                Some(function) if function.is_instance(placeholder)? => {
                    function.getattr(intern!(py, "value"))?
                }
                Some(function) => function,
                None => GENERATE_UNIQUE_ID.get(py)?.clone(),
            };
            generate.call1((slf,))?
        };
        slf.setattr(intern!(py, "unique_id"), unique_id)
    }

    fn matches<'py>(
        slf: &Bound<'py, Self>,
        scope: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        route_matches(slf.as_any(), scope)
    }

    #[pyo3(signature = (name, /, **path_params))]
    fn url_path_for<'py>(
        slf: &Bound<'py, Self>,
        py: Python<'py>,
        name: &str,
        path_params: Option<&Bound<'py, PyDict>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let route = py.import("starlette.routing")?.getattr("Route")?;
        let endpoint = slf.getattr("endpoint")?.unbind();
        let kwargs = PyDict::new(py);
        kwargs.set_item("name", slf.getattr("name")?)?;
        let delegate = route.call((slf.borrow().path.clone(), endpoint), Some(&kwargs))?;
        if let Some(params) = path_params {
            delegate.call_method("url_path_for", (name,), Some(params))
        } else {
            delegate.call_method1("url_path_for", (name,))
        }
    }

    #[getter]
    fn dependant<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        cached_route_value(
            slf.as_any(),
            intern!(slf.py(), "_dependant"),
            "route_dependant",
        )
    }

    #[getter]
    fn body_field<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        cached_route_value(
            slf.as_any(),
            intern!(slf.py(), "_body_field"),
            "route_body_field",
        )
    }

    #[getter]
    fn response_field<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        cached_route_value(
            slf.as_any(),
            intern!(slf.py(), "_response_field"),
            "route_response_field",
        )
    }

    /// The ASGI app of the route, as FastAPI's `APIRoute.app`.
    #[getter]
    fn app<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        starlette_route(slf)?.getattr(intern!(slf.py(), "app"))
    }

    fn get_route_handler(slf: &Bound<'_, Self>, py: Python<'_>) -> Py<PyAny> {
        slf.as_any()
            .getattr("_fastrapi_original")
            .or_else(|_| slf.as_any().getattr("endpoint"))
            .map_or_else(|_| py.None(), Bound::unbind)
    }

    fn handle<'py>(
        slf: &Bound<'py, Self>,
        py: Python<'py>,
        scope: Py<PyAny>,
        receive: Py<PyAny>,
        send: Py<PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        starlette_route(slf)?.call_method1(intern!(py, "handle"), (scope, receive, send))
    }

    fn __repr__(slf: &Bound<'_, Self>) -> PyResult<String> {
        let methods = slf.py().import("builtins")?.getattr("sorted")?;
        let methods = methods.call1((slf.getattr("methods")?,))?;
        route_repr(slf.as_any(), Some(&methods))
    }
}

/// Starlette's `repr` of a route: `Class(path='/x', name='x', methods=['GET'])`.
/// The attributes that `APIRoute` and `APIWebSocketRoute` share: the endpoint, the name
/// and the compiled path. like FastAPI, the name defaults to the name of the endpoint.
fn route_attributes<'py>(
    py: Python<'py>,
    path: &str,
    endpoint: Option<&Bound<'py, PyAny>>,
    name: Option<&Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyDict>> {
    let name = match name.filter(|name| !name.is_none()) {
        Some(name) => name.clone(),
        None => {
            match endpoint.and_then(|endpoint| endpoint.getattr(intern!(py, "__name__")).ok()) {
                Some(endpoint_name) => endpoint_name,
                None => path.into_pyobject(py)?.into_any(),
            }
        }
    };
    let (path_regex, path_format, param_convertors) = COMPILE_PATH
        .get(py)?
        .call1((path,))?
        .extract::<(Bound<'_, PyAny>, Bound<'_, PyAny>, Bound<'_, PyAny>)>()?;
    let attrs = PyDict::new(py);
    attrs.set_item("endpoint", endpoint)?;
    attrs.set_item("name", name)?;
    attrs.set_item("path_regex", path_regex)?;
    attrs.set_item("path_format", path_format)?;
    attrs.set_item("param_convertors", param_convertors)?;
    Ok(attrs)
}

/// The Starlette `Route` that serves an `APIRoute`.
fn starlette_route<'py>(route: &Bound<'py, PyAPIRoute>) -> PyResult<Bound<'py, PyAny>> {
    let py = route.py();
    let kwargs = PyDict::new(py);
    kwargs.set_item("methods", route.getattr(intern!(py, "methods"))?)?;
    kwargs.set_item("name", route.getattr(intern!(py, "name"))?)?;
    py.import("starlette.routing")?.getattr("Route")?.call(
        (
            route.borrow().path.clone(),
            route.getattr(intern!(py, "endpoint"))?,
        ),
        Some(&kwargs),
    )
}

/// The Starlette `WebSocketRoute` that serves an `APIWebSocketRoute`.
fn starlette_websocket_route<'py>(
    route: &Bound<'py, PyAPIWebSocketRoute>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = route.py();
    py.import("starlette.routing")?
        .getattr("WebSocketRoute")?
        .call1((
            route.borrow().path.clone(),
            route.getattr(intern!(py, "endpoint"))?,
        ))
}

fn route_repr(route: &Bound<'_, PyAny>, methods: Option<&Bound<'_, PyAny>>) -> PyResult<String> {
    let class = route.get_type().name()?;
    let path = route.getattr("path")?.repr()?;
    let name = route.getattr("name")?.repr()?;
    Ok(match methods {
        Some(methods) => format!(
            "{class}(path={path}, name={name}, methods={})",
            methods.repr()?
        ),
        None => format!("{class}(path={path}, name={name})"),
    })
}

#[pyclass(frozen, name = "RouteEntry", module = "fastrapi.routing")]
pub struct PyRouteEntry {
    pub entry: RouteEntry,
}

pub(crate) fn route_objects<'py>(
    py: Python<'py>,
    routes: &[RouteEntry],
    websockets: &[WebSocketEntry],
) -> PyResult<Bound<'py, PyList>> {
    let objects = PyList::empty(py);
    let mut previous: Option<&RouteEntry> = None;
    for entry in routes {
        // The entries of one declaration are next to each other and share one route object.
        // A router included twice gives the same declaration again under another path, which
        // like FastAPI's copy for each `include_router` is a route object of its own.
        if previous.replace(entry).is_some_and(|previous| {
            Arc::ptr_eq(&previous.route_object, &entry.route_object) && previous.path == entry.path
        }) {
            continue;
        }
        let cached = entry
            .route_object
            .lock()
            .as_ref()
            .map(|route| route.clone_ref(py));
        if let Some(existing) = cached {
            let existing = existing.into_bound(py);
            if existing
                .getattr(intern!(py, "path"))
                .is_ok_and(|path| path.extract::<&str>().is_ok_and(|path| path == entry.path))
            {
                objects.append(existing)?;
                continue;
            }
            objects.append(new_route_object(py, entry)?)?;
            continue;
        }
        let route = new_route_object(py, entry)?;
        *entry.route_object.lock() = Some(route.clone().unbind());
        objects.append(route)?;
    }
    for websocket in websockets {
        objects.append(websocket_route_object(py, websocket)?)?;
    }
    Ok(objects)
}

fn new_route_object<'py>(py: Python<'py>, entry: &RouteEntry) -> PyResult<Bound<'py, PyAny>> {
    match &entry.starlette_route {
        Some(starlette) => plain_route_object(py, entry, starlette),
        None => api_route_object(py, entry),
    }
}

/// The Starlette `Route` of a route that `add_route` added, as FastAPI makes it.
fn plain_route_object<'py>(
    py: Python<'py>,
    entry: &RouteEntry,
    starlette: &StarletteRoute,
) -> PyResult<Bound<'py, PyAny>> {
    let kwargs = PyDict::new(py);
    kwargs.set_item("methods", method_names(py, &entry.methods)?)?;
    kwargs.set_item("name", &entry.name)?;
    kwargs.set_item("include_in_schema", starlette.include_in_schema)?;
    STARLETTE_ROUTE.get(py)?.call(
        (entry.path.as_str(), starlette.endpoint.bind(py)),
        Some(&kwargs),
    )
}

/// The `APIRoute` object of `entry`, with the options of the route as attributes.
fn api_route_object<'py>(py: Python<'py>, entry: &RouteEntry) -> PyResult<Bound<'py, PyAny>> {
    let kwargs = PyDict::new(py);
    kwargs.set_item("methods", method_names(py, &entry.methods)?)?;
    kwargs.set_item("name", &entry.name)?;
    kwargs.set_item("include_in_schema", entry.include_in_schema)?;
    kwargs.set_item("tags", &entry.tags)?;
    kwargs.set_item("summary", &entry.summary)?;
    kwargs.set_item(
        "description",
        entry.description.as_deref().unwrap_or_default(),
    )?;
    kwargs.set_item(
        "response_description",
        entry
            .response_description
            .as_deref()
            .unwrap_or("Successful Response"),
    )?;
    kwargs.set_item("operation_id", &entry.operation_id)?;
    kwargs.set_item("deprecated", entry.deprecated)?;
    match &entry.responses {
        Some(responses) => kwargs.set_item("responses", responses)?,
        None => kwargs.set_item("responses", PyDict::new(py))?,
    }
    let markers = match &entry.dependency_markers {
        Some(markers) => py.get_type::<PyList>().call1((markers,))?,
        None => PyList::empty(py).into_any(),
    };
    kwargs.set_item("dependencies", markers)?;
    let callbacks = match &entry.callback_routes {
        Some(routes) => py.get_type::<PyList>().call1((routes,))?,
        None => PyList::empty(py).into_any(),
    };
    kwargs.set_item("callbacks", callbacks)?;
    kwargs.set_item(
        "response_model",
        entry.handler.response.response_model.as_ref(),
    )?;
    kwargs.set_item(
        "status_code",
        entry
            .handler
            .response
            .default_status
            .map(|status| status.as_u16()),
    )?;
    kwargs.set_item(
        "openapi_extra",
        entry
            .openapi_extra
            .as_ref()
            .map(|extra| json_to_py_object(py, extra)),
    )?;
    let response = &entry.handler.response;
    if entry.explicit_response_class {
        kwargs.set_item("response_class", response.response_class.as_ref())?;
    }
    if let Some(function) = &entry.generate_unique_id_function {
        kwargs.set_item("generate_unique_id_function", function)?;
    }
    if let Some(strict) = entry.handler.payload.body.strict_content_type {
        kwargs.set_item("strict_content_type", strict)?;
    }
    let options = response
        .dump_options
        .as_ref()
        .map(|options| options.bind(py));
    let option = |key: &str| -> PyResult<Option<Bound<'py, PyAny>>> {
        options.map_or(Ok(None), |options| options.get_item(key))
    };
    kwargs.set_item("response_model_include", option("include")?)?;
    kwargs.set_item("response_model_exclude", option("exclude")?)?;
    for (key, name) in [
        ("by_alias", "response_model_by_alias"),
        ("exclude_unset", "response_model_exclude_unset"),
        ("exclude_defaults", "response_model_exclude_defaults"),
        ("exclude_none", "response_model_exclude_none"),
    ] {
        kwargs.set_item(
            name,
            option(key)?.is_some_and(|value| value.is_truthy().unwrap_or(false)),
        )?;
    }
    // like FastAPI, the route object is an instance of the route class of the router.
    let class = match &entry.route_instance {
        Some(instance) => instance.bind(py).get_type(),
        None => api_route_type(py)?.clone(),
    };
    let route = class.call(
        (entry.path.as_str(), entry.handler.execution.func.bind(py)),
        Some(&kwargs),
    )?;
    route.setattr(
        intern!(py, "_fastrapi_entry"),
        Py::new(
            py,
            PyRouteEntry {
                entry: entry.clone(),
            },
        )?,
    )?;
    Ok(route)
}

/// The `APIWebSocketRoute` object of a WebSocket route.
pub(crate) fn websocket_route_object<'py>(
    py: Python<'py>,
    websocket: &WebSocketEntry,
) -> PyResult<Bound<'py, PyAny>> {
    let kwargs = PyDict::new(py);
    kwargs.set_item("name", &websocket.name)?;
    let class = match websocket.route_class {
        WebSocketRouteClass::Api => api_websocket_route_type(py)?,
        WebSocketRouteClass::Starlette => STARLETTE_WEBSOCKET_ROUTE.get(py)?.cast::<PyType>()?,
    };
    class.call(
        (websocket.path.as_str(), websocket.handler.bind(py)),
        Some(&kwargs),
    )
}

#[pyclass(
    name = "APIWebSocketRoute",
    module = "fastrapi.routing",
    subclass,
    dict
)]
pub struct PyAPIWebSocketRoute {
    #[pyo3(get, set)]
    pub path: String,
}

#[pymethods]
impl PyAPIWebSocketRoute {
    #[new]
    #[pyo3(signature = (*args, **kwargs), text_signature = "(path, endpoint, *, name=None, dependencies=None, dependency_overrides_provider=None)")]
    const fn new(
        #[expect(unused_variables, reason = "`__init__` reads the arguments")] args: &Bound<
            '_,
            PyTuple,
        >,
        #[expect(unused_variables, reason = "`__init__` reads the arguments")] kwargs: Option<
            &Bound<'_, PyDict>,
        >,
    ) -> Self {
        Self {
            path: String::new(),
        }
    }

    #[pyo3(signature = (path, endpoint=None, *, name=None, dependencies=None, **kwargs))]
    fn __init__(
        slf: &Bound<'_, Self>,
        path: &str,
        endpoint: Option<&Bound<'_, PyAny>>,
        name: Option<&Bound<'_, PyAny>>,
        dependencies: Option<&Bound<'_, PyAny>>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<()> {
        let py = slf.py();
        path.clone_into(&mut slf.borrow_mut().path);
        let attrs = route_attributes(py, path, endpoint, name)?;
        let dependencies = match dependencies.filter(|dependencies| !dependencies.is_none()) {
            Some(dependencies) => py.get_type::<PyList>().call1((dependencies,))?,
            None => PyList::empty(py).into_any(),
        };
        attrs.set_item("dependencies", dependencies)?;
        if let Some(kwargs) = kwargs {
            attrs.update(kwargs.as_mapping())?;
        }
        slf.as_any()
            .getattr("__dict__")?
            .call_method1("update", (attrs,))?;
        Ok(())
    }

    /// The ASGI app of the route, as FastAPI's `APIWebSocketRoute.app`.
    #[getter]
    fn app<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        starlette_websocket_route(slf)?.getattr(intern!(slf.py(), "app"))
    }

    #[getter]
    fn dependant<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        cached_route_value(
            slf.as_any(),
            intern!(slf.py(), "_dependant"),
            "route_dependant",
        )
    }

    fn __repr__(slf: &Bound<'_, Self>) -> PyResult<String> {
        route_repr(slf.as_any(), None)
    }

    fn matches<'py>(
        slf: &Bound<'py, Self>,
        py: Python<'py>,
        scope: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let matched = starlette_websocket_route(slf)?.call_method1("matches", (scope,))?;
        let (kind, child_scope) = matched.extract::<(Bound<'py, PyAny>, Bound<'py, PyAny>)>()?;
        // Like FastAPI's `APIWebSocketRoute.matches`, which adds the route to a match.
        if !kind.is(&match_enum(py)?.getattr("NONE")?) {
            child_scope.set_item("route", slf)?;
        }
        Ok(matched)
    }

    #[pyo3(signature = (name, /, **params))]
    fn url_path_for<'py>(
        slf: &Bound<'py, Self>,
        py: Python<'py>,
        name: &str,
        params: Option<&Bound<'py, PyDict>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let route = py.import("starlette.routing")?.getattr("WebSocketRoute")?;
        let delegate = route.call(
            (slf.borrow().path.clone(), slf.as_any().getattr("endpoint")?),
            Some(&PyDict::new(py)),
        )?;
        if let Some(params) = params {
            delegate.call_method("url_path_for", (name,), Some(params))
        } else {
            delegate.call_method1("url_path_for", (name,))
        }
    }

    fn handle<'py>(
        slf: &Bound<'py, Self>,
        py: Python<'py>,
        scope: Py<PyAny>,
        receive: Py<PyAny>,
        send: Py<PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let route = py.import("starlette.routing")?.getattr("WebSocketRoute")?;
        let delegate =
            route.call1((slf.borrow().path.clone(), slf.as_any().getattr("endpoint")?))?;
        delegate.call_method1("handle", (scope, receive, send))
    }
}

/// RouteContext(route: starlette.routing.BaseRoute, _route_context: fastapi.routing._EffectiveRouteContext | None = None)
#[pyclass(name = "RouteContext", module = "fastrapi.routing")]
pub struct PyRouteContext {
    #[pyo3(get)]
    pub route: Py<PyAny>,
    original_route: Py<PyAny>,
}

#[pymethods]
impl PyRouteContext {
    #[new]
    #[pyo3(signature = (route, original_route=None))]
    fn new(route: Py<PyAny>, original_route: Option<Py<PyAny>>) -> Self {
        Self {
            original_route: original_route.unwrap_or_else(|| route.clone()),
            route,
        }
    }

    #[getter]
    fn original_route(&self) -> Py<PyAny> {
        self.original_route.clone()
    }

    #[getter]
    fn path(&self, py: Python<'_>) -> PyResult<Option<Py<PyAny>>> {
        self.route_attribute(intern!(py, "path"))
    }

    #[getter]
    fn path_format(&self, py: Python<'_>) -> PyResult<Option<Py<PyAny>>> {
        self.route_attribute(intern!(py, "path_format"))
    }

    #[getter]
    fn name(&self, py: Python<'_>) -> PyResult<Option<Py<PyAny>>> {
        self.route_attribute(intern!(py, "name"))
    }

    #[getter]
    fn methods(&self, py: Python<'_>) -> PyResult<Option<Py<PyAny>>> {
        self.route_attribute(intern!(py, "methods"))
    }

    #[getter]
    fn endpoint(&self, py: Python<'_>) -> PyResult<Option<Py<PyAny>>> {
        self.route_attribute(intern!(py, "endpoint"))
    }

    fn __getattr__(slf: &Bound<'_, Self>, name: &str) -> PyResult<Py<PyAny>> {
        Ok(slf.getattr("route")?.getattr(name)?.unbind())
    }
}

impl PyRouteContext {
    /// The route's attribute, or `None` when the route has none, as FastAPI's `RouteContext` properties.
    fn route_attribute(&self, name: &Bound<'_, PyString>) -> PyResult<Option<Py<PyAny>>> {
        let attribute = self.route.bind(name.py()).getattr_opt(name)?;
        Ok(attribute.map(Bound::unbind))
    }
}

#[pyfunction]
#[pyo3(signature = (routes))]
pub fn iter_route_contexts(py: Python<'_>, routes: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let contexts = PyList::empty(py);
    for route in routes.try_iter()? {
        let route = route?;
        if route.cast::<PyRouteContext>().is_ok() {
            contexts.append(route)?;
            continue;
        }
        contexts.append(Bound::new(py, PyRouteContext::new(route.unbind(), None))?)?;
    }
    Ok(py
        .import("builtins")?
        .getattr("iter")?
        .call1((contexts,))?
        .unbind())
}

/// Like FastAPI's private `_get_scope_effective_route_context`, which instrumentation such as
/// metrics middleware imports. fastrapi never sets this key, so it is `None` unless set by hand.
#[pyfunction]
#[pyo3(name = "_get_scope_effective_route_context")]
fn get_scope_effective_route_context<'py>(
    scope: &Bound<'py, PyAny>,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    let py = scope.py();
    let Some(fastapi) = scope
        .call_method1(intern!(py, "get"), (intern!(py, "fastapi"),))
        .ok()
        .filter(|value| !value.is_none())
    else {
        return Ok(None);
    };
    let context = fastapi.call_method1(
        intern!(py, "get"),
        (intern!(py, "effective_route_context"),),
    )?;
    Ok((!context.is_none()).then_some(context))
}

fn cached_route_value<'py>(
    route: &Bound<'py, PyAny>,
    slot: &Bound<'py, PyString>,
    builder: &str,
) -> PyResult<Bound<'py, PyAny>> {
    let py = route.py();
    let instance = route.getattr(intern!(py, "__dict__"))?;
    let instance = instance.cast::<PyDict>()?;
    if let Some(value) = instance.get_item(slot)? {
        return Ok(value);
    }
    let value = py_dependant(py)?.getattr(builder)?.call1((route,))?;
    instance.set_item(slot, &value)?;
    Ok(value)
}

/// Adds the classes and functions of the `fastrapi.routing` module to `module`.
pub(crate) fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = module.py();
    module.add("APIRoute", api_route_type(py)?)?;
    module.add("APIWebSocketRoute", api_websocket_route_type(py)?)?;
    module.add_class::<PyRouteContext>()?;
    module.add_function(wrap_pyfunction!(iter_route_contexts, module)?)?;
    module.add_function(wrap_pyfunction!(get_scope_effective_route_context, module)?)?;
    // FastAPI sets it while it builds the handler of an included route. fastrapi builds no
    // handler per inclusion, so it keeps its default, `None`.
    module.add(
        "_effective_route_context_var",
        py.import(intern!(py, "contextvars"))?
            .getattr(intern!(py, "ContextVar"))?
            .call(
                ("fastapi_effective_route_context",),
                Some(&[("default", py.None())].into_py_dict(py)?),
            )?,
    )?;
    module.setattr("Match", match_enum(py)?)
}
