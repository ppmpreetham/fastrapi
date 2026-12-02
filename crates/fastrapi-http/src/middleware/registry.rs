//! This module contains the middleware registry.
//! It finds the built-in middleware that fastrapi runs natively, by class identity,
//! and records each layer the application adds with its own configuration.
//! A Python middleware is recorded with its kind, which tells how it is called.

use std::sync::Arc;

use fastrapi_pyutil::cached_py_import;
use fastrapi_pyutil::call::is_coroutine_code;
use fastrapi_pyutil::imports::INSPECT;
use fastrapi_pyutil::lazy::LazyPyAttr;
use pyo3::prelude::*;
use pyo3::types::{PyAny, PyDict, PyTuple, PyType};
use pyo3::{PyTypeInfo, intern};

use super::cors::{CORSMiddleware, CorsPolicy};
use super::gzip::GZipMiddleware;
use super::httpsredirect::{HTTPSRedirectMiddleware, parse_https_redirect_params};
use super::session::SessionMiddleware;
use super::trustedhost::TrustedHostMiddleware;

/// A middleware layer, in the order the application declared it.
/// A built-in layer keeps its own configuration, so adding one twice keeps both.
#[derive(Clone)]
pub enum DeclaredLayer {
    Cors(Arc<CorsPolicy>),
    TrustedHost(TrustedHostMiddleware),
    HttpsRedirect,
    GZip(GZipMiddleware),
    Session(SessionMiddleware),
    Custom(Arc<PyMiddleware>),
    Decorator(Arc<PyMiddleware>),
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

/// The configuration of a built-in middleware: its class is called with the keyword arguments.
fn configured<'py, T>(kwargs: &Bound<'py, PyDict>) -> PyResult<T>
where
    T: PyTypeInfo + for<'a> FromPyObject<'a, 'py>,
{
    kwargs
        .py()
        .get_type::<T>()
        .call((), Some(kwargs))?
        .extract()
        .map_err(Into::into)
}

impl DeclaredLayer {
    /// The native layer for a built-in middleware class and its keyword arguments.
    /// The class is matched by identity: fastrapi's own class or the Starlette class it
    /// replaces. Any other class, even one with the same name, is not built in.
    fn native(class: &Bound<'_, PyAny>, kwargs: &Bound<'_, PyDict>) -> PyResult<Option<Self>> {
        let py = class.py();
        let is = |native: Bound<'_, PyType>, starlette: &LazyPyAttr| -> PyResult<bool> {
            Ok(class.is(&native) || class.is(starlette.get(py)?))
        };
        let layer = if is(py.get_type::<CORSMiddleware>(), &STARLETTE_CORS)? {
            Self::Cors(Arc::new(CorsPolicy::new(&configured::<CORSMiddleware>(
                kwargs,
            )?)?))
        } else if is(
            py.get_type::<TrustedHostMiddleware>(),
            &STARLETTE_TRUSTED_HOST,
        )? {
            Self::TrustedHost(configured(kwargs)?)
        } else if is(
            py.get_type::<HTTPSRedirectMiddleware>(),
            &STARLETTE_HTTPS_REDIRECT,
        )? {
            parse_https_redirect_params(kwargs)?;
            Self::HttpsRedirect
        } else if is(py.get_type::<GZipMiddleware>(), &STARLETTE_GZIP)? {
            Self::GZip(configured(kwargs)?)
        } else if is(py.get_type::<SessionMiddleware>(), &STARLETTE_SESSION)? {
            Self::Session(configured(kwargs)?)
        } else {
            return Ok(None);
        };
        Ok(Some(layer))
    }

    /// The layer for a configured built-in middleware object, as in `middleware=[CORSMiddleware(...)]`.
    pub fn from_instance(item: &Bound<'_, PyAny>) -> PyResult<Option<Self>> {
        let layer = if let Ok(config) = item.cast::<CORSMiddleware>() {
            Self::Cors(Arc::new(CorsPolicy::new(&config.borrow())?))
        } else if let Ok(config) = item.cast::<TrustedHostMiddleware>() {
            Self::TrustedHost(config.borrow().clone())
        } else if item.is_instance_of::<HTTPSRedirectMiddleware>() {
            Self::HttpsRedirect
        } else if let Ok(config) = item.cast::<GZipMiddleware>() {
            Self::GZip(config.borrow().clone())
        } else if let Ok(config) = item.cast::<SessionMiddleware>() {
            Self::Session(config.borrow().clone())
        } else {
            return Ok(None);
        };
        Ok(Some(layer))
    }
}

#[derive(Clone, Default)]
pub struct MiddlewareContainer {
    pub order: Vec<DeclaredLayer>,
}

impl MiddlewareContainer {
    pub fn register(
        &mut self,
        class: &Bound<'_, PyAny>,
        args: &Bound<'_, PyTuple>,
        kwargs: &Bound<'_, PyDict>,
    ) -> PyResult<()> {
        let layer = if let Some(layer) = DeclaredLayer::native(class, kwargs)? {
            layer
        } else {
            let middleware = PyMiddleware::from_custom(class.py(), class, args, Some(kwargs))?;
            tracing::info!("Enabled custom {:?} middleware", middleware.kind);
            DeclaredLayer::Custom(Arc::new(middleware))
        };
        self.order.push(layer);
        Ok(())
    }

    /// The Python objects of the Python middleware that only this container refers to.
    /// The garbage collector reads them to find the reference cycles through an app. A
    /// middleware that a copy or a built server shares is left out, so the collector does
    /// not count its one reference more than once.
    pub fn owned_python_objects(&self) -> impl Iterator<Item = &Py<PyAny>> {
        self.order
            .iter()
            .filter_map(|layer| match layer {
                DeclaredLayer::Custom(middleware) | DeclaredLayer::Decorator(middleware)
                    if Arc::strong_count(middleware) == 1 =>
                {
                    Some(middleware)
                }
                _ => None,
            })
            .flat_map(|middleware| {
                [
                    Some(&middleware.func),
                    Some(middleware.init_args.as_any()),
                    middleware.init_kwargs.as_ref().map(Py::as_any),
                ]
                .into_iter()
                .flatten()
            })
    }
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

#[derive(Clone)]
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

    fn call_param_count(py: Python<'_>, obj: &Bound<'_, PyAny>) -> Option<usize> {
        let target = if obj.is_instance_of::<PyType>() {
            obj.getattr(intern!(py, "__call__")).ok()?
        } else {
            obj.clone()
        };
        let sig = INSPECT
            .get(py)
            .ok()?
            .call_method1(intern!(py, "signature"), (target,))
            .ok()?;
        let parameters = sig.getattr(intern!(py, "parameters")).ok()?;
        let count = parameters.len().ok()?;
        Some(if obj.is_instance_of::<PyType>() {
            count.saturating_sub(1)
        } else {
            count
        })
    }

    pub fn from_custom(
        py: Python<'_>,
        obj: &Bound<'_, PyAny>,
        args: &Bound<'_, PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        if obj.is_instance_of::<PyType>() && Self::call_param_count(py, obj) == Some(3) {
            return Ok(Self {
                func: obj.clone().unbind(),
                is_async: is_async_code(call_code(obj)),
                kind: PyMiddlewareKind::Asgi,
                init_kwargs: kwargs.map(|kw| kw.clone().unbind()),
                init_args: args.clone().unbind(),
            });
        }

        let instance: Bound<'_, PyAny> = if obj.is_instance_of::<PyType>() {
            obj.call(args, kwargs)?
        } else if let Some(kwargs) = kwargs
            && !kwargs.is_empty()
        {
            obj.call((), Some(kwargs))?
        } else {
            obj.clone()
        };

        let param_count = INSPECT
            .get(py)
            .ok()
            .and_then(|inspect| {
                inspect
                    .call_method1(intern!(py, "signature"), (instance.clone(),))
                    .ok()
            })
            .and_then(|sig| sig.getattr(intern!(py, "parameters")).ok())
            .and_then(|params| params.call_method0(intern!(py, "values")).ok())
            .and_then(|values| values.len().ok())
            .unwrap_or(1);

        let kind = if param_count >= 2 {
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
