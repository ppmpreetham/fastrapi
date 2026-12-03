//! The construction of route decorators for `APIRouter`.
//! It reads the route options from the keyword arguments and analyzes the route handler.
//! It then adds the HTTP route or the WebSocket route to the router.

mod http_route;
mod options;

pub(crate) use http_route::response_class_type;
pub(crate) use options::{
    RouteOptionSet, add_api_route_kwargs, ensure_api_route_arguments, ensure_decorator_arguments,
    ensure_positional_count, ensure_websocket_arguments, keyword_count,
};

use super::markers::chained_markers;
use super::router::PyAPIRouter;
use super::router::ensure_unfrozen;
use crate::ffi::helpers::py_helpers;
use crate::ffi::routing::{declared_methods, parse_http_method};
use fastrapi_core::method::{DeclaredMethods, HttpMethod};
use fastrapi_core::path::{extract_path_convertors, extract_path_param_names};
use fastrapi_core::security::{CompiledSecurityScheme, RouteSecurityRequirement};
use fastrapi_routing::analysis::{WebSocketSignature, parse_websocket_signature};
use fastrapi_routing::dependencies::{
    DependencyNode, merge_dependencies, parse_dependencies, parse_external_dependencies,
};
use fastrapi_routing::params::PathParams;
use fastrapi_routing::route::{RouteEntry, StarletteRoute, WebSocketEntry, WebSocketRouteClass};
use fastrapi_routing::security::describe_scheme;
pub(crate) use http_route::rebound_handler;

/// The dependencies and the signature of a WebSocket endpoint for `path`, with the
/// dependencies of `markers` first.
pub(crate) fn websocket_plan(
    py: Python<'_>,
    func: &Bound<'_, PyAny>,
    path: &str,
    markers: &[Py<PyAny>],
) -> PyResult<(SmallVec<[DependencyNode; 4]>, WebSocketSignature)> {
    let path_params = PathParams::new(path);
    let mut nodes = parse_dependencies(py, func, &path_params)?;
    if !markers.is_empty() {
        let external = parse_external_dependencies(py, markers, &path_params)?;
        nodes = merge_dependencies(external, nodes);
    }
    let deps: SmallVec<[DependencyNode; 4]> = nodes.into();
    let signature = parse_websocket_signature(py, func, path, &deps)?;
    Ok((deps, signature))
}
use http_route::RouteDecorator;
use options::{RouteOptions, extract_bound};
use pyo3::Bound;
use pyo3::exceptions::PyAssertionError;
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::PyList;
use pyo3::types::{PyCFunction, PyDict, PyTuple};
use smallvec::SmallVec;
use std::sync::Arc;

pub(crate) fn security_requirements(
    py: Python<'_>,
    nodes: &[DependencyNode],
) -> Vec<RouteSecurityRequirement> {
    nodes
        .iter()
        .filter_map(|node| {
            let bound = node.func.bind(py);
            let spec = describe_scheme(py, bound)?;
            Some(RouteSecurityRequirement {
                scheme: Arc::new(CompiledSecurityScheme {
                    name: spec.name,
                    description: spec.description,
                    scopes: spec.scopes,
                    kind: spec.kind,
                }),
                scopes: node.scopes.clone(),
            })
        })
        .collect()
}

/// The name of a tag: a `str`, or the value of an `Enum` member, as FastAPI's `tags: list[str | Enum]` allows.
fn tag_name(tag: &Bound<'_, PyAny>) -> Option<String> {
    tag.extract()
        .ok()
        .or_else(|| tag.getattr("value").ok()?.extract().ok())
}

/// The names in a `tags` argument; a value that cannot be iterated gives no tags.
pub(crate) fn parse_tags(tags: Option<&Bound<'_, PyAny>>) -> Vec<String> {
    tags.and_then(|tags| tags.try_iter().ok())
        .into_iter()
        .flatten()
        .filter_map(|item| tag_name(&item.ok()?))
        .collect()
}

/// Adds each tag of `extra` that `base` does not have, in the order of `extra`.
pub(crate) fn merge_tags<T>(
    mut base: Vec<String>,
    extra: impl IntoIterator<Item = T>,
) -> Vec<String>
where
    T: AsRef<str> + Into<String>,
{
    for tag in extra {
        if !base.iter().any(|known| known == tag.as_ref()) {
            base.push(tag.into());
        }
    }
    base
}

/// Starlette asserts that every routed path starts with `/`.
pub(crate) fn ensure_routed_path(path: &str) -> PyResult<()> {
    if !path.starts_with('/') {
        return Err(PyAssertionError::new_err(
            "Routed paths must start with '/'",
        ));
    }
    ensure_path_template(path)
}

/// Starlette's `Mount` also takes the empty path, which is the root path.
pub(crate) fn mount_path(path: String) -> PyResult<String> {
    if path.is_empty() {
        return Ok("/".to_owned());
    }
    ensure_routed_path(&path)?;
    Ok(path)
}

/// Starlette's `compile_path` rejects an unknown convertor and a parameter name that appears twice.
pub(crate) fn ensure_path_template(path: &str) -> PyResult<()> {
    if let Some(kind) = extract_path_convertors(path)
        .iter()
        .find(|kind| !matches!(kind.as_str(), "str" | "path" | "int" | "float" | "uuid"))
    {
        return Err(PyAssertionError::new_err(format!(
            "Unknown path convertor '{kind}'"
        )));
    }
    let names = extract_path_param_names(path);
    let mut repeated: Vec<&str> = (0..names.len())
        .filter(|&i| names[..i].contains(&names[i]))
        .map(|i| names[i].as_str())
        .collect();
    repeated.sort_unstable();
    repeated.dedup();
    if repeated.is_empty() {
        return Ok(());
    }
    let ending = if repeated.len() > 1 { "s" } else { "" };
    Err(PyValueError::new_err(format!(
        "Duplicated param name{ending} {} at path {path}",
        repeated.join(", ")
    )))
}

#[inline]
fn func_name(func: &Bound<'_, PyAny>) -> String {
    func.getattr("__name__")
        .or_else(|_| func.get_type().getattr("__name__"))
        .and_then(|n| n.extract::<String>())
        .unwrap_or_default()
}

impl PyAPIRouter {
    /// The decorator that adds one route for the methods in `methods`.
    pub fn create_method_decorator_kw(
        &self,
        py: Python<'_>,
        methods: DeclaredMethods,
        path: String,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        self.ensure_mutable()?;
        ensure_path_template(&path)?;

        let merged_kwargs = self.kwargs_with_router_callbacks(py, kwargs)?;
        let kwargs = merged_kwargs.as_ref().or(kwargs);
        let decorator = RouteDecorator {
            opts: RouteOptions::from_kwargs(py, kwargs, &self.tags, self.deprecated)?,
            methods,
            path,
            include_in_schema: self.include_in_schema,
            default_response_class: self
                .default_response_class
                .as_ref()
                .map(|class| class.clone_ref(py)),
            route_class: extract_bound(kwargs, "route_class_override")
                .filter(|class| !class.is_none())
                .map(Bound::unbind)
                .or_else(|| self.route_class.clone()),
            unique_id_function: self.generate_unique_id_function.clone(),
            dependencies: self.dependencies.clone(),
            routes: Arc::clone(&self.route_entries),
            frozen: Arc::clone(&self.frozen),
        };
        let closure = move |args: &Bound<'_, PyTuple>,
                            _kwargs: Option<&Bound<'_, PyDict>>|
              -> PyResult<Py<PyAny>> {
            let func = args.get_item(0)?;
            decorator.register(args.py(), &func)?;
            Ok(func.unbind())
        };
        PyCFunction::new_closure(py, None, None, closure).map(Into::into)
    }

    /// A copy of the route options with the callbacks of the router before the callbacks of the
    /// route. `None` when the router has no callbacks.
    fn kwargs_with_router_callbacks<'py>(
        &self,
        py: Python<'py>,
        kwargs: Option<&Bound<'py, PyDict>>,
    ) -> PyResult<Option<Bound<'py, PyDict>>> {
        let Some(router_callbacks) = &self.callbacks else {
            return Ok(None);
        };
        let copy = match kwargs {
            Some(kwargs) => kwargs.copy()?,
            None => PyDict::new(py),
        };
        let callbacks = PyList::empty(py);
        for callback in router_callbacks.bind(py).try_iter()? {
            callbacks.append(callback?)?;
        }
        if let Some(route_callbacks) = copy.get_item("callbacks")?
            && !route_callbacks.is_none()
        {
            for callback in route_callbacks.try_iter()? {
                callbacks.append(callback?)?;
            }
        }
        copy.set_item("callbacks", callbacks)?;
        Ok(Some(copy))
    }

    pub fn create_ws_decorator(
        &self,
        py: Python<'_>,
        path: String,
        name: Option<String>,
        dependencies: Option<Py<PyAny>>,
        route_class: WebSocketRouteClass,
    ) -> PyResult<Py<PyAny>> {
        self.ensure_mutable()?;
        let websockets = Arc::clone(&self.websocket_entries);
        let router_dependencies = self.dependencies.clone();
        let frozen = Arc::clone(&self.frozen);
        let closure = move |args: &Bound<'_, PyTuple>,
                            _kwargs: Option<&Bound<'_, PyDict>>|
              -> PyResult<Py<PyAny>> {
            let py = args.py();
            let func: Py<PyAny> = args.get_item(0)?.unbind();

            ensure_unfrozen(&frozen)?;
            let markers =
                chained_markers(py, &[router_dependencies.as_ref(), dependencies.as_ref()])?;
            let (deps, signature) = websocket_plan(py, func.bind(py), &path, &markers)?;

            let entry = WebSocketEntry {
                path: path.clone(),
                name: name.clone().unwrap_or_else(|| func_name(func.bind(py))),
                handler: func.clone_ref(py),
                websocket_arg: signature.websocket_arg,
                injected: signature.injected,
                params: signature.params,
                deps,
                dependency_markers: markers,
                dependency_overrides: None,
                host: None,
                route_class,
            };
            websockets.lock().push(entry);
            Ok(func)
        };
        PyCFunction::new_closure(py, None, None, closure).map(Into::into)
    }

    /// The decorator of `api_route`: like FastAPI, one route has all the methods.
    pub(crate) fn create_api_route_decorator(
        &self,
        py: Python<'_>,
        path: &str,
        methods: Option<&Bound<'_, PyAny>>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        self.create_method_decorator_kw(py, declared_methods(methods)?, path.to_owned(), kwargs)
    }

    pub(crate) fn add_starlette_route(
        &self,
        py: Python<'_>,
        path: &str,
        endpoint: &Bound<'_, PyAny>,
        methods: Option<Vec<String>>,
        name: Option<String>,
        include_in_schema: bool,
    ) -> PyResult<()> {
        let mut methods = match methods {
            Some(methods) => methods
                .iter()
                .map(|method| parse_http_method(method))
                .collect::<PyResult<DeclaredMethods>>()?,
            None => HttpMethod::GET.into(),
        };
        // Starlette's `Route` answers HEAD wherever it allows GET.
        if methods.iter().any(|method| method == HttpMethod::GET) {
            methods.add(HttpMethod::HEAD);
        }
        let wrapped = py_helpers(py)?
            .getattr("request_endpoint")?
            .call1((endpoint,))?;
        let kwargs = PyDict::new(py);
        kwargs.set_item("name", name.unwrap_or_else(|| func_name(endpoint)))?;
        kwargs.set_item("include_in_schema", false)?;
        self.add_api_route_impl(py, path, &wrapped, methods, &kwargs)?;
        let starlette_route = StarletteRoute {
            endpoint: endpoint.clone().unbind(),
            include_in_schema,
        };
        mark_plain_route(&mut self.route_entries.lock(), &starlette_route);
        Ok(())
    }

    /// Adds the route of `endpoint` for the methods in `methods`.
    pub(crate) fn add_api_route_impl(
        &self,
        py: Python<'_>,
        path: &str,
        endpoint: &Bound<'_, PyAny>,
        methods: DeclaredMethods,
        kwargs: &Bound<'_, PyDict>,
    ) -> PyResult<()> {
        self.create_method_decorator_kw(py, methods, path.to_owned(), Some(kwargs))?
            .call1(py, (endpoint,))?;
        Ok(())
    }
}

/// Marks the entries of the last declaration as the plain Starlette route `starlette_route`.
/// The entries of one declaration share the route object of the last entry.
fn mark_plain_route(entries: &mut [RouteEntry], starlette_route: &StarletteRoute) {
    let Some(added) = entries.last().map(|entry| Arc::clone(&entry.route_object)) else {
        return;
    };
    entries
        .iter_mut()
        .rev()
        .take_while(|entry| Arc::ptr_eq(&entry.route_object, &added))
        .for_each(|entry| entry.starlette_route = Some(starlette_route.clone()));
}
