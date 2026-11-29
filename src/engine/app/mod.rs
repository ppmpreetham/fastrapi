//! The Python methods of the `FastrAPI` application class.
//! These methods add routes, mounts, middleware, exception handlers and routers to the app.
//! They also start the server and build the OpenAPI schema.

mod constructor;
mod copy;
mod http_methods;
mod middleware;
mod mounts;
mod openapi;

pub(crate) use mounts::{CheckDir, frontend_mount};

use super::config::FastrAPI;
use super::exception_dispatch::invalidate_handler_cache;
use super::server::serve::{serve, serve_with_reload};
use crate::ffi::decorators::{
    LifespanEvent, PyAPIRouter, RouteOptionSet, add_api_route_kwargs, ensure_api_route_arguments,
    ensure_positional_count, ensure_websocket_arguments, keyword_count, warn_on_event_deprecated,
};
use crate::ffi::routing::{method_flags, route_objects};
use fastrapi_routing::route::WebSocketRouteClass;
use fastrapi_runtime::tokio_runtime::set_threads;
use pyo3::exceptions::{PyRuntimeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyAny, PyCFunction, PyDict, PyList, PyTuple};
use pyo3::{Bound, intern};
use std::env::var_os;
use std::num::NonZero;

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

    fn push_event_handler(
        &mut self,
        py: Python<'_>,
        event: LifespanEvent,
        func: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let target = match event {
            LifespanEvent::Startup => &mut self.on_startup,
            LifespanEvent::Shutdown => &mut self.on_shutdown,
        };
        let list = match target.as_ref() {
            Some(value) => value.bind(py).cast::<PyList>()?.clone(),
            None => PyList::empty(py),
        };
        list.append(func)?;
        *target = Some(list.unbind().into_any());
        Ok(())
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

    /// Add an event handler for the application.
    ///
    /// `on_event` is deprecated, use `lifespan` event handlers instead.
    ///
    /// Read more about it in the
    /// [FastAPI docs for Lifespan Events](https://fastapi.tiangolo.com/advanced/events/#alternative-events-deprecated).
    fn on_event(slf: Py<Self>, py: Python<'_>, event_type: &str) -> PyResult<Py<PyAny>> {
        // FastAPI's deprecated `FastAPI.on_event` calls the deprecated `APIRouter.on_event`, so it warns twice.
        warn_on_event_deprecated(py)?;
        warn_on_event_deprecated(py)?;
        let event_type = event_type.to_owned();
        let decorator = move |args: &Bound<'_, PyTuple>, _kwargs: Option<&Bound<'_, PyDict>>| {
            let event = LifespanEvent::try_from(event_type.as_str())?;
            let func = args.get_item(0)?.unbind();
            Python::attach(|py| -> PyResult<Py<PyAny>> {
                slf.borrow_mut(py)
                    .push_event_handler(py, event, func.bind(py))?;
                Ok(func)
            })
        };
        PyCFunction::new_closure(py, Some(c"on_event"), None, decorator).map(Into::into)
    }

    fn add_exception_handler(
        &self,
        py: Python<'_>,
        exc_class_or_status_code: Py<PyAny>,
        handler: Py<PyAny>,
    ) -> PyResult<()> {
        if let Some(handlers) = &self.exception_handlers {
            handlers
                .bind(py)
                .set_item(exc_class_or_status_code, handler)?;
            invalidate_handler_cache();
        }
        Ok(())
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
            method_flags(methods)?,
            &route_kwargs,
        )
    }

    /// FastAPI's routes version that `openapi_schema` was made for, `None` before the first
    /// `openapi()` call.
    #[getter(_openapi_routes_version)]
    fn get_openapi_routes_version(&self) -> Option<usize> {
        *self.openapi_routes_version.lock()
    }

    #[setter(_openapi_routes_version)]
    fn set_openapi_routes_version(&self, version: Option<usize>) {
        *self.openapi_routes_version.lock() = version;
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

    #[pyo3(signature = (name, /, **path_params))]
    fn url_path_for(
        slf: &Bound<'_, Self>,
        name: &str,
        path_params: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let app = slf.borrow();
        let routed = app
            .router
            .bind(py)
            .borrow()
            .url_path_for_name(py, name, path_params);
        let Err(err) = routed else {
            return routed;
        };
        if let Some(found) = app.mounted_url_path(py, name, path_params)? {
            return Ok(found.unbind());
        }
        for route in Self::docs_routes(slf)?.iter() {
            if route.getattr(intern!(py, "name"))?.eq(name)? {
                return Ok(route
                    .call_method(intern!(py, "url_path_for"), (name,), path_params)?
                    .unbind());
            }
        }
        Err(err)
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

    #[expect(
        clippy::needless_pass_by_value,
        reason = "PyO3 pymethod receiver requires Py<Self>"
    )]
    #[pyo3(signature = (host=None, port=None, *, threads=None, reload=false, reload_dirs=None, reload_ignore_dirs=None, reload_ignore_patterns=None, reload_ignore_paths=None, reload_tick=750, reload_ignore_worker_failure=false))]
    fn serve(
        slf: Py<Self>,
        py: Python,
        host: Option<String>,
        port: Option<u16>,
        threads: Option<usize>,
        reload: bool,
        reload_dirs: Option<Vec<String>>,
        reload_ignore_dirs: Option<Vec<String>>,
        reload_ignore_patterns: Option<Vec<String>>,
        reload_ignore_paths: Option<Vec<String>>,
        reload_tick: u64,
        reload_ignore_worker_failure: bool,
    ) -> PyResult<()> {
        if let Some(threads) = threads {
            let threads = NonZero::new(threads)
                .ok_or_else(|| PyValueError::new_err("threads must be at least 1"))?;
            set_threads(threads).map_err(PyRuntimeError::new_err)?;
        }

        if reload && var_os("FASTRAPI_RELOAD_CHILD").is_none() {
            serve_with_reload(
                py,
                reload_dirs,
                reload_ignore_dirs,
                reload_ignore_patterns,
                reload_ignore_paths,
                reload_tick,
                reload_ignore_worker_failure,
            )
        } else {
            serve(py, host, port, &slf)
        }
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

    /// Add an exception handler to the app.
    ///
    /// Read more about it in the
    /// [FastAPI docs for Handling Errors](https://fastapi.tiangolo.com/tutorial/handling-errors/).
    ///
    /// ## Example
    ///
    /// ```python
    /// from fastrapi import FastAPI, Request
    /// from fastrapi.responses import JSONResponse
    ///
    ///
    /// class UnicornException(Exception):
    ///     def __init__(self, name: str):
    ///         self.name = name
    ///
    ///
    /// app = FastAPI()
    ///
    ///
    /// @app.exception_handler(UnicornException)
    /// async def unicorn_exception_handler(request: Request, exc: UnicornException):
    ///     return JSONResponse(
    ///         status_code=418,
    ///         content={"message": f"Oops! {exc.name} did something. There goes a rainbow..."},
    ///     )
    /// ```
    fn exception_handler(
        &self,
        py: Python,
        exc_class_or_status_code: Py<PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let exception_handlers = self.exception_handlers.clone();
        let decorator = move |args: &Bound<'_, PyTuple>,
                              _kwargs: Option<&Bound<'_, PyDict>>|
              -> PyResult<Py<PyAny>> {
            let py = args.py();
            let func: Py<PyAny> = args.get_item(0)?.unbind();
            if let Some(handlers) = &exception_handlers {
                handlers
                    .bind(py)
                    .set_item(exc_class_or_status_code.clone_ref(py), func.clone_ref(py))?;
                invalidate_handler_cache();
            }
            Ok(func)
        };
        PyCFunction::new_closure(py, Some(c"exception_handler"), None, decorator).map(Into::into)
    }

    fn fallback(&self, py: Python, handler: Py<PyAny>) -> PyResult<Py<PyAny>> {
        if let Some(handlers) = &self.exception_handlers {
            handlers.bind(py).set_item(404, handler.clone_ref(py))?;
            invalidate_handler_cache();
        }
        Ok(handler)
    }
}
