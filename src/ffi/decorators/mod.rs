//! The `APIRouter` Python class and its route decorators.
//! The layers, from the lowest: `router` (the router data), `markers`, `init` (one route),
//! `route_objects`, `tree` (included routers) and `api` with `requests` (the Python methods).

mod api;
mod init;
mod markers;
mod requests;
mod route_objects;
mod router;
pub(crate) mod tree;

pub(crate) use init::{
    RouteOptionSet, add_api_route_kwargs, ensure_api_route_arguments, ensure_decorator_arguments,
    ensure_positional_count, ensure_routed_path, ensure_websocket_arguments, keyword_count,
    mount_path,
};
pub(crate) use route_objects::is_plain_starlette_route;
pub(crate) use router::{
    LifespanEvent, api_router_type, ensure_host_pattern, new_api_router, warn_on_event_deprecated,
};
pub use router::{PyAPIRouter, SubRouterMount};
pub use tree::flatten_router;
pub(crate) use tree::{collect_router_routes, walk_routers};
