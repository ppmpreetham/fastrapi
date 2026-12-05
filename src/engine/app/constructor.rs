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

#[pymethods]
impl FastrAPI {
    // `__new__` takes the positional arguments too, so that `__init__` rejects them with
    // FastAPI's message and a subclass `__init__` can take its own.
    #[new]
    #[pyo3(signature = (
        *_args,
        debug=false,
        routes=None,
        title="FastAPI".to_string(),
        summary=None,
        description=String::new(),
        version="0.1.0".to_string(),
        openapi_url=Some("/openapi.json".to_string()),
        openapi_tags=None,
        servers=None,
        dependencies=None,
        default_response_class=None,
        redirect_slashes=true,
        docs_url=Some("/docs".to_string()),
        redoc_url=Some("/redoc".to_string()),
        scalar_url=None,
        elements_url=None,
        swagger_ui_oauth2_redirect_url=Some("/docs/oauth2-redirect".to_string()),
        swagger_ui_init_oauth=None,
        middleware=None,
        dependency_overrides=None,
        exception_handlers=None,
        on_startup=None,
        on_shutdown=None,
        lifespan=None,
        terms_of_service=None,
        contact=None,
        license_info=None,
        root_path=String::new(),
        root_path_in_servers=true,
        responses=None,
        callbacks=None,
        webhooks=None,
        deprecated=None,
        include_in_schema=true,
        swagger_ui_parameters=None,
        generate_unique_id_function=None,
        separate_input_output_schemas=true,
        openapi_external_docs=None,
        strict_content_type=None,
        sync_to_threadpool=true,
        max_body_size=Some(16 * 1024 * 1024),
        max_field_size=Some(1024 * 1024),
        max_file_size=Some(16 * 1024 * 1024),
        reject_unknown_multipart_fields=false,
        trace_requests=false,
        catch_panics=false,
        request_timeout=None,
        request_id_header=None,
        powered_by_header=None,
        telemetry=None,
    ), text_signature = "(*, telemetry=None, debug=False, routes=None, title='FastAPI', summary=None, description='', version='0.1.0', openapi_url='/openapi.json', openapi_tags=None, servers=None, dependencies=None, default_response_class=None, redirect_slashes=True, docs_url='/docs', redoc_url='/redoc', swagger_ui_oauth2_redirect_url='/docs/oauth2-redirect', swagger_ui_init_oauth=None, middleware=None, exception_handlers=None, on_startup=None, on_shutdown=None, lifespan=None, terms_of_service=None, contact=None, license_info=None, root_path='', root_path_in_servers=True, responses=None, callbacks=None, webhooks=None, deprecated=None, include_in_schema=True, swagger_ui_parameters=None, generate_unique_id_function=None, separate_input_output_schemas=True, openapi_external_docs=None, strict_content_type=True, scalar_url=None, elements_url=None, dependency_overrides=None, sync_to_threadpool=True, max_body_size=16777216, max_field_size=1048576, max_file_size=16777216, reject_unknown_multipart_fields=False, trace_requests=False, catch_panics=False, request_timeout=None, request_id_header=None, powered_by_header=None)")]
    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "FastAPI constructor signature requires multiple configuration flags"
    )]
    fn new(
        py: Python<'_>,
        _args: &Bound<'_, PyTuple>,
        debug: bool,
        routes: Option<Py<PyAny>>,
        title: String,
        summary: Option<String>,
        description: String,
        version: String,
        openapi_url: Option<String>,
        openapi_tags: Option<Py<PyAny>>,
        servers: Option<Py<PyAny>>,
        dependencies: Option<Py<PyAny>>,
        default_response_class: Option<Py<PyAny>>,
        redirect_slashes: bool,
        docs_url: Option<String>,
        redoc_url: Option<String>,
        scalar_url: Option<String>,
        elements_url: Option<String>,
        swagger_ui_oauth2_redirect_url: Option<String>,
        swagger_ui_init_oauth: Option<Py<PyAny>>,
        middleware: Option<Py<PyAny>>,
        dependency_overrides: Option<Py<PyAny>>,
        exception_handlers: Option<Py<PyAny>>,
        on_startup: Option<Py<PyAny>>,
        on_shutdown: Option<Py<PyAny>>,
        lifespan: Option<Py<PyAny>>,
        terms_of_service: Option<String>,
        contact: Option<Py<PyAny>>,
        license_info: Option<Py<PyAny>>,
        root_path: String,
        root_path_in_servers: bool,
        responses: Option<Py<PyAny>>,
        callbacks: Option<Py<PyAny>>,
        webhooks: Option<Py<PyAny>>,
        deprecated: Option<bool>,
        include_in_schema: bool,
        swagger_ui_parameters: Option<Py<PyAny>>,
        generate_unique_id_function: Option<Py<PyAny>>,
        separate_input_output_schemas: bool,
        openapi_external_docs: Option<Py<PyAny>>,
        strict_content_type: Option<bool>,
        sync_to_threadpool: bool,
        max_body_size: Option<usize>,
        max_field_size: Option<usize>,
        max_file_size: Option<usize>,
        reject_unknown_multipart_fields: bool,
        trace_requests: bool,
        catch_panics: bool,
        request_timeout: Option<u64>,
        request_id_header: Option<String>,
        powered_by_header: Option<String>,
        telemetry: Option<Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        // only the router of the app keeps it, and `__init__` makes that router.
        let _ = strict_content_type;
        ensure_openapi_metadata(openapi_url.as_deref(), &title, &version)?;
        if !root_path.is_empty() {
            PyErr::warn(
                py,
                &py.get_type::<PyFastAPIDeprecationWarning>(),
                c"The `root_path` parameter is deprecated. Configure the server's root path instead, for example with `fastapi run --root-path /api/v1`.",
                1,
            )?;
        }
        let default_response_class = match default_response_class {
            Some(c) => c,
            None => py
                .import(intern!(py, "fastrapi"))
                .and_then(|m| m.getattr(intern!(py, "responses")))
                .and_then(|r| r.getattr(intern!(py, "JSONResponse")))
                .map(Bound::unbind)?,
        };
        // like FastAPI's `servers or []`.
        let servers = match servers {
            Some(servers) if servers.bind(py).is_truthy()? => servers,
            _ => PyList::empty(py).into_any().unbind(),
        };
        let docs_paths = DocsPaths::new(
            openapi_url.as_deref(),
            docs_url.as_deref(),
            swagger_ui_oauth2_redirect_url.as_deref(),
            redoc_url.as_deref(),
        );
        Ok(Self {
            debug,
            state: new_state(py),
            routes,
            title,
            summary,
            description,
            version,
            openapi_url,
            openapi_tags,
            servers: Some(servers),
            dependencies,
            default_response_class,
            redirect_slashes,
            docs_url,
            redoc_url,
            scalar_url,
            elements_url,
            swagger_ui_oauth2_redirect_url,
            swagger_ui_init_oauth,
            user_middleware: user_middleware(py, middleware)?,
            dependency_overrides: dependency_overrides.or_else(|| Some(PyDict::new(py).into())),
            exception_handlers: Some(exception_registry(py, exception_handlers)?),
            on_startup,
            on_shutdown,
            lifespan,
            terms_of_service,
            contact,
            license_info,
            root_path,
            root_path_in_servers,
            responses,
            callbacks,
            webhooks: match webhooks {
                Some(webhooks) => Some(webhooks),
                None => Some(new_api_router(py, None)?.into_any().unbind()),
            },
            deprecated,
            include_in_schema,
            swagger_ui_parameters,
            generate_unique_id_function,
            separate_input_output_schemas,
            openapi_external_docs,
            sync_to_threadpool,
            max_body_size,
            max_field_size,
            max_file_size,
            reject_unknown_multipart_fields,
            trace_requests,
            catch_panics,
            request_timeout,
            request_id_header,
            powered_by_header,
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
            telemetry: telemetry_config(py, telemetry)?,
            native_telemetry: OnceLock::new(),
            // the app object does not exist yet, so `__init__` makes the router of the app.
            // `copy.copy` calls `__new__` alone and then shares the router of the original app.
            router: new_api_router(py, None)?.unbind(),
        })
    }

    /// Like `FastAPI.__init__`, makes the router of the app with the app as its dependency
    /// overrides provider, and adds the routes of the `routes` argument to it.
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
        let router = app_router(slf.as_any(), kwargs)?;
        let routes = kwargs
            .map(|kwargs| kwargs.get_item(intern!(py, "routes")))
            .transpose()?
            .flatten()
            .filter(|routes| !routes.is_none());
        let routes_before_docs = match routes {
            Some(routes) => constructor_routes(py, &router.borrow(), &routes)?,
            None => 0,
        };
        let mut app = slf.borrow_mut();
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
