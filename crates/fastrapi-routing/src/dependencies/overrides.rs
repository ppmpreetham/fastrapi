//! The plan of a request when `dependency_overrides` is not empty.
//! The plan is built again with the replacements and kept until the overrides change.

use super::node::{DependencyNode, InjectionType};
use super::plan::parse_external_dependencies;
use crate::params::PathParams;
use parking_lot::Mutex;
use pyo3::exceptions::PyRuntimeError;
use pyo3::prelude::*;
use pyo3::types::{PyAny, PyDict};
use std::collections::HashMap;
use std::sync::Arc;

pub struct OverridePlan {
    pub nodes: Vec<DependencyNode>,
    pub needs_request: bool,
    pub needs_response: bool,
}

type OverrideSnapshot = Vec<(Py<PyAny>, Py<PyAny>)>;

/// The override plan of one route, kept with the path parameters the replacements are parsed for.
pub struct OverrideCache {
    paths: PathParams,
    plan: Mutex<Option<(OverrideSnapshot, Arc<OverridePlan>)>>,
}

impl OverrideCache {
    #[must_use]
    pub fn new(paths: PathParams) -> Self {
        Self {
            paths,
            plan: Mutex::default(),
        }
    }
}

impl Clone for OverrideCache {
    fn clone(&self) -> Self {
        Self::new(self.paths.clone())
    }
}

pub enum RequestPlan<'a> {
    Static(&'a [DependencyNode]),
    Overridden(Arc<OverridePlan>),
}

impl RequestPlan<'_> {
    #[must_use]
    pub fn nodes(&self) -> &[DependencyNode] {
        match self {
            Self::Static(nodes) => nodes,
            Self::Overridden(plan) => &plan.nodes,
        }
    }
}

pub fn request_plan<'a>(
    py: Python<'_>,
    plan: &'a [DependencyNode],
    overrides: Option<&Py<PyAny>>,
    cache: &OverrideCache,
) -> PyResult<RequestPlan<'a>> {
    let Some(overrides) = overrides else {
        return Ok(RequestPlan::Static(plan));
    };
    let overrides = overrides.bind(py).cast::<PyDict>()?;
    if overrides.is_empty() {
        return Ok(RequestPlan::Static(plan));
    }
    if let Some((snapshot, cached)) = cache.plan.lock().as_ref()
        && snapshot_matches(snapshot, overrides)
    {
        return Ok(RequestPlan::Overridden(Arc::clone(cached)));
    }
    let nodes = override_nodes(py, plan, overrides, &cache.paths)?;
    let computed = Arc::new(OverridePlan {
        needs_request: nodes.iter().any(|node| node.needs_request_object),
        needs_response: nodes.iter().any(|node| {
            node.injection_plan
                .iter()
                .any(|(_, injection)| matches!(injection, InjectionType::Response))
        }),
        nodes,
    });
    let snapshot = overrides
        .iter()
        .map(|(key, value)| (key.unbind(), value.unbind()))
        .collect();
    *cache.plan.lock() = Some((snapshot, Arc::clone(&computed)));
    Ok(RequestPlan::Overridden(computed))
}

fn snapshot_matches(snapshot: &OverrideSnapshot, overrides: &Bound<'_, PyDict>) -> bool {
    snapshot.len() == overrides.len()
        && snapshot.iter().zip(overrides.iter()).all(
            |((key, value), (current_key, current_value))| {
                key.is(&current_key) && value.is(&current_value)
            },
        )
}

fn override_nodes(
    py: Python<'_>,
    plan: &[DependencyNode],
    overrides: &Bound<'_, PyDict>,
    paths: &PathParams,
) -> PyResult<Vec<DependencyNode>> {
    let mut output = Vec::new();
    let mut visited = HashMap::new();
    for node in plan.iter().filter(|node| node.is_top_level) {
        visit(
            py,
            node.index,
            plan,
            overrides,
            paths,
            &mut output,
            &mut visited,
        )?;
    }
    Ok(output)
}

fn visit(
    py: Python<'_>,
    index: usize,
    source: &[DependencyNode],
    overrides: &Bound<'_, PyDict>,
    paths: &PathParams,
    output: &mut Vec<DependencyNode>,
    visited: &mut HashMap<usize, usize>,
) -> PyResult<usize> {
    if let Some(index) = visited.get(&index) {
        return Ok(*index);
    }
    let original = &source[index];
    let mut node = original.clone();
    if let Some(replacement) = overrides.get_item(original.func.bind(py))? {
        let mut replacement_plan = parse_external_dependencies(py, &[replacement.unbind()], paths)?;
        let mut local = HashMap::new();
        let mut replacement_root = replacement_plan
            .pop()
            .ok_or_else(|| PyRuntimeError::new_err("Empty dependency replacement"))?;
        for child in &mut replacement_plan {
            child.is_top_level = false;
        }
        for (_, injection) in &mut replacement_root.injection_plan {
            if let InjectionType::Dependency(child) = injection {
                *child = visit(
                    py,
                    *child,
                    &replacement_plan,
                    overrides,
                    paths,
                    output,
                    &mut local,
                )?;
            }
        }
        let root = output.len();
        replacement_root.index = root;
        replacement_root.cache_key = original.cache_key.clone();
        replacement_root.bindings.clone_from(&original.bindings);
        replacement_root.scopes.clone_from(&original.scopes);
        replacement_root.is_top_level = original.is_top_level;
        replacement_root.use_cache = original.use_cache;
        output.push(replacement_root);
        visited.insert(index, root);
        return Ok(root);
    }
    for (_, injection) in &mut node.injection_plan {
        if let InjectionType::Dependency(child) = injection {
            *child = visit(py, *child, source, overrides, paths, output, visited)?;
        }
    }
    node.index = output.len();
    visited.insert(index, node.index);
    output.push(node);
    Ok(output.len() - 1)
}
