//! The plan building for the dependencies of a route.
//! This module flattens the `Depends` and `Security` markers of a callable into nodes.
//! It is the one owner of the cache key, the scope of a dependency and the security scopes of a node.

use super::node::{BodyFields, CacheKey, DependencyNode, DependencyScope, InjectionType};
use super::schemes::adapt_security_schemes;
use crate::annotations::connection_kind;
use crate::params;
use crate::route::{ParsedParameter, embeds_body_fields};
use crate::security::describe_scheme;
use fastrapi_core::params::ParameterSource;
use fastrapi_http::exceptions::PyDependencyScopeError;
use fastrapi_http::responses::PyResponse;
use fastrapi_pyutil::cached_py_import;
use fastrapi_pyutil::call::ArgName;
use pyo3::exceptions::PyAssertionError;
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::types::{PyAny, PyString, PyTuple, PyType};
use smallvec::SmallVec;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

cached_py_import!(STARLETTE_RESPONSE, "starlette.responses", "Response");
cached_py_import!(TYPING_ANY, "typing", "Any");

struct ParserKeys<'py> {
    parameters: &'py Bound<'py, PyString>,
    items: &'py Bound<'py, PyString>,
    default: &'py Bound<'py, PyString>,
    dependency: &'py Bound<'py, PyString>,
    annotation: &'py Bound<'py, PyString>,
    scopes: &'py Bound<'py, PyString>,
    use_cache: &'py Bound<'py, PyString>,
    scope: &'py Bound<'py, PyString>,
}

impl<'py> ParserKeys<'py> {
    fn new(py: Python<'py>) -> Self {
        Self {
            parameters: intern!(py, "parameters"),
            items: intern!(py, "items"),
            default: intern!(py, "default"),
            dependency: intern!(py, "dependency"),
            annotation: intern!(py, "annotation"),
            scopes: intern!(py, "scopes"),
            use_cache: intern!(py, "use_cache"),
            scope: intern!(py, "scope"),
        }
    }
}

#[derive(Clone, Copy)]
struct MarkerOptions {
    use_cache: bool,
    scope: Option<DependencyScope>,
}

impl MarkerOptions {
    const ROOT: Self = Self {
        use_cache: true,
        scope: None,
    };

    fn of(marker: &Bound<'_, PyAny>, keys: &ParserKeys<'_>) -> Self {
        Self {
            use_cache: marker
                .getattr(keys.use_cache)
                .ok()
                .and_then(|value| value.is_truthy().ok())
                .unwrap_or(true),
            scope: marker
                .getattr(keys.scope)
                .ok()
                .and_then(|value| DependencyScope::of(&value)),
        }
    }
}

/// The dependencies already flattened, so that a cached dependency is parsed once.
#[derive(Default)]
struct Visited {
    nodes: HashMap<CacheKey, usize>,
    /// Whether a callable uses scopes through its signature, its sub-dependencies or by being a security scheme, as FastAPI's `_uses_scopes`.
    uses_scopes: HashMap<u64, bool>,
}

/// Where a callable sits in the dependency tree of an endpoint.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Depth {
    /// The endpoint itself, whose dependencies are top-level.
    Endpoint,
    /// A dependency the endpoint receives, or a dependency of the route.
    TopLevel,
    /// A sub-dependency of another dependency.
    Nested,
}

impl Depth {
    const fn child(self) -> Self {
        match self {
            Self::Endpoint => Self::TopLevel,
            Self::TopLevel | Self::Nested => Self::Nested,
        }
    }
}

pub fn parse_dependencies(
    py: Python,
    func: &Bound<PyAny>,
    path_param_names: &[String],
) -> PyResult<Vec<DependencyNode>> {
    let keys = ParserKeys::new(py);
    let mut flat_plan = Vec::new();
    let mut visited = Visited::default();

    extract_and_flatten(
        py,
        &keys,
        func,
        path_param_names,
        Depth::Endpoint,
        None,
        &[],
        &[],
        MarkerOptions::ROOT,
        &mut flat_plan,
        &mut visited,
    )?;

    flat_plan.pop();
    adapt_security_schemes(py, &mut flat_plan);
    Ok(flat_plan)
}

pub fn parse_external_dependencies(
    py: Python<'_>,
    markers: &[Py<PyAny>],
    path_param_names: &[String],
) -> PyResult<Vec<DependencyNode>> {
    let keys = ParserKeys::new(py);
    let mut flat_plan = Vec::new();
    let mut visited = Visited::default();

    for marker in markers {
        let marker = marker.bind(py);
        let callable = marker
            .getattr(keys.dependency)
            .ok()
            .filter(|dependency| !dependency.is_none())
            .unwrap_or_else(|| marker.clone());
        if params::is_dependency_marker(marker) && !callable.is_callable() {
            return Err(PyAssertionError::new_err(
                "A parameter-less dependency must have a callable dependency",
            ));
        }
        let scopes = marker_scopes(&keys, marker);
        extract_and_flatten(
            py,
            &keys,
            &callable,
            path_param_names,
            Depth::TopLevel,
            None,
            &[],
            &scopes,
            MarkerOptions::of(marker, &keys),
            &mut flat_plan,
            &mut visited,
        )?;
    }

    adapt_security_schemes(py, &mut flat_plan);
    Ok(flat_plan)
}

#[must_use]
pub fn merge_dependencies(
    mut merged: Vec<DependencyNode>,
    nodes: Vec<DependencyNode>,
) -> Vec<DependencyNode> {
    let mut positions: SmallVec<[usize; 8]> = SmallVec::with_capacity(nodes.len());
    for mut node in nodes {
        for (_, injection) in &mut node.injection_plan {
            if let InjectionType::Dependency(target) = injection {
                *target = positions[*target];
            }
        }
        let cached = node
            .use_cache
            .then(|| {
                merged
                    .iter()
                    .position(|other| other.cache_key == node.cache_key)
            })
            .flatten();
        let position = if let Some(position) = cached {
            let target = &mut merged[position];
            target.is_top_level |= node.is_top_level;
            target.bindings.extend(node.bindings);
            position
        } else {
            node.index = merged.len();
            merged.push(node);
            merged.len() - 1
        };
        positions.push(position);
    }
    merged
}

/// The entries of a `dependencies=[...]` argument. Like FastAPI, which reads `.dependency` of each,
/// a plain callable raises `AttributeError`, and a value that is not iterable raises `TypeError`.
/// The markers of a `dependencies` list, without a check of what they are.
pub fn listed_dependency_markers(
    py: Python<'_>,
    dependencies: Option<&Py<PyAny>>,
) -> PyResult<Vec<Py<PyAny>>> {
    let Some(dependencies) = dependencies
        .map(|dependencies| dependencies.bind(py))
        .filter(|dependencies| !dependencies.is_none())
    else {
        return Ok(Vec::new());
    };
    dependencies
        .try_iter()?
        .map(|marker| marker.map(Bound::unbind))
        .collect()
}

/// The markers of a `dependencies` list. Like FastAPI, which reads `marker.dependency`, a
/// value that is not a marker raises `AttributeError`.
pub fn collect_dependency_markers(
    py: Python<'_>,
    dependencies: Option<&Py<PyAny>>,
) -> PyResult<Vec<Py<PyAny>>> {
    let markers = listed_dependency_markers(py, dependencies)?;
    let keys = ParserKeys::new(py);
    for marker in &markers {
        marker.bind(py).getattr(keys.dependency)?;
    }
    Ok(markers)
}

/// The scopes a `SecurityScopes` parameter receives: the parent scopes, then each own scope not already listed, as FastAPI's `_get_oauth_scopes`.
fn oauth_scopes(parent_scopes: &[String], own_scopes: &[String]) -> Vec<String> {
    let mut scopes = parent_scopes.to_vec();
    for scope in own_scopes {
        if !scopes.contains(scope) {
            scopes.push(scope.clone());
        }
    }
    scopes
}

/// Flattens `func` and its sub-dependencies into `flat_plan`, and returns its index and whether it uses scopes.
fn extract_and_flatten(
    py: Python,
    keys: &ParserKeys<'_>,
    func: &Bound<PyAny>,
    path_param_names: &[String],
    depth: Depth,
    parent_param_name: Option<&str>,
    parent_scopes: &[String],
    own_scopes: &[String],
    options: MarkerOptions,
    flat_plan: &mut Vec<DependencyNode>,
    visited: &mut Visited,
) -> PyResult<(usize, bool)> {
    let use_cache = options.use_cache;
    let is_top_level = depth != Depth::Nested;
    let func_id = func.as_ptr() as u64;
    let security_scopes = oauth_scopes(parent_scopes, own_scopes);
    let is_async_generator = params::CallableKind::AsyncGenerator.matches(func)?;
    let is_generator = !is_async_generator && params::CallableKind::Generator.matches(func)?;
    let scope = options
        .scope
        .or_else(|| (is_generator || is_async_generator).then_some(DependencyScope::Request));
    let cache_key = |uses_scopes: bool| {
        CacheKey::new(
            func_id,
            uses_scopes.then_some(security_scopes.as_slice()),
            scope,
        )
    };

    if let Some(&calls_use_scopes) = visited.uses_scopes.get(&func_id) {
        let uses_scopes = calls_use_scopes || !own_scopes.is_empty();
        if use_cache && let Some(&idx) = visited.nodes.get(&cache_key(uses_scopes)) {
            if is_top_level {
                let node = &mut flat_plan[idx];
                node.is_top_level = true;
                node.bindings
                    .extend(parent_param_name.map(|name| ArgName::intern(py, name)));
            }
            return Ok((idx, uses_scopes));
        }
    }

    let parent = Parent {
        func,
        depth,
        scopes: &[parent_scopes, own_scopes].concat(),
        yields_in_request_scope: (is_generator || is_async_generator)
            && scope == Some(DependencyScope::Request),
    };
    let plan = plan_parameters(py, keys, path_param_names, &parent, flat_plan, visited)?;
    visited.uses_scopes.insert(func_id, plan.uses_scopes);
    let uses_scopes = plan.uses_scopes || !own_scopes.is_empty();
    let is_async = params::CallableKind::Coroutine.matches(func)?;

    let node_index = flat_plan.len();
    flat_plan.push(DependencyNode {
        cache_key: cache_key(uses_scopes),
        func: func.as_unbound().clone(),
        call: func.as_unbound().clone(),
        is_async,
        is_generator,
        is_async_generator,
        index: node_index,
        bindings: parent_param_name
            .filter(|_| is_top_level)
            .map(|name| ArgName::intern(py, name))
            .into_iter()
            .collect(),
        scopes: security_scopes.into(),
        use_cache,
        function_scope: options.scope == Some(DependencyScope::Function),
        is_top_level,
        injection_plan: plan.injection_plan,
        needs_request_object: plan.needs_request_object,
        context_factory: Arc::new(OnceLock::new()),
        call_layout: None,
        runs_python: true,
    });

    visited
        .nodes
        .entry(flat_plan[node_index].cache_key.clone())
        .or_insert(node_index);

    Ok((node_index, uses_scopes))
}

/// The callable whose parameters `flatten_sub_dependencies` reads.
struct Parent<'a, 'py> {
    func: &'a Bound<'py, PyAny>,
    depth: Depth,
    /// The scopes of its parents, then its own scopes.
    scopes: &'a [String],
    /// Whether it is a generator with the scope `request`, which cannot depend on the scope `function`.
    yields_in_request_scope: bool,
}

type SubDependencies = SmallVec<[(String, usize); 4]>;

/// What the parameters of a callable give to its node.
struct ParameterPlan {
    injection_plan: Vec<(ArgName, InjectionType)>,
    needs_request_object: bool,
    /// Whether the callable uses scopes through its signature, its sub-dependencies or by being a security scheme.
    uses_scopes: bool,
}

/// Flattens the sub-dependencies of `parent` and builds the injection plan of its parameters.
fn plan_parameters(
    py: Python<'_>,
    keys: &ParserKeys<'_>,
    path_param_names: &[String],
    parent: &Parent<'_, '_>,
    flat_plan: &mut Vec<DependencyNode>,
    visited: &mut Visited,
) -> PyResult<ParameterPlan> {
    let signature = params::resolved_signature(parent.func)?;
    let parameters = signature.getattr(keys.parameters)?;
    let (sub_deps, sub_deps_use_scopes) = flatten_sub_dependencies(
        py,
        keys,
        &parameters,
        path_param_names,
        parent,
        flat_plan,
        visited,
    )?;
    let (injection_plan, needs_request_object) =
        build_injection_plan(py, &parameters, path_param_names, &sub_deps, keys)?;
    let uses_scopes = sub_deps_use_scopes
        || injection_plan
            .iter()
            .any(|(_, injection)| matches!(injection, InjectionType::SecurityScopes))
        || describe_scheme(py, parent.func).is_some();
    Ok(ParameterPlan {
        injection_plan: injection_plan
            .into_iter()
            .map(|(name, injection)| (ArgName::intern(py, &name), injection))
            .collect(),
        needs_request_object,
        uses_scopes,
    })
}

/// Flattens the dependencies in the parameters of `parent`.
/// Returns the parameter name and the node index of each one, and whether one of them uses scopes.
fn flatten_sub_dependencies(
    py: Python<'_>,
    keys: &ParserKeys<'_>,
    parameters: &Bound<'_, PyAny>,
    path_param_names: &[String],
    parent: &Parent<'_, '_>,
    flat_plan: &mut Vec<DependencyNode>,
    visited: &mut Visited,
) -> PyResult<(SubDependencies, bool)> {
    let mut sub_deps = SubDependencies::new();
    let mut use_scopes = false;
    for item in parameters.call_method0(keys.items)?.try_iter()? {
        let pair = item?.cast_into::<PyTuple>()?;
        let param_name = pair.get_item(0)?;
        let param_obj = pair.get_item(1)?;
        let param_name_str: &str = param_name.cast::<PyString>()?.to_str()?;
        if param_name_str == "return" {
            continue;
        }
        let Some(marker) = dependency_marker(py, keys, &param_name, &param_obj)? else {
            continue;
        };
        let Some(target_callable) = marker_target(keys, &marker, &param_obj) else {
            continue;
        };
        let own_scopes = marker_scopes(keys, &marker);
        let options = MarkerOptions::of(&marker, keys);
        if parent.yields_in_request_scope && options.scope == Some(DependencyScope::Function) {
            return Err(scope_error(py, parent.func));
        }
        let (target_index, child_uses_scopes) = extract_and_flatten(
            py,
            keys,
            &target_callable,
            path_param_names,
            parent.depth.child(),
            Some(param_name_str),
            parent.scopes,
            &own_scopes,
            options,
            flat_plan,
            visited,
        )?;
        use_scopes |= child_uses_scopes;
        sub_deps.push((param_name_str.to_owned(), target_index));
    }
    Ok((sub_deps, use_scopes))
}

/// The dependency marker of a parameter: the one in `Annotated`, or the default value.
fn dependency_marker<'py>(
    py: Python<'py>,
    keys: &ParserKeys<'py>,
    param_name: &Bound<'py, PyAny>,
    param_obj: &Bound<'py, PyAny>,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    let Ok(default) = param_obj.getattr(keys.default) else {
        return Ok(None);
    };
    let annotated = params::find_annotated_dependency_marker(param_obj);
    if annotated.is_some() && params::is_dependency_marker(&default) {
        return Err(PyAssertionError::new_err(format!(
            "Cannot specify `Depends` in `Annotated` and default value together for {}",
            param_name.repr()?
        )));
    }
    Ok(annotated
        .or_else(|| (!params::is_inspect_empty(py, &default)).then_some(default))
        .filter(|marker| params::is_dependency_marker(marker)))
}

/// The callable of a marker: its `dependency`, or the annotation of the parameter for `Depends()`.
/// like fastapi, an unannotated `Depends()` calls `typing.Any`.
fn marker_target<'py>(
    keys: &ParserKeys<'py>,
    marker: &Bound<'py, PyAny>,
    param_obj: &Bound<'py, PyAny>,
) -> Option<Bound<'py, PyAny>> {
    let dependency = marker.getattr(keys.dependency).ok()?;
    if !dependency.is_none() {
        return Some(dependency);
    }
    let annotation = param_obj.getattr(keys.annotation).ok()?;
    let py = annotation.py();
    if params::is_inspect_empty(py, &annotation) {
        return TYPING_ANY.get(py).ok().cloned();
    }
    Some(params::base_annotation(&annotation))
}

/// The `scopes` of a `Security` marker. A marker without scopes gives an empty list.
fn marker_scopes(keys: &ParserKeys<'_>, marker: &Bound<'_, PyAny>) -> Vec<String> {
    marker
        .getattr(keys.scopes)
        .ok()
        .and_then(|value| extract_string_list(&value))
        .unwrap_or_default()
}

/// The error for a generator with the scope `request` that depends on a dependency with the scope `function`.
fn scope_error(py: Python<'_>, func: &Bound<'_, PyAny>) -> PyErr {
    let name = func
        .getattr(intern!(py, "__name__"))
        .map_or_else(|_| "<unnamed_callable>".into(), |name| name.to_string());
    PyErr::from_type(
        py.get_type::<PyDependencyScopeError>(),
        format!(
            "The dependency \"{name}\" has a scope of \"request\", it cannot depend on dependencies with scope \"function\"."
        ),
    )
}

fn build_injection_plan(
    py: Python,
    parameters: &Bound<PyAny>,
    path_param_names: &[String],
    sub_deps: &[(String, usize)],
    keys: &ParserKeys<'_>,
) -> PyResult<(Vec<(String, InjectionType)>, bool)> {
    let mut plan = Vec::new();
    let mut body_params = Vec::new();
    let mut needs_request_object = false;
    let parameters = parameters.call_method0(keys.items)?;

    for item in parameters.try_iter()? {
        let pair = item?.cast_into::<PyTuple>()?;
        let key = pair.get_item(0)?;
        let name: String = key.extract()?;
        let param = pair.get_item(1)?;

        if name == "return" {
            continue;
        }

        if let Some((_, target_idx)) = sub_deps.iter().find(|(param_name, _)| param_name == &name) {
            plan.push((name, InjectionType::Dependency(*target_idx)));
            continue;
        }

        let special_injection = param.getattr(keys.annotation).ok().and_then(|ann| {
            if is_connection_annotation(py, &ann) {
                return Some(InjectionType::Request);
            }
            if is_response_annotation(py, &ann) {
                return Some(InjectionType::Response);
            }
            (params::injected_source(py, &ann) == Some(ParameterSource::SecurityScopes))
                .then_some(InjectionType::SecurityScopes)
        });

        if special_injection.is_some() {
            params::assert_no_field_info(py, &param.getattr(keys.annotation)?)?;
        }
        match special_injection {
            Some(InjectionType::Request) => {
                plan.push((name, InjectionType::Request));
                needs_request_object = true;
            }
            Some(injection) => {
                plan.push((name, injection));
            }
            None => {
                let parsed_param =
                    params::parse_parameter_spec(py, &name, &param, path_param_names)?;
                if parsed_param.source == ParameterSource::Body {
                    body_params.push(parsed_param);
                } else {
                    plan.push((name, InjectionType::Parameter(Box::new(parsed_param))));
                }
            }
        }
    }

    plan.extend(body_injection(body_params));
    Ok((plan, needs_request_object))
}

/// The one injection of all the body fields of a node, named after its first field.
fn body_injection(params: Vec<ParsedParameter>) -> Option<(String, InjectionType)> {
    let name = params.first()?.name.clone();
    let embed = embeds_body_fields(&params.iter().collect::<SmallVec<[_; 4]>>());
    Some((
        name,
        InjectionType::Body(Box::new(BodyFields {
            params: params.into_boxed_slice(),
            embed,
        })),
    ))
}

fn is_connection_annotation(py: Python<'_>, annotation: &Bound<'_, PyAny>) -> bool {
    connection_kind(py, annotation).is_some()
}

pub(crate) fn is_response_annotation(py: Python<'_>, annotation: &Bound<'_, PyAny>) -> bool {
    let annotation = params::base_annotation(annotation);
    let Ok(class) = annotation.cast::<PyType>() else {
        return false;
    };
    class.is_subclass_of::<PyResponse>().unwrap_or(false)
        || STARLETTE_RESPONSE
            .get(py)
            .is_ok_and(|base| class.is_subclass(base).unwrap_or(false))
}

fn extract_string_list(value: &Bound<'_, PyAny>) -> Option<Vec<String>> {
    value.try_iter().ok().map(|iter| {
        iter.filter_map(|item| item.ok()?.extract::<String>().ok())
            .collect()
    })
}
