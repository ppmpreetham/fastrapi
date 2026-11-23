//! The construction of route decorators for `APIRouter`.
//! It reads the route options from the keyword arguments and analyzes the route handler.
//! It then adds the HTTP route or the WebSocket route to the router.

mod http_route;
mod options;

pub(crate) use options::{add_api_route_kwargs, ensure_route_options};

use super::router::PyAPIRouter;
use super::tree::{chained_markers, ensure_unfrozen};
use crate::ffi::compat::py_helpers;
use crate::ffi::routing::parse_http_method;
use fastrapi_core::method::HttpMethod;
use fastrapi_core::path::{extract_path_convertors, extract_path_param_names};
use fastrapi_core::security::{CompiledSecurityScheme, RouteSecurityRequirement};
use fastrapi_routing::analysis::parse_websocket_signature;
use fastrapi_routing::dependencies::{
    DependencyNode, merge_dependencies, parse_dependencies, parse_external_dependencies,
};
use fastrapi_routing::route::WebSocketEntry;
use fastrapi_routing::security::describe_scheme;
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
    pub fn create_method_decorator_kw(
        &self,
        py: Python<'_>,
        method: HttpMethod,
        path: String,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        self.ensure_mutable()?;
        ensure_path_template(&path)?;

        let merged_kwargs = self.kwargs_with_router_callbacks(py, kwargs)?;
        let kwargs = merged_kwargs.as_ref().or(kwargs);
        let decorator = RouteDecorator {
            opts: RouteOptions::from_kwargs(py, kwargs, &self.tags, self.deprecated)?,
            method,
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

            let path_param_names = extract_path_param_names(&path);
            ensure_unfrozen(&frozen)?;
            let mut nodes = parse_dependencies(py, func.bind(py), &path_param_names)?;
            let markers =
                chained_markers(py, &[router_dependencies.as_ref(), dependencies.as_ref()])?;
            if !markers.is_empty() {
                let external = parse_external_dependencies(py, &markers, &path_param_names)?;
                nodes = merge_dependencies(external, nodes);
            }
            let deps: SmallVec<[DependencyNode; 4]> = nodes.into();
            let signature = parse_websocket_signature(py, func.bind(py), &path, &deps)?;

            let entry = WebSocketEntry {
                path: path.clone(),
                name: name.clone().unwrap_or_else(|| func_name(func.bind(py))),
                handler: func.clone_ref(py),
                websocket_arg: signature.websocket_arg,
                params: signature.params,
                deps,
                dependency_overrides: None,
                host: None,
            };
            websockets.lock().push(entry);
            Ok(func)
        };
        PyCFunction::new_closure(py, None, None, closure).map(Into::into)
    }

    pub(crate) fn create_api_route_decorator(
        &self,
        py: Python<'_>,
        path: &str,
        methods: Option<Vec<String>>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let decorators = methods
            .unwrap_or_else(|| vec!["GET".to_owned()])
            .into_iter()
            .map(|method| {
                let http_method = parse_http_method(&method)?;
                self.create_method_decorator_kw(py, http_method, path.to_owned(), kwargs)
            })
            .collect::<PyResult<Vec<_>>>()?;
        let closure = move |args: &Bound<'_, PyTuple>,
                            _kwargs: Option<&Bound<'_, PyDict>>|
              -> PyResult<Py<PyAny>> {
            let func = args.get_item(0)?;
            if decorators.is_empty() {
                return Err(PyAssertionError::new_err(()));
            }
            for decorator in &decorators {
                decorator.bind(args.py()).call1((&func,))?;
            }
            Ok(func.unbind())
        };
        PyCFunction::new_closure(py, None, None, closure).map(Into::into)
    }

    pub(crate) fn add_starlette_route(
        &self,
        py: Python<'_>,
        path: &str,
        endpoint: &Bound<'_, PyAny>,
        methods: Option<Vec<String>>,
        name: Option<String>,
        _include_in_schema: bool,
    ) -> PyResult<()> {
        let mut methods = methods.unwrap_or_else(|| vec!["GET".to_owned()]);
        // Starlette's `Route` answers HEAD wherever it allows GET.
        if methods
            .iter()
            .any(|method| method.eq_ignore_ascii_case("GET"))
            && !methods
                .iter()
                .any(|method| method.eq_ignore_ascii_case("HEAD"))
        {
            methods.push("HEAD".to_owned());
        }
        let wrapped = py_helpers(py)?
            .getattr("request_endpoint")?
            .call1((endpoint,))?;
        let kwargs = PyDict::new(py);
        kwargs.set_item("name", name.unwrap_or_else(|| func_name(endpoint)))?;
        kwargs.set_item("include_in_schema", false)?;
        self.add_api_route_impl(py, path, &wrapped, Some(methods), &kwargs)
    }

    pub(crate) fn add_api_route_impl(
        &self,
        py: Python<'_>,
        path: &str,
        endpoint: &Bound<'_, PyAny>,
        methods: Option<Vec<String>>,
        kwargs: &Bound<'_, PyDict>,
    ) -> PyResult<()> {
        if !endpoint.is_callable() {
            return Err(PyAssertionError::new_err("An endpoint must be a callable"));
        }
        let methods = methods.unwrap_or_else(|| vec!["GET".to_string()]);
        if methods.is_empty() {
            return Err(PyAssertionError::new_err(()));
        }
        for method in methods {
            let decorator = self.create_method_decorator_kw(
                py,
                parse_http_method(&method)?,
                path.to_owned(),
                Some(kwargs),
            )?;
            decorator.call1(py, (endpoint.clone(),))?;
        }
        Ok(())
    }
}
