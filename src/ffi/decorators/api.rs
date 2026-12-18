//! The Python methods of the `APIRouter` class.

use super::init::{
    RouteOptionSet, add_api_route_kwargs, ensure_api_route_arguments, ensure_websocket_arguments,
    keyword_count, mount_path, parse_tags,
};
use super::markers::{chained_markers, listed_markers, validate_dependencies};
use super::router::{
    PyAPIRouter, SubRouterMount, ensure_host_pattern, ensure_valid_prefix, register_event_handler,
    warn_on_event_deprecated,
};
use crate::ffi::frontend::{CheckDir, FrontendMount};
use crate::ffi::helpers::py_helpers;
use crate::ffi::placeholder::DefaultPlaceholder;
use crate::ffi::routing::{GENERATE_UNIQUE_ID, api_route_type, declared_methods, route_objects};
use fastrapi_core::method::HttpMethod;
use fastrapi_http::exceptions::PyFastAPIError;
use fastrapi_http::response::classes::PyJSONResponse;
use fastrapi_pyutil::arguments::ensure_positional_count;
use fastrapi_pyutil::cached_py_import;
use fastrapi_routing::route::WebSocketRouteClass;
use parking_lot::Mutex;
use pyo3::exceptions::{PyAssertionError, PyTypeError};
use pyo3::prelude::*;
use pyo3::types::{PyCFunction, PyDict, PyList, PyTuple, PyType};
use pyo3::{PyTraverseError, PyVisit};
use std::path::PathBuf;
use std::ptr;
use std::sync::Arc;

cached_py_import!(STARLETTE_ROUTER, "starlette.routing", "Router");
cached_py_import!(STARLETTE_MATCH, "starlette.routing", "Match");
cached_py_import!(FASTAPI, "fastrapi", "FastAPI");

impl PyAPIRouter {
    /// An app without documentation routes that includes this router. The app class is the
    /// public `fastrapi.FastAPI`, because the app is a higher layer than the router.
    fn standalone_app<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        let py = slf.py();
        let kwargs = PyDict::new(py);
        for name in ["openapi_url", "docs_url", "redoc_url"] {
            kwargs.set_item(name, py.None())?;
        }
        let app = FASTAPI.get(py)?.call((), Some(&kwargs))?;
        app.call_method1("include_router", (slf,))?;
        Ok(app)
    }
}

#[pymethods]
impl PyAPIRouter {
    fn __call__<'py>(
        slf: &Bound<'py, Self>,
        scope: &Bound<'py, PyAny>,
        receive: &Bound<'py, PyAny>,
        send: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        Self::asgi_app(slf, Self::standalone_app)?.call1((scope, receive, send))
    }

    fn app<'py>(
        slf: &Bound<'py, Self>,
        scope: &Bound<'py, PyAny>,
        receive: &Bound<'py, PyAny>,
        send: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        Self::__call__(slf, scope, receive, send)
    }

    fn handle<'py>(
        slf: &Bound<'py, Self>,
        scope: &Bound<'py, PyAny>,
        receive: &Bound<'py, PyAny>,
        send: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        Self::__call__(slf, scope, receive, send)
    }

    fn lifespan<'py>(
        slf: &Bound<'py, Self>,
        scope: &Bound<'py, PyAny>,
        receive: &Bound<'py, PyAny>,
        send: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        Self::__call__(slf, scope, receive, send)
    }
    fn not_found<'py>(
        slf: &Bound<'py, Self>,
        scope: &Bound<'py, PyAny>,
        receive: &Bound<'py, PyAny>,
        send: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        STARLETTE_ROUTER
            .get(slf.py())?
            .call_method1("not_found", (slf, scope, receive, send))
    }

    fn matches<'py>(
        &self,
        py: Python<'py>,
        scope: &Bound<'py, PyAny>,
    ) -> PyResult<(Bound<'py, PyAny>, Bound<'py, PyDict>)> {
        // The router itself never matches; the parameter is named `scope` as in Starlette.
        let _ = scope;
        Ok((STARLETTE_MATCH.get(py)?.getattr("NONE")?, PyDict::new(py)))
    }

    /// An empty router. Like FastAPI, `__init__` reads the arguments, so a Python subclass that
    /// changes them in its own `__init__` before `super().__init__(**kwargs)` gets its values.
    #[new]
    #[pyo3(signature = (*args, **kwargs), text_signature = "(*, prefix='', tags=None, dependencies=None, responses=None, deprecated=None, include_in_schema=True, default_response_class=None, generate_unique_id_function=None, route_class=None, on_startup=None, on_shutdown=None, lifespan=None, routes=None, redirect_slashes=True, default=None, callbacks=None, dependency_overrides_provider=None, strict_content_type=None)")]
    fn py_new(
        #[expect(unused_variables, reason = "`__init__` reads the arguments")] args: &Bound<
            '_,
            PyTuple,
        >,
        #[expect(unused_variables, reason = "`__init__` reads the arguments")] kwargs: Option<
            &Bound<'_, PyDict>,
        >,
    ) -> Self {
        Self::default()
    }

    #[pyo3(signature = (*, prefix=String::new(), tags=None, dependencies=None, responses=None, deprecated=None, include_in_schema=true, default_response_class=None, generate_unique_id_function=None, route_class=None, on_startup=None, on_shutdown=None, lifespan=None, routes=None, redirect_slashes=true, default=None, callbacks=None, dependency_overrides_provider=None, strict_content_type=None))]
    #[expect(
        clippy::too_many_arguments,
        reason = "the signature matches FastAPI's APIRouter"
    )]
    fn __init__(
        slf: &Bound<'_, Self>,
        prefix: String,
        tags: Option<&Bound<'_, PyAny>>,
        dependencies: Option<Py<PyAny>>,
        responses: Option<Py<PyAny>>,
        deprecated: Option<bool>,
        include_in_schema: bool,
        default_response_class: Option<Py<PyAny>>,
        generate_unique_id_function: Option<Py<PyAny>>,
        route_class: Option<Py<PyAny>>,
        on_startup: Option<Vec<Py<PyAny>>>,
        on_shutdown: Option<Vec<Py<PyAny>>>,
        lifespan: Option<Py<PyAny>>,
        routes: Option<&Bound<'_, PyAny>>,
        redirect_slashes: bool,
        default: Option<Py<PyAny>>,
        callbacks: Option<Py<PyAny>>,
        dependency_overrides_provider: Option<Py<PyAny>>,
        strict_content_type: Option<bool>,
    ) -> PyResult<()> {
        let py = slf.py();
        ensure_valid_prefix(&prefix)?;
        let dependencies = match dependencies.filter(|deps| !deps.is_none(py)) {
            Some(deps) => py.get_type::<PyList>().call1((deps,))?,
            None => PyList::empty(py).into_any(),
        };
        let truthy_or = |value: Option<Py<PyAny>>, empty: Bound<'_, PyAny>| -> Py<PyAny> {
            value
                .filter(|value| value.bind(py).is_truthy().unwrap_or(false))
                .unwrap_or_else(|| empty.unbind())
        };
        let responses = truthy_or(responses, PyDict::new(py).into_any());
        let callbacks = truthy_or(callbacks, PyList::empty(py).into_any());
        if let Some(rc) = &route_class {
            let is_type = Python::attach(|py| rc.bind(py).is_instance_of::<PyType>());
            if !is_type {
                return Err(PyTypeError::new_err(
                    "route_class must be a class (subclass of APIRoute)",
                ));
            }
        }

        let router = Self {
            prefix,
            tags: parse_tags(tags),
            dependencies: Some(dependencies.unbind()),
            responses: Some(responses),
            deprecated,
            include_in_schema,
            default_response_class,
            generate_unique_id_function,
            route_class,
            startup_handlers: Arc::new(Mutex::new(on_startup.unwrap_or_default())),
            shutdown_handlers: Arc::new(Mutex::new(on_shutdown.unwrap_or_default())),
            lifespan: Arc::new(Mutex::new(lifespan)),
            callbacks: Some(callbacks),
            redirect_slashes,
            default,
            dependency_overrides_provider,
            strict_content_type,
            ..Self::default()
        };
        if let Some(routes) = routes.filter(|routes| !routes.is_none()) {
            router.add_route_objects(py, routes)?;
        }
        *slf.borrow_mut() = router;
        Ok(())
    }

    #[pyo3(signature = (path, app, name=None))]
    fn mount(&self, path: String, app: Py<PyAny>, name: Option<String>) -> PyResult<()> {
        let path = mount_path(path)?;
        self.ensure_mutable()?;
        self.mounts.lock().push((path, app, name));
        Ok(())
    }

    #[pyo3(
        signature = (path, *, directory, fallback=Some("auto".to_string()), check_dir=CheckDir::Mode("auto".to_owned())),
        text_signature = "(self, path, *, directory, fallback='auto', check_dir='auto')"
    )]
    fn frontend(
        &self,
        py: Python<'_>,
        path: String,
        directory: PathBuf,
        fallback: Option<String>,
        check_dir: CheckDir,
    ) -> PyResult<()> {
        self.ensure_mutable()?;
        let mount = FrontendMount::new(py, path, directory, fallback, check_dir)?;
        self.frontends.lock().push(mount);
        Ok(())
    }

    #[pyo3(signature = (host, app, name=None))]
    fn host(&self, host: String, app: Py<PyAny>, name: Option<String>) -> PyResult<()> {
        ensure_host_pattern(&host)?;
        self.ensure_mutable()?;
        self.hosts.lock().push((host, app, name));
        Ok(())
    }

    #[getter]
    fn default_response_class(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        match &self.default_response_class {
            Some(class) => Ok(class.clone_ref(py)),
            None => Py::new(
                py,
                DefaultPlaceholder::new(py.get_type::<PyJSONResponse>().into_any().unbind()),
            )
            .map(Py::into_any),
        }
    }

    #[getter]
    fn route_class(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        match &self.route_class {
            Some(class) => Ok(class.clone_ref(py)),
            None => Ok(api_route_type(py)?.clone().into_any().unbind()),
        }
    }

    #[setter]
    fn set_route_class(&mut self, route_class: Py<PyAny>) {
        self.route_class = Some(route_class);
    }

    #[getter]
    fn on_startup<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        PyList::new(
            py,
            self.startup_handlers.lock().iter().map(|h| h.clone_ref(py)),
        )
    }

    #[getter]
    fn on_shutdown<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        PyList::new(
            py,
            self.shutdown_handlers
                .lock()
                .iter()
                .map(|h| h.clone_ref(py)),
        )
    }

    #[getter]
    fn lifespan_context(slf: &Bound<'_, Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        if let Some(lifespan) = slf.borrow().lifespan.lock().as_ref() {
            return Ok(lifespan.clone_ref(py));
        }
        Ok(py_helpers(py)?
            .getattr("_DefaultLifespan")?
            .call1((slf,))?
            .unbind())
    }

    /// Like Starlette, a router without a `default` app uses its `not_found` method.
    #[getter(default)]
    fn default_app<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        match &slf.borrow().default {
            Some(default) => Ok(default.bind(slf.py()).clone()),
            None => slf.getattr("not_found"),
        }
    }

    /// Like FastAPI, an unset function is a `DefaultPlaceholder` of `generate_unique_id`.
    #[getter]
    fn generate_unique_id_function(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        match &self.generate_unique_id_function {
            Some(function) => Ok(function.clone_ref(py)),
            None => Py::new(
                py,
                DefaultPlaceholder::new(GENERATE_UNIQUE_ID.get(py)?.clone().unbind()),
            )
            .map(Py::into_any),
        }
    }

    /// The app is the provider of its router, so the garbage collector must see this reference
    /// cycle. The objects behind an `Arc` are left out, because the clones of a router share them.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "pyo3 passes the visitor by value"
    )]
    fn __traverse__(&self, visit: PyVisit<'_>) -> Result<(), PyTraverseError> {
        for object in [
            &self.dependency_overrides_provider,
            &self.dependencies,
            &self.responses,
            &self.default_response_class,
            &self.generate_unique_id_function,
            &self.route_class,
            &self.callbacks,
            &self.default,
        ] {
            visit.call(object)?;
        }
        visit.call(&self.low_priority_routes)
    }

    fn __clear__(&mut self) {
        self.dependency_overrides_provider = None;
    }

    /// Like FastAPI's `_mark_routes_changed`, after a direct change of `_low_priority_routes`.
    /// The server reads the routes when it is built, so the mark only checks that the router
    /// can still change.
    #[pyo3(name = "_mark_routes_changed")]
    fn mark_routes_changed(&self) -> PyResult<()> {
        self.ensure_mutable()
    }

    #[setter]
    fn set_lifespan_context(&self, lifespan: Option<Py<PyAny>>) {
        *self.lifespan.lock() = lifespan;
    }

    fn add_event_handler(&self, event_type: &str, func: Py<PyAny>) -> PyResult<()> {
        register_event_handler(
            &self.startup_handlers,
            &self.shutdown_handlers,
            event_type,
            func,
        )
    }

    fn on_event(&self, py: Python<'_>, event_type: String) -> PyResult<Py<PyAny>> {
        warn_on_event_deprecated(py)?;
        let startup = Arc::clone(&self.startup_handlers);
        let shutdown = Arc::clone(&self.shutdown_handlers);
        let decorator = move |args: &Bound<'_, PyTuple>,
                              _kwargs: Option<&Bound<'_, PyDict>>|
              -> PyResult<Py<PyAny>> {
            let func = args.get_item(0)?.unbind();
            register_event_handler(&startup, &shutdown, &event_type, func.clone_ref(args.py()))?;
            Ok(func)
        };
        PyCFunction::new_closure(py, Some(c"on_event"), None, decorator).map(Into::into)
    }

    #[pyo3(signature = (path))]
    pub(crate) fn const_get(&self, py: Python<'_>, path: String) -> PyResult<Py<PyAny>> {
        // The same as `get(path, cache_resp=True)`: the response is rendered once and then reused.
        let kwargs = PyDict::new(py);
        kwargs.set_item("cache_resp", true)?;
        self.create_method_decorator_kw(py, HttpMethod::GET.into(), path, Some(&kwargs))
    }

    #[pyo3(signature = (path, endpoint, *args, methods=None, **kwargs), text_signature = "(self, path, endpoint, *, response_model=None, status_code=None, tags=None, dependencies=None, summary=None, description=None, response_description='Successful Response', responses=None, deprecated=None, methods=None, operation_id=None, response_model_include=None, response_model_exclude=None, response_model_by_alias=True, response_model_exclude_unset=False, response_model_exclude_defaults=False, response_model_exclude_none=False, include_in_schema=True, response_class=None, name=None, route_class_override=None, callbacks=None, openapi_extra=None, generate_unique_id_function=None, strict_content_type=None)")]
    fn add_api_route(
        &self,
        py: Python<'_>,
        path: &str,
        endpoint: &Bound<'_, PyAny>,
        args: &Bound<'_, PyTuple>,
        methods: Option<&Bound<'_, PyAny>>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<()> {
        const CALLABLE: &str = "APIRouter.add_api_route";
        let route_kwargs =
            add_api_route_kwargs(py, CALLABLE, kwargs, RouteOptionSet::RouterAddApiRoute)?;
        ensure_positional_count(
            CALLABLE,
            (3, 3),
            3 + args.len(),
            keyword_count(methods, kwargs),
        )?;
        self.add_api_route_impl(
            py,
            path,
            endpoint,
            declared_methods(methods)?,
            &route_kwargs,
        )
    }

    #[getter]
    fn routes<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let (routes, websockets) = self.snapshot(py)?;
        route_objects(py, &routes, &websockets)
    }

    #[pyo3(signature = (name, /, **path_params))]
    fn url_path_for(
        &self,
        py: Python<'_>,
        name: &str,
        path_params: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        self.url_path_for_name(py, name, path_params)
    }

    #[pyo3(signature = (path, *args, methods=None, **kwargs), text_signature = "(self, path, *, response_model=None, status_code=None, tags=None, dependencies=None, summary=None, description=None, response_description='Successful Response', responses=None, deprecated=None, methods=None, operation_id=None, response_model_include=None, response_model_exclude=None, response_model_by_alias=True, response_model_exclude_unset=False, response_model_exclude_defaults=False, response_model_exclude_none=False, include_in_schema=True, response_class=None, name=None, callbacks=None, openapi_extra=None, generate_unique_id_function=None)")]
    fn api_route(
        &self,
        py: Python<'_>,
        path: &str,
        args: &Bound<'_, PyTuple>,
        methods: Option<&Bound<'_, PyAny>>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        ensure_api_route_arguments("APIRouter.api_route", args, methods, kwargs)?;
        self.create_api_route_decorator(py, path, methods, kwargs)
    }

    /// Decorate a WebSocket function.
    ///
    /// Read more about it in the
    /// [FastAPI docs for WebSockets](https://fastapi.tiangolo.com/advanced/websockets/).
    ///
    /// **Example**
    ///
    /// ## Example
    ///
    /// ```python
    /// from fastrapi import APIRouter, FastAPI, WebSocket
    ///
    /// app = FastAPI()
    /// router = APIRouter()
    ///
    /// @router.websocket("/ws")
    /// async def websocket_endpoint(websocket: WebSocket):
    ///     await websocket.accept()
    ///     while True:
    ///         data = await websocket.receive_text()
    ///         await websocket.send_text(f"Message text was: {data}")
    ///
    /// app.include_router(router)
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
        ensure_websocket_arguments("APIRouter.websocket", args, dependencies.as_ref())?;
        self.create_ws_decorator(py, path, name, dependencies, WebSocketRouteClass::Api)
    }

    /// Include another `APIRouter` in the same current `APIRouter`.
    ///
    /// Read more about it in the
    /// [FastAPI docs for Bigger Applications](https://fastapi.tiangolo.com/tutorial/bigger-applications/).
    ///
    /// ## Example
    ///
    /// ```python
    /// from fastrapi import APIRouter, FastAPI
    ///
    /// app = FastAPI()
    /// internal_router = APIRouter()
    /// users_router = APIRouter()
    ///
    /// @users_router.get("/users/")
    /// def read_users():
    ///     return [{"name": "Rick"}, {"name": "Morty"}]
    ///
    /// internal_router.include_router(users_router)
    /// app.include_router(internal_router)
    /// ```
    #[pyo3(signature = (router, *, prefix="", tags=None, dependencies=None, responses=None, deprecated=None, include_in_schema=true, default_response_class=None, callbacks=None, generate_unique_id_function=None))]
    pub fn include_router(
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
        let py = router.py();
        let router = &Self::from_argument(router)?;
        if ptr::eq(self, &raw const *router.borrow()) {
            return Err(PyAssertionError::new_err(
                "Cannot include the same APIRouter instance into itself. Did you mean to include a different router?",
            ));
        }
        ensure_valid_prefix(prefix)?;
        if prefix.is_empty()
            && router.borrow().prefix.is_empty()
            && let Some(route) = router
                .borrow()
                .route_entries
                .lock()
                .iter()
                .find(|route| route.path.is_empty())
        {
            return Err(PyErr::from_type(
                py.get_type::<PyFastAPIError>(),
                format!(
                    "Prefix and path cannot be both empty (path operation: {})",
                    route.name
                ),
            ));
        }
        self.ensure_mutable()?;

        let dependencies_owned = dependencies.map(|d| d.clone().unbind());
        // like FastAPI, the dependencies of this router at include time come first. FastAPI
        // adds each route of the router with them, so they are checked only when it has routes.
        let layers = [self.dependencies.as_ref(), dependencies_owned.as_ref()];
        let dependencies = if router.borrow().has_routes() {
            validate_dependencies(py, dependencies_owned.as_ref())?;
            chained_markers(py, &layers)?
        } else {
            listed_markers(py, &layers)?
        };
        let included = router.borrow();
        self.startup_handlers.lock().extend(
            included
                .startup_handlers
                .lock()
                .iter()
                .map(|handler| handler.clone_ref(py)),
        );
        self.shutdown_handlers.lock().extend(
            included
                .shutdown_handlers
                .lock()
                .iter()
                .map(|handler| handler.clone_ref(py)),
        );
        let nested = included
            .lifespan
            .lock()
            .as_ref()
            .map(|lifespan| lifespan.clone_ref(py));
        drop(included);
        if let Some(nested) = nested {
            // The merge calls Python, so it runs without the lock and a failure keeps the original.
            let original = self
                .lifespan
                .lock()
                .as_ref()
                .map(|lifespan| lifespan.clone_ref(py));
            let merged = match original {
                Some(original) => py_helpers(py)?
                    .getattr("merge_lifespan_context")?
                    .call1((original, nested))?
                    .unbind(),
                None => nested,
            };
            *self.lifespan.lock() = Some(merged);
        }

        self.sub_routers.lock().push(SubRouterMount {
            router: router.clone().unbind(),
            routes_before: self.route_entries.lock().len(),
            websockets_before: self.websocket_entries.lock().len(),
            prefix: prefix.to_owned(),
            tags: parse_tags(tags),
            dependencies,
            responses: responses.map(|r| r.clone().unbind()),
            deprecated,
            include_in_schema,
            default_response_class: default_response_class.map(|d| d.clone().unbind()),
            generate_unique_id_function: generate_unique_id_function.map(|g| g.clone().unbind()),
            callbacks: callbacks
                .filter(|callbacks| !callbacks.is_none())
                .map(|callbacks| callbacks.clone().unbind()),
        });

        Ok(())
    }

    #[pyo3(signature = (prefix, router, *, tags=None, dependencies=None, responses=None, deprecated=None, include_in_schema=true, default_response_class=None, callbacks=None, generate_unique_id_function=None))]
    fn nest(
        &self,
        prefix: &str,
        router: &Bound<'_, Self>,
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
