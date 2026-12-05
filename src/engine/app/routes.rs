//! The routing methods of the `FastrAPI` application class: the route decorators, the
//! routers it includes and its route objects.

use super::FastrAPI;
use crate::ffi::decorators::{
    PyAPIRouter, RouteOptionSet, add_api_route_kwargs, ensure_api_route_arguments,
    ensure_websocket_arguments, keyword_count,
};
use crate::ffi::routing::{declared_methods, route_objects};
use fastrapi_pyutil::arguments::ensure_positional_count;
use fastrapi_routing::route::WebSocketRouteClass;
use pyo3::prelude::*;
use pyo3::types::{PyAny, PyDict, PyList, PyTuple};
use pyo3::{Bound, intern};

impl FastrAPI {
    /// The route objects of the router, without the documentation routes.
    fn user_routes<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyList>> {
        let py = slf.py();
        let (routes, websockets) = slf.borrow().router.bind(py).borrow().snapshot(py)?;
        let objects = route_objects(py, &routes, &websockets)?;
        for route in &objects {
            route.setattr(intern!(py, "dependency_overrides_provider"), slf)?;
        }
        Ok(objects)
    }
}

#[pymethods]
impl FastrAPI {
    #[pyo3(signature = (path))]
    fn const_get(&self, py: Python<'_>, path: String) -> PyResult<Py<PyAny>> {
        self.router.bind(py).borrow().const_get(py, path)
    }

    /// Decorate a WebSocket function.
    ///
    /// Read more about it in the
    /// [FastAPI docs for WebSockets](https://fastapi.tiangolo.com/advanced/websockets/).
    ///
    /// **Example**
    ///
    /// ```python
    /// from fastrapi import FastAPI, WebSocket
    ///
    /// app = FastAPI()
    ///
    /// @app.websocket("/ws")
    /// async def websocket_endpoint(websocket: WebSocket):
    ///     await websocket.accept()
    ///     while True:
    ///         data = await websocket.receive_text()
    ///         await websocket.send_text(f"Message text was: {data}")
    /// ```
    #[pyo3(signature = (path, name=None, *args, dependencies=None), text_signature = "(self, path, name=None, *, dependencies=None)")]
    fn websocket(
        &self,
        py: Python<'_>,
        path: String,
        name: Option<String>,
        args: &Bound<'_, PyTuple>,
        dependencies: Option<Py<PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        ensure_websocket_arguments("FastAPI.websocket", args, dependencies.as_ref())?;
        self.router.bind(py).borrow().create_ws_decorator(
            py,
            path,
            name,
            dependencies,
            WebSocketRouteClass::Api,
        )
    }

    #[pyo3(signature = (path, endpoint, *args, methods=None, **kwargs), text_signature = "(self, path, endpoint, *, response_model=None, status_code=None, tags=None, dependencies=None, summary=None, description=None, response_description='Successful Response', responses=None, deprecated=None, methods=None, operation_id=None, response_model_include=None, response_model_exclude=None, response_model_by_alias=True, response_model_exclude_unset=False, response_model_exclude_defaults=False, response_model_exclude_none=False, include_in_schema=True, response_class=None, name=None, openapi_extra=None, generate_unique_id_function=None)")]
    fn add_api_route(
        &self,
        py: Python<'_>,
        path: &str,
        endpoint: &Bound<'_, PyAny>,
        args: &Bound<'_, PyTuple>,
        methods: Option<&Bound<'_, PyAny>>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<()> {
        const CALLABLE: &str = "FastAPI.add_api_route";
        let route_kwargs = add_api_route_kwargs(py, CALLABLE, kwargs, RouteOptionSet::Decorator)?;
        ensure_positional_count(
            CALLABLE,
            (3, 3),
            3 + args.len(),
            keyword_count(methods, kwargs),
        )?;
        self.router.bind(py).borrow().add_api_route_impl(
            py,
            path,
            endpoint,
            declared_methods(methods)?,
            &route_kwargs,
        )
    }

    #[getter(routes)]
    fn get_routes<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyList>> {
        let extend = intern!(slf.py(), "extend");
        let user_routes = Self::user_routes(slf)?;
        // like FastAPI, the routes of the `routes` argument come first, and the routes of a
        // later `setup()` come after the user routes of that time.
        let mut start = slf.borrow().routes_before_docs.min(user_routes.len());
        let all = user_routes.get_slice(0, start);
        all.call_method1(extend, (Self::docs_routes(slf)?,))?;
        for (position, setup_routes) in slf.borrow().setup_docs_routes.lock().iter() {
            let end = (*position).clamp(start, user_routes.len());
            all.call_method1(extend, (user_routes.get_slice(start, end),))?;
            all.call_method1(extend, (setup_routes,))?;
            start = end;
        }
        all.call_method1(extend, (user_routes.get_slice(start, user_routes.len()),))?;
        Ok(all)
    }

    #[pyo3(signature = (path, *args, methods=None, **kwargs), text_signature = "(self, path, *, response_model=None, status_code=None, tags=None, dependencies=None, summary=None, description=None, response_description='Successful Response', responses=None, deprecated=None, methods=None, operation_id=None, response_model_include=None, response_model_exclude=None, response_model_by_alias=True, response_model_exclude_unset=False, response_model_exclude_defaults=False, response_model_exclude_none=False, include_in_schema=True, response_class=None, name=None, openapi_extra=None, generate_unique_id_function=None)")]
    fn api_route(
        &self,
        py: Python<'_>,
        path: &str,
        args: &Bound<'_, PyTuple>,
        methods: Option<&Bound<'_, PyAny>>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        ensure_api_route_arguments("FastAPI.api_route", args, methods, kwargs)?;
        self.router
            .bind(py)
            .borrow()
            .create_api_route_decorator(py, path, methods, kwargs)
    }
    /// FastAPI's `__init__` calls `setup`, and each later call adds the documentation routes again.
    fn setup(slf: &Bound<'_, Self>) -> PyResult<()> {
        Self::docs_routes(slf)?;
        let position = Self::user_routes(slf)?.len();
        let routes = Self::new_docs_routes(slf)?.unbind();
        slf.borrow()
            .setup_docs_routes
            .lock()
            .push((position, routes));
        Ok(())
    }

    /// Include an `APIRouter` in the same app.
    ///
    /// Read more about it in the
    /// [FastAPI docs for Bigger Applications](https://fastapi.tiangolo.com/tutorial/bigger-applications/).
    ///
    /// ## Example
    ///
    /// ```python
    /// from fastrapi import FastAPI
    ///
    /// from .users import users_router
    ///
    /// app = FastAPI()
    ///
    /// app.include_router(users_router)
    /// ```
    #[pyo3(signature = (router, *, prefix="", tags=None, dependencies=None, responses=None, deprecated=None, include_in_schema=true, default_response_class=None, callbacks=None, generate_unique_id_function=None))]
    fn include_router(
        &self,
        router: &Bound<'_, PyAny>,
        prefix: &str,
        tags: Option<&Bound<'_, PyAny>>,
        dependencies: Option<&Bound<'_, PyAny>>,
        responses: Option<&Bound<'_, PyAny>>,
        deprecated: Option<bool>,
        include_in_schema: bool,
        default_response_class: Option<&Bound<'_, PyAny>>,
        callbacks: Option<&Bound<'_, PyAny>>,
        generate_unique_id_function: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<()> {
        self.router.bind(router.py()).borrow().include_router(
            router,
            prefix,
            tags,
            dependencies,
            responses,
            deprecated,
            include_in_schema,
            default_response_class,
            callbacks,
            generate_unique_id_function,
        )
    }

    #[pyo3(signature = (prefix, router, *, tags=None, dependencies=None, responses=None, deprecated=None, include_in_schema=true, default_response_class=None, callbacks=None, generate_unique_id_function=None))]
    fn nest(
        &self,
        prefix: &str,
        router: &Bound<'_, PyAPIRouter>,
        tags: Option<&Bound<'_, PyAny>>,
        dependencies: Option<&Bound<'_, PyAny>>,
        responses: Option<&Bound<'_, PyAny>>,
        deprecated: Option<bool>,
        include_in_schema: bool,
        default_response_class: Option<&Bound<'_, PyAny>>,
        callbacks: Option<&Bound<'_, PyAny>>,
        generate_unique_id_function: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<()> {
        self.include_router(
            router,
            prefix,
            tags,
            dependencies,
            responses,
            deprecated,
            include_in_schema,
            default_response_class,
            callbacks,
            generate_unique_id_function,
        )
    }
}
