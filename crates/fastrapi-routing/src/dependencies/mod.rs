//! The dependency graph and the dependency execution for routes.
//! The plan modules flatten the `Depends` and `Security` markers of an endpoint into a plan of dependency nodes.
//! For each request, a driver runs the plan and keeps the results.
//!
//! There are three drivers, and the route decides which one runs:
//! - `sync_exec` for a sync route. It never awaits.
//! - `async_exec` for an async route or a websocket. It gives runs of sync nodes to `sync_exec`.
//! - `exit_stack` for a route that needs a managed Python context.
//!
//! The drivers share the work for one node in `invoke`. `teardown` finishes the generator dependencies
//! of the sync and the async driver.

mod async_exec;
mod exit_stack;
mod invoke;
mod node;
mod overrides;
mod plan;
mod schemes;
mod sync_exec;
mod teardown;

pub use async_exec::{execute_dependencies, offload_sync};
pub use exit_stack::{ExitStacks, execute_request_dependencies};
pub use invoke::{ResolvedDependencies, ResolvedDependency, ResultRegistry};
pub use node::{CacheKey, DependencyNode, DependencyScope, InjectionType, dependency_body_fields};
pub use overrides::{OverrideCache, OverridePlan, RequestPlan, request_plan};
pub(crate) use plan::is_response_annotation;
pub use plan::{
    collect_dependency_markers, listed_dependency_markers, merge_dependencies, parse_dependencies,
    parse_external_dependencies,
};
pub use schemes::register_shared_rules;
pub use sync_exec::execute_dependencies_sync;
pub use teardown::{
    TeardownOutcome, TeardownTask, TeardownTasks, execute_teardowns_async, execute_teardowns_sync,
    run_teardowns_async, run_teardowns_outcome_async, run_teardowns_outcome_sync,
    run_teardowns_sync, split_function_scope,
};
