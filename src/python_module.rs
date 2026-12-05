//! The `#[pymodule]` definition of the `fastrapi` Python module.
//! This module exports the Python classes and functions and builds the submodules.
//! It also adds the submodules to `sys.modules`, thus Python can import them by name.

use crate::engine::app::FastrAPI;
use crate::ffi::compat::register_types;
use crate::ffi::decorators::api_router_type;
use crate::ffi::helpers::{Listing, TEST_CLIENT, add_lazy_attributes, py_helpers};
use fastrapi_http::background::background_tasks_type;
use fastrapi_http::exceptions::{
    PyWebSocketDisconnect, exceptions_module, websocket_exception_type,
};
use fastrapi_http::form::data::PyFormData;
use fastrapi_http::form::upload_file::upload_file_type;
use fastrapi_http::request::connection::PyHTTPConnection;
use fastrapi_http::request::py_request::PyRequest;
use fastrapi_http::response::classes::PyResponse;
use fastrapi_http::templating::PyJinja2Templates;
use fastrapi_http::websocket::PyWebSocket;
use fastrapi_pyutil::imports::register_module;
use fastrapi_routing::params::{PyDepends, PySecurity, params_module};
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::types::{PyList, PyModule, PyString};
use std::collections::HashSet;

fn register_asyncio_alias(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let asyncio = py.import("asyncio")?;
    m.add("asyncio", &asyncio)?;

    register_module(py, "fastrapi.asyncio", &asyncio)
}

/// Adds Starlette's `Middleware` class to `m`, the one name of `fastapi.middleware`.
fn add_middleware_class(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add(
        "Middleware",
        m.py()
            .import("starlette.middleware")?
            .getattr("Middleware")?,
    )
}

/// Adds Starlette's `Middleware` and `BaseHTTPMiddleware` classes to `m`.
fn add_starlette_middleware(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    add_middleware_class(m)?;
    m.add(
        "BaseHTTPMiddleware",
        py.import("starlette.middleware.base")?
            .getattr("BaseHTTPMiddleware")?,
    )
}

/// Adds Starlette's `WebSocketState` to `m`, if Starlette has it.
fn add_websocket_state(m: &Bound<'_, PyModule>) -> PyResult<()> {
    if let Ok(value) = m
        .py()
        .import("starlette.websockets")
        .and_then(|module| module.getattr("WebSocketState"))
    {
        m.add("WebSocketState", value)?;
    }
    Ok(())
}

/// Submodules that FastAPI exposes only as attributes, so `import fastapi.<name>` fails.
const ATTRIBUTE_ONLY_SUBMODULES: [&str; 1] = ["fastrapi.status"];

/// Whether `module` belongs to another package and a fastrapi module only imports it.
fn is_foreign_module(
    module: &Bound<'_, PyModule>,
    sys_modules: &Bound<'_, PyAny>,
) -> PyResult<bool> {
    let name = module.name()?;
    let name = name.to_cow()?;
    Ok(!name.starts_with("fastrapi")
        && sys_modules
            .get_item(name.as_ref())
            .is_ok_and(|registered| registered.is(module)))
}

/// Adds the native submodules of `module` to `sys.modules`, at any depth. like FastAPI's
/// modules, they have no `__all__`.
fn register_submodules(
    module: &Bound<'_, PyModule>,
    qualified_name: &str,
    sys_modules: &Bound<'_, PyAny>,
    visited: &mut HashSet<usize>,
) -> PyResult<()> {
    if !visited.insert(module.as_ptr() as usize) {
        return Ok(());
    }
    for (key, value) in module.dict().iter() {
        let (Ok(key), Ok(child)) = (key.cast::<PyString>(), value.cast::<PyModule>()) else {
            continue;
        };
        let child_name = format!("{qualified_name}.{}", key.to_str()?);
        if ATTRIBUTE_ONLY_SUBMODULES.contains(&child_name.as_str())
            || is_foreign_module(child, sys_modules)?
        {
            continue;
        }
        if !sys_modules.contains(child_name.as_str())? {
            sys_modules.set_item(child_name.as_str(), child)?;
        }
        if child.hasattr(intern!(child.py(), "__all__"))? {
            child.delattr(intern!(child.py(), "__all__"))?;
        }
        register_submodules(child, &child_name, sys_modules, visited)?;
    }
    Ok(())
}

fn register_submodules_in_sys_modules(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let sys_modules = m.py().import("sys")?.getattr("modules")?;
    register_submodules(m, "fastrapi", &sys_modules, &mut HashSet::default())
}

/// Adds the classes and the attributes of the top-level module.
fn add_core_classes(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    m.setattr("__package__", "fastrapi")?;
    m.add("BackgroundTasks", background_tasks_type(py)?)?;
    m.add("APIRouter", api_router_type(py)?)?;
    m.add("UploadFile", upload_file_type(py)?)?;
    m.setattr("__path__", PyList::empty(py))?;
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    let app = py.get_type::<FastrAPI>();
    app.setattr("__call__", py_helpers(py)?.getattr("asgi_call")?)?;
    m.add("FastAPI", app)?;
    m.add("Response", py.get_type::<PyResponse>())
}

/// Registers the fastrapi classes as virtual subclasses of the Starlette classes.
fn register_starlette_bases(py: Python<'_>) -> PyResult<()> {
    let bases = [
        (
            "starlette.requests",
            "HTTPConnection",
            py.get_type::<PyHTTPConnection>(),
        ),
        ("starlette.requests", "Request", py.get_type::<PyRequest>()),
        (
            "starlette.websockets",
            "WebSocket",
            py.get_type::<PyWebSocket>(),
        ),
        (
            "starlette.datastructures",
            "FormData",
            py.get_type::<PyFormData>(),
        ),
    ];
    for (module, name, class) in bases {
        py.import(module)?
            .getattr(name)?
            .call_method1("register", (class,))?;
    }
    Ok(())
}

/// Adds the `templating`, `testclient`, `applications`, `websockets`, `logger` and `types` submodules.
fn add_plain_submodules(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    m.add("Jinja2Templates", py.get_type::<PyJinja2Templates>())?;
    let templating = PyModule::new(py, "templating")?;
    templating.add_class::<PyJinja2Templates>()?;
    m.add_submodule(&templating)?;
    let testclient = PyModule::new(py, "testclient")?;
    add_lazy_attributes(&testclient, &[TEST_CLIENT], Listing::Listed)?;
    m.add_submodule(&testclient)?;

    let applications = PyModule::new(py, "applications")?;
    applications.add("FastAPI", py.get_type::<FastrAPI>())?;
    applications.add(
        "AppType",
        py.import("typing")?
            .getattr("TypeVar")?
            .call1(("AppType",))?,
    )?;
    m.add_submodule(&applications)?;
    let websockets = PyModule::new(py, "websockets")?;
    websockets.add("WebSocket", py.get_type::<PyWebSocket>())?;
    websockets.add(
        "WebSocketDisconnect",
        py.get_type::<PyWebSocketDisconnect>(),
    )?;
    add_websocket_state(&websockets)?;
    m.add_submodule(&websockets)?;
    let logger = PyModule::new(py, "logger")?;
    logger.add(
        "logger",
        py.import("logging")?
            .getattr("getLogger")?
            .call1(("fastapi",))?,
    )?;
    m.add_submodule(&logger)?;
    let types = PyModule::new(py, "types")?;
    register_types(&types)?;
    m.add_submodule(&types)
}

/// Adds the `middleware.asyncexitstack` submodule.
fn add_asyncexitstack_module(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let middleware_exit = PyModule::new(py, "asyncexitstack")?;
    let exit_stack_middleware = py_helpers(py)?.getattr("AsyncExitStackMiddleware")?;
    exit_stack_middleware.setattr("__module__", "fastrapi.middleware.asyncexitstack")?;
    middleware_exit.add("AsyncExitStackMiddleware", exit_stack_middleware)?;
    register_module(py, "fastrapi.middleware.asyncexitstack", &middleware_exit)?;
    m.getattr("middleware")?
        .setattr("__path__", PyList::empty(py))?;
    m.getattr("middleware")?
        .setattr("asyncexitstack", &middleware_exit)
}

/// Adds the `params` and `exceptions` submodules, and their top-level names.
fn add_params_and_exceptions(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let params = params_module(py)?;
    params.add("Depends", py.get_type::<PyDepends>())?;
    params.add("Security", py.get_type::<PySecurity>())?;
    for name in ["Query", "Path", "Header", "Cookie", "Body", "Form", "File"] {
        m.add(name, params.getattr(name)?)?;
    }
    m.add("params", params)?;
    let exceptions = exceptions_module(py)?;
    m.add("exceptions", exceptions)?;
    m.add("HTTPException", exceptions.getattr("HTTPException")?)?;
    m.add("WebSocketException", websocket_exception_type(py)?)
}

#[pymodule(gil_used = false)]
mod fastrapi {
    use pyo3::prelude::*;
    use pyo3::types::PyModule;

    use super::{
        add_asyncexitstack_module, add_core_classes, add_params_and_exceptions,
        add_plain_submodules, add_starlette_middleware, register_asyncio_alias,
        register_starlette_bases, register_submodules_in_sys_modules,
    };
    use crate::ffi::compat::add_security_imports;
    use crate::ffi::helpers::{Listing, TEST_CLIENT, WSGI_MIDDLEWARE, add_lazy_attributes};
    use crate::ffi::namespace::add_module_imports;
    use crate::ffi::routing::register as register_routing;
    use fastrapi_http::exceptions::exception_handlers_module;

    #[pymodule_export]
    use crate::engine::app::FastrAPI;

    #[pymodule_export]
    use fastrapi_http::request::connection::PyHTTPConnection as HTTPConnection;

    #[pymodule_export]
    use fastrapi_http::request::py_request::PyRequest as Request;

    #[pymodule_export]
    use fastrapi_http::websocket::PyWebSocket as WebSocket;

    #[pymodule_export]
    use fastrapi_http::exceptions::PyWebSocketDisconnect as WebSocketDisconnect;

    #[pymodule_export]
    use fastrapi_http::staticfiles::PyStaticFiles as StaticFiles;

    #[pymodule_export]
    use fastrapi_routing::params::PyDepends as Depends;
    #[pymodule_export]
    use fastrapi_routing::params::PySecurity as Security;

    #[pymodule_export]
    use fastrapi_routing::security::APIKeyCookie;
    #[pymodule_export]
    use fastrapi_routing::security::APIKeyHeader;
    #[pymodule_export]
    use fastrapi_routing::security::APIKeyQuery;
    #[pymodule_export]
    use fastrapi_routing::security::HTTPAuthorizationCredentials;
    #[pymodule_export]
    use fastrapi_routing::security::HTTPBasic;
    #[pymodule_export]
    use fastrapi_routing::security::HTTPBasicCredentials;
    #[pymodule_export]
    use fastrapi_routing::security::HTTPBearer;
    #[pymodule_export]
    use fastrapi_routing::security::OAuth2;
    #[pymodule_export]
    use fastrapi_routing::security::OAuth2PasswordBearer;
    #[pymodule_export]
    use fastrapi_routing::security::OAuth2PasswordRequestForm;
    #[pymodule_export]
    use fastrapi_routing::security::OAuth2PasswordRequestFormStrict;
    #[pymodule_export]
    use fastrapi_routing::security::PySecurityScopes as SecurityScopes;

    #[pymodule_export]
    use crate::engine::metrics::PyInstrumentator as Instrumentator;
    use crate::ffi::compat::register_compat_modules;
    use crate::ffi::encoders;
    use crate::ffi::openapi;
    use fastrapi_http::status::create_status_submodule;
    use fastrapi_routing::kernel_validation::kernel_validation_count;
    use fastrapi_routing::pydantic::register_pydantic_integration;

    #[pymodule]
    mod responses {
        #[pymodule_export]
        use fastrapi_http::response::classes::{
            PyFileResponse as FileResponse, PyHTMLResponse as HTMLResponse,
            PyJSONResponse as JSONResponse, PyORJSONResponse as ORJSONResponse,
            PyPlainTextResponse as PlainTextResponse, PyRedirectResponse as RedirectResponse,
            PyResponse, PyStreamingResponse as StreamingResponse, PyUJSONResponse as UJSONResponse,
        };
        #[pymodule_export]
        use fastrapi_http::response::sse::PyEventSourceResponse as EventSourceResponse;
    }

    #[pymodule]
    mod sse {
        #[pymodule_export]
        use fastrapi_http::response::sse::PyEventSourceResponse as EventSourceResponse;
        #[pymodule_export]
        use fastrapi_http::response::sse::PyServerSentEvent as ServerSentEvent;
        use fastrapi_http::response::sse::register_sse_api;
        use pyo3::prelude::*;

        #[pymodule_init]
        fn init(m: &Bound<'_, PyModule>) -> PyResult<()> {
            register_sse_api(m)
        }
    }

    #[pymodule]
    mod request {
        #[pymodule_export]
        use fastrapi_http::request::connection::{
            PyClientInfo as ClientInfo, PyHTTPConnection as HTTPConnection,
        };
        #[pymodule_export]
        use fastrapi_http::request::py_request::PyRequest as Request;
    }

    #[pymodule]
    mod requests {
        #[pymodule_export]
        use fastrapi_http::request::connection::PyHTTPConnection as HTTPConnection;
        #[pymodule_export]
        use fastrapi_http::request::py_request::PyRequest as Request;
    }

    #[pymodule]
    mod routing {
        use pyo3::prelude::*;

        use crate::ffi::decorators::api_router_type;
        use crate::ffi::helpers::py_dependant;
        use crate::ffi::placeholder::add_default_names;
        use crate::ffi::routing::register;

        #[pymodule_init]
        fn init(m: &Bound<'_, PyModule>) -> PyResult<()> {
            register(m)?;
            let py = m.py();
            m.add("ASGIApp", py.import("starlette.types")?.getattr("ASGIApp")?)?;
            m.add("_PING_INTERVAL", 15.0)?;
            add_default_names(m)?;
            m.add("APIRouter", api_router_type(py)?)?;
            let routing = py.import("starlette.routing")?;
            for name in [
                "BaseRoute",
                "Match",
                "Mount",
                "Route",
                "WebSocketRoute",
                "compile_path",
                "get_name",
                "request_response",
                "websocket_session",
            ] {
                if let Ok(value) = routing.getattr(name) {
                    m.add(name, value)?;
                }
            }
            let dependant = py_dependant(py)?;
            for name in [
                "serialize_response",
                "run_endpoint_function",
                "get_request_handler",
                "get_websocket_app",
            ] {
                m.add(name, dependant.getattr(name)?)?;
            }
            Ok(())
        }
    }

    #[pymodule]
    mod datastructures {
        use crate::ffi::placeholder::register_default_placeholder;
        use fastrapi_http::form::upload_file::upload_file_type;
        use fastrapi_pyutil::imports::register_module;
        use pyo3::prelude::*;

        #[pymodule_export]
        use fastrapi_http::form::data::PyFormData as FormData;
        #[pymodule_export]
        use fastrapi_http::request::url::PyURL as URL;

        #[pymodule_init]
        fn init(m: &Bound<'_, PyModule>) -> PyResult<()> {
            register_default_placeholder(m)?;
            let py = m.py();
            // the params source imports `_Unset` before the parent registers its submodules.
            register_module(py, "fastrapi.datastructures", m)?;
            m.add("UploadFile", upload_file_type(py)?)?;
            let module = py.import("starlette.datastructures")?;
            for name in [
                "Address",
                "Headers",
                "MutableHeaders",
                "QueryParams",
                "State",
            ] {
                if let Ok(value) = module.getattr(name) {
                    m.add(name, value)?;
                }
            }
            Ok(())
        }
    }

    #[pymodule]
    mod background {
        use fastrapi_http::background::background_tasks_type;
        use pyo3::prelude::*;

        #[pymodule_init]
        fn init(m: &Bound<'_, PyModule>) -> PyResult<()> {
            m.add(
                "P",
                m.py()
                    .import("typing")?
                    .getattr("ParamSpec")?
                    .call1(("P",))?,
            )?;
            m.add("BackgroundTasks", background_tasks_type(m.py())?)
        }
    }

    #[pymodule]
    mod security {
        use pyo3::prelude::*;

        use crate::ffi::compat::register_security;
        use fastrapi_routing::security::register_utils_submodule;
        #[pymodule_export]
        use fastrapi_routing::security::{
            APIKeyCookie, APIKeyHeader, APIKeyQuery, HTTPAuthorizationCredentials, HTTPBasic,
            HTTPBasicCredentials, HTTPBearer, HTTPDigest, OAuth2, OAuth2AuthorizationCodeBearer,
            OAuth2PasswordBearer, OAuth2PasswordRequestForm, OAuth2PasswordRequestFormStrict,
            OpenIdConnect, PySecurityScopes as SecurityScopes,
        };

        #[pymodule_init]
        fn init(m: &Bound<'_, PyModule>) -> PyResult<()> {
            register_utils_submodule(m).and_then(|()| register_security(m))
        }

        #[pymodule]
        mod api_key {
            #[pymodule_export]
            use fastrapi_routing::security::{APIKeyCookie, APIKeyHeader, APIKeyQuery};
        }

        #[pymodule]
        mod http {
            #[pymodule_export]
            use fastrapi_routing::security::{
                HTTPAuthorizationCredentials, HTTPBasic, HTTPBasicCredentials, HTTPBearer,
                HTTPDigest,
            };
        }

        #[pymodule]
        mod oauth2 {
            #[pymodule_export]
            use fastrapi_routing::security::{
                OAuth2, OAuth2AuthorizationCodeBearer, OAuth2PasswordBearer,
                OAuth2PasswordRequestForm, OAuth2PasswordRequestFormStrict,
                PySecurityScopes as SecurityScopes,
            };
        }

        #[pymodule]
        mod open_id_connect_url {
            #[pymodule_export]
            use fastrapi_routing::security::OpenIdConnect;
        }

        #[pymodule]
        mod base {
            #[pymodule_export]
            use fastrapi_routing::security::{OAuth2, PySecurityScopes as SecurityScopes};
        }
    }

    #[pymodule]
    mod dependencies {
        use crate::ffi::compat::register_dependencies;
        use pyo3::prelude::*;

        #[pymodule_init]
        fn init(m: &Bound<'_, PyModule>) -> PyResult<()> {
            register_dependencies(m)
        }
    }

    #[pymodule]
    mod staticfiles {
        #[pymodule_export]
        use fastrapi_http::staticfiles::PyStaticFiles as StaticFiles;
    }

    #[pymodule]
    mod templating {
        #[pymodule_export]
        use fastrapi_http::templating::PyJinja2Templates as Jinja2Templates;
    }

    #[pymodule]
    mod middleware {
        use crate::ffi::helpers::{Listing, WSGI_MIDDLEWARE, add_lazy_attributes};
        use crate::python_module::add_middleware_class;
        use pyo3::prelude::*;

        /// The middleware classes that FastAPI imports from their own submodules only. They
        /// stay importable from here, as the README and the examples import them, but out of `dir()`.
        const HIDDEN_CLASSES: &[(&str, &str)] = &[
            ("BaseHTTPMiddleware", "starlette.middleware.base"),
            ("CORSMiddleware", "fastrapi.middleware.cors"),
            ("GZipMiddleware", "fastrapi.middleware.gzip"),
            (
                "HTTPSRedirectMiddleware",
                "fastrapi.middleware.httpsredirect",
            ),
            ("SessionMiddleware", "fastrapi.middleware.sessions"),
            ("TrustedHostMiddleware", "fastrapi.middleware.trustedhost"),
            WSGI_MIDDLEWARE,
        ];

        #[pymodule_init]
        fn init(m: &Bound<'_, PyModule>) -> PyResult<()> {
            add_middleware_class(m)?;
            add_lazy_attributes(m, HIDDEN_CLASSES, Listing::Hidden)
        }

        #[pymodule]
        mod cors {

            #[pymodule_export]
            use fastrapi_http::middleware::CORSMiddleware;
        }

        #[pymodule]
        mod gzip {
            #[pymodule_export]
            use fastrapi_http::middleware::GZipMiddleware;
        }

        #[pymodule]
        mod httpsredirect {
            #[pymodule_export]
            use fastrapi_http::middleware::HTTPSRedirectMiddleware;
        }

        #[pymodule]
        mod sessions {
            #[pymodule_export]
            use fastrapi_http::middleware::SessionMiddleware;
            #[pymodule_export]
            use fastrapi_http::request::session::PySession as Session;
        }

        #[pymodule]
        mod trustedhost {
            #[pymodule_export]
            use fastrapi_http::middleware::TrustedHostMiddleware;
        }

        #[pymodule]
        mod wsgi {
            use crate::ffi::helpers::{Listing, WSGI_MIDDLEWARE, add_lazy_attributes};
            use pyo3::prelude::*;

            #[pymodule_init]
            fn init(m: &Bound<'_, PyModule>) -> PyResult<()> {
                add_lazy_attributes(m, &[WSGI_MIDDLEWARE], Listing::Listed)
            }
        }
    }

    #[pymodule]
    mod prometheus {
        #[pymodule_export]
        use crate::engine::metrics::PyInstrumentator as Instrumentator;
    }

    #[pymodule]
    mod websocket {
        use crate::python_module::add_websocket_state;
        use fastrapi_http::exceptions::{PyWebSocketDisconnect, websocket_exception_type};
        use pyo3::prelude::*;

        #[pymodule_export]
        use fastrapi_http::websocket::PyWebSocket as WebSocket;

        #[pymodule_init]
        fn init(m: &Bound<'_, PyModule>) -> PyResult<()> {
            let py = m.py();
            m.add(
                "WebSocketDisconnect",
                py.get_type::<PyWebSocketDisconnect>(),
            )?;
            m.add("WebSocketException", websocket_exception_type(py)?)?;
            add_websocket_state(m)
        }
    }

    #[pymodule_init]
    fn init(m: &Bound<'_, PyModule>) -> PyResult<()> {
        let py = m.py();
        add_core_classes(m)?;
        register_starlette_bases(py)?;
        add_starlette_middleware(m)?;
        add_lazy_attributes(m, &[WSGI_MIDDLEWARE, TEST_CLIENT], Listing::Listed)?;
        add_plain_submodules(m)?;
        add_asyncexitstack_module(m)?;
        add_params_and_exceptions(m)?;
        create_status_submodule(m)?;
        openapi::register(m)?;
        register_pydantic_integration(m)?;
        register_asyncio_alias(m)?;
        register_routing(m)?;
        encoders::register(m)?;
        register_compat_modules(m)?;
        m.add_function(wrap_pyfunction!(kernel_validation_count, m)?)?;
        let encoders = PyModule::new(py, "encoders")?;
        encoders::register(&encoders)?;
        encoders::register_tables(&encoders)?;
        m.add("encoders", encoders)?;
        register_submodules_in_sys_modules(m)?;
        add_security_imports(m)?;
        add_module_imports(m)?;
        m.add("exception_handlers", exception_handlers_module(py)?)?;

        Ok(())
    }
}
