//! The route objects of the `routes` argument: `APIRoute`, `APIWebSocketRoute` and Starlette routes.
//! Each route object is added to a router as its decorator would add it.

use super::router::PyAPIRouter;
use crate::ffi::placeholder::DefaultPlaceholder;
use crate::ffi::routing::{PyAPIWebSocketRoute, PyRouteEntry, method_flags};
use fastrapi_core::method::methods_in;
use fastrapi_routing::route::{RouteEntry, WebSocketRouteClass};
use pyo3::prelude::*;
use pyo3::types::{PyAny, PyDict};
use std::collections::HashSet;

const ROUTE_OPTIONS: [&str; 22] = [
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
    "include_in_schema",
    "response_class",
    "name",
    "openapi_extra",
    "generate_unique_id_function",
    "strict_content_type",
    "response_model_include",
    "response_model_exclude",
    "response_model_by_alias",
    "response_model_exclude_unset",
    "response_model_exclude_defaults",
    "response_model_exclude_none",
];

fastrapi_pyutil::cached_py_import!(STARLETTE_ROUTE, "starlette.routing", "Route");

pub(crate) fn is_plain_starlette_route(py: Python<'_>, route: &Bound<'_, PyAny>) -> bool {
    STARLETTE_ROUTE
        .get(py)
        .is_ok_and(|base| route.is_instance(base).unwrap_or(false))
        && !route.hasattr("dependant").unwrap_or(false)
}

impl PyAPIRouter {
    /// Adds the routes of route objects, as the `routes` argument of `APIRouter` and `FastAPI` does.
    pub(crate) fn add_route_objects(
        &self,
        py: Python<'_>,
        routes: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let router = self;
        for item in routes.try_iter()? {
            let item = item?;
            let route = item.getattr("route").unwrap_or_else(|_| item.clone());
            if let Ok(handle) = route.getattr("_fastrapi_entry")
                && let Ok(handle) = handle.cast::<PyRouteEntry>()
            {
                let mut entry = handle.get().entry.clone();
                fastrapi_openapi::paths::apply_route_overrides(&route, &mut entry);
                // one route object stands for the entries of all the methods of its declaration.
                router
                    .route_entries
                    .lock()
                    .extend(methods_in(entry.methods).map(|method| RouteEntry {
                        method,
                        ..entry.clone()
                    }));
                continue;
            }
            let (Ok(path), Ok(endpoint)) = (
                route
                    .getattr("path")
                    .and_then(|path| path.extract::<String>()),
                route.getattr("endpoint"),
            ) else {
                continue;
            };
            if endpoint.is_none() {
                continue;
            }
            if is_plain_starlette_route(py, &route) {
                router.add_plain_route(&route, &path, &endpoint)?;
                continue;
            }
            let Some(methods) = route.getattr("methods").ok().filter(|m| !m.is_none()) else {
                let name = route
                    .getattr("name")
                    .ok()
                    .and_then(|name| name.extract::<String>().ok());
                let class = if route.is_instance_of::<PyAPIWebSocketRoute>() {
                    WebSocketRouteClass::Api
                } else {
                    WebSocketRouteClass::Starlette
                };
                router
                    .create_ws_decorator(py, path, name, None, class)?
                    .bind(py)
                    .call1((endpoint,))?;
                continue;
            };
            let methods = method_flags(Some(&methods))?;
            let kwargs = PyDict::new(py);
            for option in ROUTE_OPTIONS {
                if let Ok(value) = route.getattr(option)
                    && !value.is_none()
                    && !value.is_instance_of::<DefaultPlaceholder>()
                {
                    kwargs.set_item(option, value)?;
                }
            }
            router.add_api_route_impl(py, &path, &endpoint, methods, &kwargs)?;
        }
        Ok(())
    }

    /// Adds a plain Starlette `Route` as `add_route` does: like FastAPI, the endpoint gets the request.
    fn add_plain_route(
        &self,
        route: &Bound<'_, PyAny>,
        path: &str,
        endpoint: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        self.add_starlette_route(
            route.py(),
            path,
            endpoint,
            route
                .getattr("methods")?
                .extract::<Option<HashSet<String>>>()?
                .map(|methods| methods.into_iter().collect()),
            route.getattr("name")?.extract()?,
            route.getattr("include_in_schema")?.extract()?,
        )
    }
}
