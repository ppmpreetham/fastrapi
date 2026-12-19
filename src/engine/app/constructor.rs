//! The constructor of the `FastrAPI` application class.

use super::{FastrAPI, SetupDocsRoutes, new_asgi_cell};
use crate::engine::build::blueprint::DocsPaths;
use crate::engine::server::telemetry::native_telemetry;
use crate::ffi::decorators::{PyAPIRouter, ensure_routed_path, new_api_router};
use crate::ffi::routing::route_objects;
use fastrapi_http::exceptions::{PyFastAPIDeprecationWarning, register_default_handlers};
use fastrapi_pyutil::arguments::ensure_positional_count;
use fastrapi_pyutil::imports::STARLETTE_STATE;
use parking_lot::Mutex;
use pyo3::exceptions::{PyAssertionError, PyTypeError, PyUserWarning};
use pyo3::prelude::*;
use pyo3::types::{IntoPyDict, PyAny, PyDict, PyList, PyMapping, PyTuple};
use pyo3::{Bound, intern};
use std::env::var;
use std::sync::OnceLock;

fn telemetry_config(py: Python<'_>, overrides: Option<Bound<'_, PyAny>>) -> PyResult<Py<PyDict>> {
    let auto_configure =
        var("FASTAPI_OTEL_AUTO_CONFIGURE").is_ok_and(|value| value.eq_ignore_ascii_case("true"));
    let none = py.None();
    let config = [
        ("tracer_provider", none.bind(py).clone()),
        ("meter_provider", none.bind(py).clone()),
        ("logger_provider", none.bind(py).clone()),
        ("tracing", true.into_pyobject(py)?.to_owned().into_any()),
        ("metrics", true.into_pyobject(py)?.to_owned().into_any()),
        ("logs", true.into_pyobject(py)?.to_owned().into_any()),
        (
            "operation_spans",
            true.into_pyobject(py)?.to_owned().into_any(),
        ),
        (
            "auto_configure",
            auto_configure.into_pyobject(py)?.to_owned().into_any(),
        ),
        ("exclude", none.bind(py).clone()),
    ]
    .into_py_dict(py)?;
    if let Some(overrides) = overrides {
        let Ok(mapping) = overrides.cast::<PyMapping>() else {
            return Err(PyTypeError::new_err(format!(
                "'{}' object is not a mapping",
                overrides.get_type().name()?
            )));
        };
        config.update(mapping)?;
        warn_without_opentelemetry(py)?;
    }
    Ok(config.unbind())
}

/// FastAPI always has OpenTelemetry. in fastrapi it is an extra, so explicit telemetry settings
/// without it would do nothing.
#[cold]
fn warn_without_opentelemetry(py: Python<'_>) -> PyResult<()> {
    if py.import(intern!(py, "opentelemetry")).is_ok() {
        return Ok(());
    }
    PyErr::warn(
        py,
        &py.get_type::<PyUserWarning>(),
        c"FastAPI(telemetry=...) needs OpenTelemetry, which is not installed, so no telemetry is recorded. Install fastrapi[opentelemetry].",
        1,
    )
}

/// An app with an OpenAPI URL must have a title, a version and a routed OpenAPI path.
fn ensure_openapi_metadata(openapi_url: Option<&str>, title: &str, version: &str) -> PyResult<()> {
    let Some(url) = openapi_url.filter(|url| !url.is_empty()) else {
        return Ok(());
    };
    if title.is_empty() {
        return Err(PyAssertionError::new_err(
            "A title must be provided for OpenAPI, e.g.: 'My API'",
        ));
    }
    if version.is_empty() {
        return Err(PyAssertionError::new_err(
            "A version must be provided for OpenAPI, e.g.: '2.1.0'",
        ));
    }
    ensure_routed_path(url)
}

/// The `app.state` object: a Starlette `State`, or a `SimpleNamespace` without Starlette.
fn new_state(py: Python<'_>) -> Py<PyAny> {
    STARLETTE_STATE
        .get(py)
        .and_then(|cls| cls.call0().map(Bound::unbind))
        .or_else(|_| {
            py.import(intern!(py, "types"))
                .and_then(|types| types.getattr(intern!(py, "SimpleNamespace")))
                .and_then(|ns| ns.call0().map(Bound::unbind))
        })
        .unwrap_or_else(|_| py.None())
}

/// A new list with the items of the `middleware` argument.
fn user_middleware(py: Python<'_>, middleware: Option<Py<PyAny>>) -> PyResult<Py<PyAny>> {
    let Some(middleware) = middleware else {
        return Ok(PyList::empty(py).into_any().unbind());
    };
    let items = middleware
        .bind(py)
        .try_iter()?
        .collect::<PyResult<Vec<_>>>()?;
    PyList::new(py, items).map(|list| list.into_any().unbind())
}

/// The keyword arguments of the app that, like in FastAPI, the app gives to its router.
/// the defaults of the app and of the router are the same, so a missing argument stays missing.
const ROUTER_ARGUMENTS: [&str; 6] = [
    "default_response_class",
    "strict_content_type",
    "deprecated",
    "include_in_schema",
    "callbacks",
    "dependencies",
];

/// Adds the routes of the `routes` argument and returns the number of their route objects.
fn constructor_routes(
    py: Python<'_>,
    router: &PyAPIRouter,
    routes: &Bound<'_, PyAny>,
) -> PyResult<usize> {
    router.add_route_objects(py, routes)?;
    let (routes, websockets) = router.snapshot(py)?;
    Ok(route_objects(py, &routes, &websockets)?.len())
}

/// The router of an app, made like FastAPI makes it in `FastAPI.__init__`: from the router
/// arguments of the app, with `app` as its dependency overrides provider.
fn app_router<'py>(
    app: &Bound<'py, PyAny>,
    kwargs: Option<&Bound<'py, PyDict>>,
) -> PyResult<Bound<'py, PyAPIRouter>> {
    let py = app.py();
    let options = PyDict::new(py);
    if let Some(kwargs) = kwargs {
        for name in ROUTER_ARGUMENTS {
            if let Some(value) = kwargs.get_item(name)? {
                options.set_item(name, value)?;
            }
        }
    }
    options.set_item(intern!(py, "dependency_overrides_provider"), app)?;
    new_api_router(py, Some(&options))
}

/// The exception handlers of the app: the given handlers and then the default handlers.
fn exception_registry(py: Python<'_>, handlers: Option<Py<PyAny>>) -> PyResult<Py<PyAny>> {
    let registry = PyDict::new(py);
    if let Some(handlers) = handlers {
        registry.call_method1(intern!(py, "update"), (handlers,))?;
    }
    register_default_handlers(&registry)?;
    Ok(registry.into_any().unbind())
}

/// The keyword arguments of `FastAPI(...)`.
const APP_ARGUMENTS: &[&str] = &[
    "debug",
    "routes",
    "title",
    "summary",
    "description",
    "version",
    "openapi_url",
    "openapi_tags",
    "servers",
    "dependencies",
    "default_response_class",
    "redirect_slashes",
    "docs_url",
    "redoc_url",
    "scalar_url",
    "elements_url",
    "swagger_ui_oauth2_redirect_url",
    "swagger_ui_init_oauth",
    "middleware",
    "dependency_overrides",
    "exception_handlers",
    "on_startup",
    "on_shutdown",
    "lifespan",
    "terms_of_service",
    "contact",
    "license_info",
    "root_path",
    "root_path_in_servers",
    "responses",
    "callbacks",
    "webhooks",
    "deprecated",
    "include_in_schema",
    "swagger_ui_parameters",
    "generate_unique_id_function",
    "separate_input_output_schemas",
    "openapi_external_docs",
    "strict_content_type",
    "sync_to_threadpool",
    "max_body_size",
    "max_field_size",
    "max_file_size",
    "reject_unknown_multipart_fields",
    "trace_requests",
    "catch_panics",
    "request_timeout",
    "request_id_header",
    "powered_by_header",
    "telemetry",
];

/// The keyword arguments of one `FastAPI.__init__` call, read by name.
#[derive(Clone, Copy)]
struct AppArgs<'a, 'py>(Option<&'a Bound<'py, PyDict>>);

impl<'py> AppArgs<'_, 'py> {
    /// Rejects a keyword argument that `FastAPI.__init__` does not take, with FastAPI's message.
    fn ensure_known(self) -> PyResult<()> {
        for key in self.0.into_iter().flat_map(PyDictMethods::keys) {
            let name = key.str()?;
            if !APP_ARGUMENTS.contains(&name.to_str()?) {
                return Err(PyTypeError::new_err(format!(
                    "FastAPI.__init__() got an unexpected keyword argument '{name}'"
                )));
            }
        }
        Ok(())
    }

    /// The argument `key` converted to `T`, or `None` when it is missing.
    fn get<T>(self, key: &str) -> PyResult<Option<T>>
    where
        T: for<'a> FromPyObject<'a, 'py>,
    {
        let Some(value) = self
            .0
            .map(|kwargs| kwargs.get_item(key))
            .transpose()?
            .flatten()
        else {
            return Ok(None);
        };
        value.extract::<T>().map(Some).map_err(|err| {
            let err: PyErr = err.into();
            PyTypeError::new_err(format!("argument '{key}': {err}"))
        })
    }

    /// The argument `key`, or `default` when it is missing.
    fn or<T>(self, key: &str, default: T) -> PyResult<T>
    where
        T: for<'a> FromPyObject<'a, 'py>,
    {
        Ok(self.get(key)?.unwrap_or(default))
    }

    /// An argument whose default is `None`: missing and `None` are the same.
    fn opt<T>(self, key: &str) -> PyResult<Option<T>>
    where
        T: for<'a> FromPyObject<'a, 'py>,
    {
        Ok(self.get::<Option<T>>(key)?.flatten())
    }
}

impl FastrAPI {
    /// The app with the settings of `args`. Missing arguments get FastAPI's defaults.
    fn configured<'py>(py: Python<'py>, args: AppArgs<'_, 'py>) -> PyResult<Self> {
        let title = args.or("title", "FastAPI".to_owned())?;
        let version = args.or("version", "0.1.0".to_owned())?;
        let openapi_url = args.or("openapi_url", Some("/openapi.json".to_owned()))?;
        ensure_openapi_metadata(openapi_url.as_deref(), &title, &version)?;
        let root_path = args.or("root_path", String::new())?;
        if !root_path.is_empty() {
            PyErr::warn(
                py,
                &py.get_type::<PyFastAPIDeprecationWarning>(),
                c"The `root_path` parameter is deprecated. Configure the server's root path instead, for example with `fastapi run --root-path /api/v1`.",
                1,
            )?;
        }
        let default_response_class = match args.opt::<Py<PyAny>>("default_response_class")? {
            Some(class) => class,
            None => py
                .import(intern!(py, "fastrapi"))
                .and_then(|m| m.getattr(intern!(py, "responses")))
                .and_then(|r| r.getattr(intern!(py, "JSONResponse")))
                .map(Bound::unbind)?,
        };
        // like FastAPI's `servers or []`.
        let servers = match args.opt::<Bound<'py, PyAny>>("servers")? {
            Some(servers) if servers.is_truthy()? => servers.unbind(),
            _ => PyList::empty(py).into_any().unbind(),
        };
        let docs_url = args.or("docs_url", Some("/docs".to_owned()))?;
        let redoc_url = args.or("redoc_url", Some("/redoc".to_owned()))?;
        let swagger_ui_oauth2_redirect_url = args.or(
            "swagger_ui_oauth2_redirect_url",
            Some("/docs/oauth2-redirect".to_owned()),
        )?;
        let docs_paths = DocsPaths::new(
            openapi_url.as_deref(),
            docs_url.as_deref(),
            swagger_ui_oauth2_redirect_url.as_deref(),
            redoc_url.as_deref(),
        );
        Ok(Self {
            debug: args.or("debug", false)?,
            state: new_state(py),
            routes: args.opt("routes")?,
            title,
            summary: args.opt("summary")?,
            description: args.or("description", String::new())?,
            version,
            openapi_url,
            openapi_tags: args.opt("openapi_tags")?,
            servers: Some(servers),
            dependencies: args.opt("dependencies")?,
            default_response_class,
            redirect_slashes: args.or("redirect_slashes", true)?,
            docs_url,
            redoc_url,
            scalar_url: args.opt("scalar_url")?,
            elements_url: args.opt("elements_url")?,
            swagger_ui_oauth2_redirect_url,
            swagger_ui_init_oauth: args.opt("swagger_ui_init_oauth")?,
            user_middleware: user_middleware(py, args.opt("middleware")?)?,
            dependency_overrides: Some(
                args.opt("dependency_overrides")?
                    .unwrap_or_else(|| PyDict::new(py).into_any().unbind()),
            ),
            exception_handlers: Some(exception_registry(py, args.opt("exception_handlers")?)?),
            on_startup: args.opt("on_startup")?,
            on_shutdown: args.opt("on_shutdown")?,
            lifespan: args.opt("lifespan")?,
            terms_of_service: args.opt("terms_of_service")?,
            contact: args.opt("contact")?,
            license_info: args.opt("license_info")?,
            root_path,
            root_path_in_servers: args.or("root_path_in_servers", true)?,
            responses: args.opt("responses")?,
            callbacks: args.opt("callbacks")?,
            webhooks: Some(match args.opt("webhooks")? {
                Some(webhooks) => webhooks,
                None => new_api_router(py, None)?.into_any().unbind(),
            }),
            deprecated: args.opt("deprecated")?,
            include_in_schema: args.or("include_in_schema", true)?,
            swagger_ui_parameters: args.opt("swagger_ui_parameters")?,
            generate_unique_id_function: args.opt("generate_unique_id_function")?,
            separate_input_output_schemas: args.or("separate_input_output_schemas", true)?,
            openapi_external_docs: args.opt("openapi_external_docs")?,
            sync_to_threadpool: args.or("sync_to_threadpool", true)?,
            max_body_size: args.or("max_body_size", Some(16 * 1024 * 1024))?,
            max_field_size: args.or("max_field_size", Some(1024 * 1024))?,
            max_file_size: args.or("max_file_size", Some(16 * 1024 * 1024))?,
            reject_unknown_multipart_fields: args.or("reject_unknown_multipart_fields", false)?,
            trace_requests: args.or("trace_requests", false)?,
            catch_panics: args.or("catch_panics", false)?,
            request_timeout: args.opt("request_timeout")?,
            request_id_header: args.opt("request_id_header")?,
            powered_by_header: args.opt("powered_by_header")?,
            static_mounts: Vec::new(),
            frontend_mounts: Vec::new(),
            app_mounts: Vec::new(),
            asgi_mounts: Vec::new(),
            host_mounts: Vec::new(),
            metrics_path: None,
            openapi_schema: Mutex::new(None),
            openapi_routes_version: Mutex::new(None),
            asgi: new_asgi_cell(),
            stack_override: None,
            docs_routes: OnceLock::new(),
            routes_before_docs: 0,
            setup_docs_routes: SetupDocsRoutes::default(),
            docs_paths,
            openapi_version: "3.1.0".to_string(),
            telemetry: telemetry_config(py, args.opt("telemetry")?)?,
            native_telemetry: OnceLock::new(),
            // `__init__` makes the router of the app, with the app as its overrides provider.
            // `copy.copy` calls `__new__` alone and then shares the router of the original app.
            router: new_api_router(py, None)?.unbind(),
        })
    }
}

#[pymethods]
impl FastrAPI {
    /// Makes an app with FastAPI's defaults. Like `FastAPI.__init__`, `__init__` applies the
    /// arguments, so a subclass can take its own arguments and pass the settings to
    /// `super().__init__(...)`.
    #[new]
    #[pyo3(signature = (*_args, **_kwargs), text_signature = "(*, telemetry=None, debug=False, routes=None, title='FastAPI', summary=None, description='', version='0.1.0', openapi_url='/openapi.json', openapi_tags=None, servers=None, dependencies=None, default_response_class=None, redirect_slashes=True, docs_url='/docs', redoc_url='/redoc', swagger_ui_oauth2_redirect_url='/docs/oauth2-redirect', swagger_ui_init_oauth=None, middleware=None, exception_handlers=None, on_startup=None, on_shutdown=None, lifespan=None, terms_of_service=None, contact=None, license_info=None, root_path='', root_path_in_servers=True, responses=None, callbacks=None, webhooks=None, deprecated=None, include_in_schema=True, swagger_ui_parameters=None, generate_unique_id_function=None, separate_input_output_schemas=True, openapi_external_docs=None, strict_content_type=True, scalar_url=None, elements_url=None, dependency_overrides=None, sync_to_threadpool=True, max_body_size=16777216, max_field_size=1048576, max_file_size=16777216, reject_unknown_multipart_fields=False, trace_requests=False, catch_panics=False, request_timeout=None, request_id_header=None, powered_by_header=None)")]
    fn new(
        py: Python<'_>,
        _args: &Bound<'_, PyTuple>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        Self::configured(py, AppArgs(None))
    }

    /// Like `FastAPI.__init__`: applies the settings, makes the router of the app with the app
    /// as its dependency overrides provider, and adds the routes of the `routes` argument.
    #[pyo3(signature = (*args, **kwargs))]
    fn __init__(
        slf: &Bound<'_, Self>,
        args: &Bound<'_, PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<()> {
        ensure_positional_count(
            "FastAPI.__init__",
            (1, 1),
            1 + args.len(),
            kwargs.map_or(0, PyDictMethods::len),
        )?;
        let py = slf.py();
        let app_args = AppArgs(kwargs);
        app_args.ensure_known()?;
        let configured = Self::configured(py, app_args)?;
        let router = app_router(slf.as_any(), kwargs)?;
        let routes_before_docs = match app_args.opt::<Bound<'_, PyAny>>("routes")? {
            Some(routes) => constructor_routes(py, &router.borrow(), &routes)?,
            None => 0,
        };
        let mut app = slf.borrow_mut();
        *app = configured;
        app.router = router.unbind();
        app.routes_before_docs = routes_before_docs;
        Ok(())
    }

    /// FastAPI's `NativeTelemetry` of the app. It is made on first use, because
    /// OpenTelemetry is an optional dependency of fastrapi.
    #[getter(_native_telemetry)]
    fn native_telemetry<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        if let Some(native) = self.native_telemetry.get() {
            return Ok(native.bind(py).clone());
        }
        let native = native_telemetry(self.telemetry.bind(py).as_any())?;
        Ok(self
            .native_telemetry
            .get_or_init(|| native.unbind())
            .bind(py)
            .clone())
    }
}
