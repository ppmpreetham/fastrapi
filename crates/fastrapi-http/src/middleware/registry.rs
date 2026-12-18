//! This module contains the middleware registry.
//! It finds the built-in middleware that fastrapi runs natively, by class identity,
//! and records each layer the application adds with its own configuration.
//! A Python middleware is recorded with its kind, which tells how it is called.

use fastrapi_pyutil::cached_py_import;
use fastrapi_pyutil::call::is_coroutine_code;
use fastrapi_pyutil::imports::INSPECT;
use fastrapi_pyutil::lazy::LazyPyAttr;
use pyo3::prelude::*;
use pyo3::pyclass::boolean_struct::True;
use pyo3::types::{PyAny, PyDict, PyTuple, PyType};
use pyo3::{PyClass, PyTypeInfo, intern};

use super::cors::{CORSMiddleware, CorsPolicy};
use super::gzip::GZipMiddleware;
use super::httpsredirect::{HTTPSRedirectMiddleware, parse_https_redirect_params};
use super::session::SessionMiddleware;
use super::trustedhost::TrustedHostMiddleware;

/// A middleware layer, in the order the application declared it.
/// A built-in layer keeps its own configuration, so adding one twice keeps both.
pub enum DeclaredLayer {
    Cors(&'static CorsPolicy),
    TrustedHost(&'static TrustedHostMiddleware),
    HttpsRedirect,
    GZip(&'static GZipMiddleware),
    Session(&'static SessionMiddleware),
    Custom(PyMiddleware),
    Decorator(PyMiddleware),
}

cached_py_import!(
    STARLETTE_CORS,
    "starlette.middleware.cors",
    "CORSMiddleware"
);
cached_py_import!(
    STARLETTE_TRUSTED_HOST,
    "starlette.middleware.trustedhost",
    "TrustedHostMiddleware"
);
cached_py_import!(
    STARLETTE_HTTPS_REDIRECT,
    "starlette.middleware.httpsredirect",
    "HTTPSRedirectMiddleware"
);
cached_py_import!(
    STARLETTE_GZIP,
    "starlette.middleware.gzip",
    "GZipMiddleware"
);
cached_py_import!(
    STARLETTE_SESSION,
    "starlette.middleware.sessions",
    "SessionMiddleware"
);
cached_py_import!(
    STARLETTE_BASE_HTTP,
    "starlette.middleware.base",
    "BaseHTTPMiddleware"
);

/// The configuration of a built-in middleware: its class is called with the keyword arguments.
fn configured<T: PyTypeInfo>(kwargs: &Bound<'_, PyDict>) -> PyResult<Py<T>> {
    kwargs
        .py()
        .get_type::<T>()
        .call((), Some(kwargs))?
        .cast_into::<T>()
        .map(Bound::unbind)
        .map_err(Into::into)
}

/// Keeps `config` for the rest of the process, like the server that runs its layer, so that
/// each request reads the configuration by reference.
fn leak_config<T: PyClass<Frozen = True> + Sync>(config: Py<T>) -> &'static T {
    Box::leak(Box::new(config)).get()
}

impl DeclaredLayer {
    fn cors(config: Py<CORSMiddleware>) -> PyResult<Self> {
        let policy = CorsPolicy::new(leak_config(config))?;
        Ok(Self::Cors(Box::leak(Box::new(policy))))
    }

    /// The native layer for a built-in middleware class and its keyword arguments.
    /// The class is matched by identity: fastrapi's own class or the Starlette class it
    /// replaces. Any other class, even one with the same name, is not built in.
    fn native(class: &Bound<'_, PyAny>, kwargs: &Bound<'_, PyDict>) -> PyResult<Option<Self>> {
        let py = class.py();
        let is = |native: Bound<'_, PyType>, starlette: &LazyPyAttr| -> PyResult<bool> {
            Ok(class.is(&native) || starlette.is_if_loaded(py, class)?)
        };
        let layer = if is(py.get_type::<CORSMiddleware>(), &STARLETTE_CORS)? {
            Self::cors(configured(kwargs)?)?
        } else if is(
            py.get_type::<TrustedHostMiddleware>(),
            &STARLETTE_TRUSTED_HOST,
        )? {
            Self::TrustedHost(leak_config(configured(kwargs)?))
        } else if is(
            py.get_type::<HTTPSRedirectMiddleware>(),
            &STARLETTE_HTTPS_REDIRECT,
        )? {
            parse_https_redirect_params(kwargs)?;
            Self::HttpsRedirect
        } else if is(py.get_type::<GZipMiddleware>(), &STARLETTE_GZIP)? {
            Self::GZip(leak_config(configured(kwargs)?))
        } else if is(py.get_type::<SessionMiddleware>(), &STARLETTE_SESSION)? {
            Self::Session(leak_config(configured(kwargs)?))
        } else {
            return Ok(None);
        };
        Ok(Some(layer))
    }

    /// The layer for a configured built-in middleware object, as in `middleware=[CORSMiddleware(...)]`.
    pub fn from_instance(item: &Bound<'_, PyAny>) -> PyResult<Option<Self>> {
        let layer = if let Ok(config) = item.extract::<Py<CORSMiddleware>>() {
            Self::cors(config)?
        } else if let Ok(config) = item.extract::<Py<TrustedHostMiddleware>>() {
            Self::TrustedHost(leak_config(config))
        } else if item.is_instance_of::<HTTPSRedirectMiddleware>() {
            Self::HttpsRedirect
        } else if let Ok(config) = item.extract::<Py<GZipMiddleware>>() {
            Self::GZip(leak_config(config))
        } else if let Ok(config) = item.extract::<Py<SessionMiddleware>>() {
            Self::Session(leak_config(config))
        } else {
            return Ok(None);
        };
        Ok(Some(layer))
    }
}

#[derive(Default)]
pub struct MiddlewareContainer {
    pub order: Vec<DeclaredLayer>,
}

impl MiddlewareContainer {
    pub fn register(
        &mut self,
        class: Bound<'_, PyAny>,
        args: Bound<'_, PyTuple>,
        kwargs: Bound<'_, PyDict>,
    ) -> PyResult<()> {
        let layer = if let Some(layer) = DeclaredLayer::native(&class, &kwargs)? {
            layer
        } else if let Some(dispatch) = http_dispatch(&class, &args, &kwargs)? {
            DeclaredLayer::Decorator(PyMiddleware::new(class.py(), dispatch.unbind()))
        } else {
            let middleware = PyMiddleware::from_custom(class, args, kwargs)?;
            tracing::info!("Enabled custom {:?} middleware", middleware.kind);
            DeclaredLayer::Custom(middleware)
        };
        self.order.push(layer);
        Ok(())
    }
}

/// The `dispatch` function of `Middleware(BaseHTTPMiddleware, dispatch=f)`, which FastAPI's
/// `middleware("http")` decorator adds. fastrapi runs it natively, as the decorator.
fn http_dispatch<'py>(
    class: &Bound<'py, PyAny>,
    args: &Bound<'py, PyTuple>,
    kwargs: &Bound<'py, PyDict>,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    let py = class.py();
    if !class.is(STARLETTE_BASE_HTTP.get(py)?) || !args.is_empty() || kwargs.len() != 1 {
        return Ok(None);
    }
    Ok(kwargs
        .get_item(intern!(py, "dispatch"))?
        .filter(|dispatch| !dispatch.is_none()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PyMiddlewareKind {
    /// The old style with one argument: `handler(ctx_dict) -> response|None`.
    Context,
    /// The starlette style: `handler(request, call_next) -> response`.
    CallNext,
    /// A raw ASGI middleware class: `async def __call__(self, scope, receive, send)`.
    Asgi,
}

pub struct PyMiddleware {
    pub func: Py<PyAny>,
    pub is_async: bool,
    pub kind: PyMiddlewareKind,
    pub init_kwargs: Option<Py<PyDict>>,
    pub init_args: Py<PyTuple>,
}

impl PyMiddleware {
    pub fn new(py: Python<'_>, func: Py<PyAny>) -> Self {
        let bound = func.bind(py);
        let is_async = is_async_code(
            bound
                .getattr(intern!(py, "__code__"))
                .or_else(|_| call_code(bound)),
        );

        let kind = match Self::call_param_count(py, bound) {
            Some(count) if count >= 2 => PyMiddlewareKind::CallNext,
            _ => PyMiddlewareKind::Context,
        };

        Self {
            func,
            is_async,
            kind,
            init_kwargs: None,
            init_args: PyTuple::empty(py).unbind(),
        }
    }

    /// The positional parameters of a class's `__call__` without `self`, read from its code, so
    /// no annotation is evaluated; else the parameters `inspect.signature` reports for `obj`.
    fn call_param_count(py: Python<'_>, obj: &Bound<'_, PyAny>) -> Option<usize> {
        if obj.is_instance_of::<PyType>() {
            return call_code(obj)
                .ok()?
                .getattr(intern!(py, "co_argcount"))
                .ok()?
                .extract::<usize>()
                .ok()?
                .checked_sub(1);
        }
        parameter_count(obj)
    }

    pub fn from_custom(
        obj: Bound<'_, PyAny>,
        args: Bound<'_, PyTuple>,
        kwargs: Bound<'_, PyDict>,
    ) -> PyResult<Self> {
        let py = obj.py();
        let is_class = obj.is_instance_of::<PyType>();
        // Like FastAPI, a class is a raw ASGI middleware made as `cls(app, ...)`; only a class whose
        // `__call__` takes `(request)` or `(request, call_next)` is a fastrapi middleware.
        if is_class && !matches!(Self::call_param_count(py, &obj), Some(1 | 2)) {
            return Ok(Self {
                is_async: is_async_code(call_code(&obj)),
                func: obj.unbind(),
                kind: PyMiddlewareKind::Asgi,
                init_kwargs: Some(kwargs.unbind()),
                init_args: args.unbind(),
            });
        }

        let instance = if is_class {
            obj.call(args, Some(&kwargs))?
        } else if !kwargs.is_empty() {
            obj.call((), Some(&kwargs))?
        } else {
            obj
        };

        let kind = if parameter_count(&instance).unwrap_or(1) >= 2 {
            PyMiddlewareKind::CallNext
        } else {
            PyMiddlewareKind::Context
        };

        let is_async = is_async_code(call_code(instance.get_type().as_any()));

        Ok(Self {
            func: instance.unbind(),
            is_async,
            kind,
            init_kwargs: None,
            init_args: PyTuple::empty(py).unbind(),
        })
    }
}

/// The number of parameters that `inspect.signature` reports for `callable`.
fn parameter_count(callable: &Bound<'_, PyAny>) -> Option<usize> {
    let py = callable.py();
    INSPECT
        .get(py)
        .ok()?
        .call_method1(intern!(py, "signature"), (callable,))
        .ok()?
        .getattr(intern!(py, "parameters"))
        .ok()?
        .len()
        .ok()
}

/// The code object of the `__call__` method of `owner`.
fn call_code<'py>(owner: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let py = owner.py();
    owner
        .getattr(intern!(py, "__call__"))?
        .getattr(intern!(py, "__code__"))
}

/// Whether `code` is the code object of an `async def`. A lookup that failed gives `false`.
fn is_async_code(code: PyResult<Bound<'_, PyAny>>) -> bool {
    code.and_then(|code| is_coroutine_code(&code))
        .unwrap_or(false)
}
