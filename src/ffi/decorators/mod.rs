//! The `APIRouter` Python class and its route decorators.
//! This module also flattens the router tree into a list of routes.

mod init;
mod requests;
pub(crate) mod tree;

pub(crate) use init::{
    RouteOptionSet, add_api_route_kwargs, ensure_decorator_arguments, ensure_positional_count,
    ensure_routed_path, mount_path,
};
pub use tree::flatten_router;
pub(crate) use tree::walk_routers;
mod router;

pub(crate) use router::{
    LifespanEvent, api_router_type, collect_router_routes, ensure_api_route_arguments,
    ensure_host_pattern, ensure_websocket_arguments, keyword_count, new_api_router,
    warn_on_event_deprecated,
};
pub use router::{PyAPIRouter, SubRouterMount};
