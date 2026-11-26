//! The model of a dependency plan.
//! A plan has one node for each dependency call, and the cache key says when two calls are the same node.

use crate::route::ParsedParameter;
use fastrapi_pyutil::call::{ArgName, CallLayout};
use pyo3::exceptions::PyRuntimeError;
use pyo3::prelude::*;
use pyo3::types::PyAny;
use smallvec::SmallVec;
use std::sync::{Arc, OnceLock};
use std::{mem, slice};

fastrapi_pyutil::cached_py_import!(CONTEXT_MANAGER, "contextlib", "contextmanager");
fastrapi_pyutil::cached_py_import!(ASYNC_CONTEXT_MANAGER, "contextlib", "asynccontextmanager");

/// The `scope` of a `Depends` marker: when the teardown of a generator dependency runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DependencyScope {
    Function,
    Request,
    /// another non-empty text. like fastapi, it only changes the cache key,
    /// and the teardown runs as for `request`.
    Other,
}

impl DependencyScope {
    pub(super) fn of(value: &Bound<'_, PyAny>) -> Option<Self> {
        match value.extract::<&str>().ok()? {
            "" => None,
            "function" => Some(Self::Function),
            "request" => Some(Self::Request),
            _ => Some(Self::Other),
        }
    }
}

/// What FastAPI caches a dependency value by: the callable, its sorted scopes when it uses scopes, and its computed scope.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CacheKey {
    call: u64,
    scopes: Vec<String>,
    scope: Option<DependencyScope>,
}

impl CacheKey {
    pub(super) fn new(
        call: u64,
        scopes: Option<&[String]>,
        scope: Option<DependencyScope>,
    ) -> Self {
        let mut scopes = scopes.map(<[String]>::to_vec).unwrap_or_default();
        scopes.sort_unstable();
        scopes.dedup();
        Self {
            call,
            scopes,
            scope,
        }
    }
}

/// The body fields that one dependency declares. The route reads them from its one request body.
#[derive(Clone, Debug)]
pub struct BodyFields {
    pub params: Box<[ParsedParameter]>,
    /// whether these fields alone go in an object, as FastAPI's `_should_embed_body_fields` of one dependency.
    pub embed: bool,
}

#[derive(Clone, Debug)]
pub enum InjectionType {
    Dependency(usize),
    Parameter(Box<ParsedParameter>),
    /// all the body fields of the node. Its argument name is the name of the first field, and each field sets its own argument.
    Body(Box<BodyFields>),
    Request,
    Response,
    SecurityScopes,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "Dependency graph nodes track multiple execution properties as booleans"
)]
#[derive(Clone, Debug)]
pub struct DependencyNode {
    pub cache_key: CacheKey,
    /// The dependency as the user declared it, used for caching, overrides and `OpenAPI`.
    pub func: Py<PyAny>,
    /// The callable the executor invokes, which is a security scheme's sync `_resolve`.
    pub call: Py<PyAny>,
    pub is_async: bool,
    pub is_generator: bool,
    pub is_async_generator: bool,
    /// The position of this node in the flattened plan.
    pub index: usize,
    pub bindings: SmallVec<[ArgName; 1]>,
    pub scopes: Arc<[String]>,
    pub use_cache: bool,
    pub function_scope: bool,
    pub is_top_level: bool,
    pub injection_plan: Vec<(ArgName, InjectionType)>,
    pub needs_request_object: bool,
    pub context_factory: Arc<OnceLock<Py<PyAny>>>,
    pub call_layout: Option<Arc<CallLayout>>,
    /// whether `call` runs Python code that can block, rather than a native security scheme's `_resolve`.
    pub runs_python: bool,
}

impl DependencyNode {
    /// The request parameters of this node: its own parameters and its body fields.
    pub fn parameters(&self) -> impl Iterator<Item = &ParsedParameter> {
        self.injection_plan
            .iter()
            .flat_map(|(_, injection)| match injection {
                InjectionType::Parameter(param) => slice::from_ref(param.as_ref()),
                InjectionType::Body(fields) => &fields.params[..],
                _ => &[],
            })
    }

    /// The body fields of this node, if it declares any.
    fn body_fields(&self) -> Option<&BodyFields> {
        self.injection_plan
            .iter()
            .find_map(|(_, injection)| match injection {
                InjectionType::Body(fields) => Some(fields.as_ref()),
                _ => None,
            })
    }

    pub(super) fn context_factory<'py>(&self, py: Python<'py>) -> PyResult<&Bound<'py, PyAny>> {
        if self.context_factory.get().is_none() {
            let decorator = if self.is_async_generator {
                &ASYNC_CONTEXT_MANAGER
            } else {
                &CONTEXT_MANAGER
            };
            let factory = decorator.get(py)?.call1((self.func.bind(py),))?;
            // a second thread can set the factory first; both factories are equal, so the first stays.
            _ = self.context_factory.set(factory.unbind());
        }
        self.context_factory
            .get()
            .map(|factory| factory.bind(py))
            .ok_or_else(|| PyRuntimeError::new_err("dependency context factory is missing"))
    }

    #[inline]
    #[must_use]
    pub const fn is_sync_callable(&self) -> bool {
        !self.is_async && !self.is_async_generator
    }
}

/// The body fields of the dependencies of a route: the fields of each node before those of its sub-dependencies,
/// in the order of FastAPI's `_get_flat_body_params`. A node that two parents share gives its fields once.
#[must_use]
pub fn dependency_body_fields(plan: &[DependencyNode]) -> Vec<&ParsedParameter> {
    let mut fields = Vec::new();
    let mut seen = vec![false; plan.len()];
    for node in plan.iter().filter(|node| node.is_top_level) {
        collect_body_fields(plan, node.index, &mut seen, &mut fields);
    }
    fields
}

fn collect_body_fields<'a>(
    plan: &'a [DependencyNode],
    index: usize,
    seen: &mut [bool],
    fields: &mut Vec<&'a ParsedParameter>,
) {
    if mem::replace(&mut seen[index], true) {
        return;
    }
    let node = &plan[index];
    fields.extend(
        node.body_fields()
            .into_iter()
            .flat_map(|body| body.params.iter()),
    );
    for (_, injection) in &node.injection_plan {
        if let InjectionType::Dependency(child) = injection {
            collect_body_fields(plan, *child, seen, fields);
        }
    }
}
