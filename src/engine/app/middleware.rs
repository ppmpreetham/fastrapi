//! The middleware methods of the `FastrAPI` application class.

use super::{FastrAPI, new_asgi_cell};
use crate::engine::build::asgi::call;
use fastrapi_http::middleware::{DeclaredLayer, PyMiddleware};
use fastrapi_pyutil::cached_py_import;
use pyo3::exceptions::{PyException, PyRuntimeError};
use pyo3::prelude::*;
use pyo3::types::{IntoPyDict, PyAny, PyCFunction, PyDict, PyTuple};
use pyo3::{Bound, intern};
use std::iter::once;
use std::sync::Arc;
use tracing::info;

cached_py_import!(STARLETTE_MIDDLEWARE, "starlette.middleware", "Middleware");
cached_py_import!(
    STARLETTE_BASE_HTTP_MIDDLEWARE,
    "starlette.middleware.base",
    "BaseHTTPMiddleware"
);

cached_py_import!(
    SERVER_ERROR_MIDDLEWARE,
    "starlette.middleware.errors",
    "ServerErrorMiddleware"
);

/// The handler of `500` or `Exception`, as FastAPI's `build_middleware_stack` picks it:
/// the last of the two keys in `exception_handlers` wins.
fn server_error_handler<'py>(handlers: &Bound<'py, PyAny>) -> PyResult<Option<Bound<'py, PyAny>>> {
    let py = handlers.py();
    let exception = py.get_type::<PyException>();
    handlers
        .call_method0(intern!(py, "items"))?
        .try_iter()?
        .try_fold(None, |handler, item| {
            let (key, value) = item?.extract::<(Bound<'py, PyAny>, Bound<'py, PyAny>)>()?;
            let server_error = key.is(&exception) || key.eq(500)?;
            Ok(if server_error { Some(value) } else { handler })
        })
}

impl FastrAPI {
    /// The `ServerErrorMiddleware` over the native stack of the app, as the outer layer of
    /// FastAPI's stack.
    fn server_error_stack<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        let py = slf.py();
        let kwargs = PyDict::new(py);
        kwargs.set_item(intern!(py, "app"), slf.getattr(intern!(py, "_asgi"))?)?;
        kwargs.set_item(
            intern!(py, "handler"),
            server_error_handler(&slf.getattr(intern!(py, "exception_handlers"))?)?,
        )?;
        kwargs.set_item(intern!(py, "debug"), slf.getattr(intern!(py, "debug"))?)?;
        SERVER_ERROR_MIDDLEWARE.get(py)?.call((), Some(&kwargs))
    }
}

#[pymethods]
impl FastrAPI {
    #[pyo3(signature = (middleware_class, *args, **kwargs))]
    fn add_middleware(
        &mut self,
        middleware_class: &Bound<'_, PyAny>,
        args: &Bound<'_, PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<()> {
        if self.asgi.get(middleware_class.py()).is_some() || self.stack_override.is_some() {
            return Err(PyRuntimeError::new_err(
                "Cannot add middleware after an application has started",
            ));
        }
        let py = middleware_class.py();
        let empty_dict;
        let opts = if let Some(dict) = kwargs {
            dict
        } else {
            empty_dict = PyDict::new(py);
            &empty_dict
        };
        self.middlewares.register(middleware_class, args, opts)?;
        let positional = PyTuple::new(
            py,
            once(middleware_class.clone())
                .chain(args)
                .collect::<Vec<_>>(),
        )?;
        let entry = STARLETTE_MIDDLEWARE.get(py)?.call(positional, Some(opts))?;
        self.user_middleware.bind(py).insert(0, entry)
    }

    /// Add a middleware to the application.
    ///
    /// Read more about it in the
    /// [FastAPI docs for Middleware](https://fastapi.tiangolo.com/tutorial/middleware/).
    ///
    /// ## Example
    ///
    /// ```python
    /// import time
    /// from typing import Awaitable, Callable
    ///
    /// from fastrapi import FastAPI, Request, Response
    ///
    /// app = FastAPI()
    ///
    ///
    /// @app.middleware("http")
    /// async def add_process_time_header(
    ///     request: Request, call_next: Callable[[Request], Awaitable[Response]]
    /// ) -> Response:
    ///     start_time = time.time()
    ///     response = await call_next(request)
    ///     process_time = time.time() - start_time
    ///     response.headers["X-Process-Time"] = str(process_time)
    ///     return response
    /// ```
    fn middleware(slf: Py<Self>, py: Python<'_>, middleware_type: String) -> PyResult<Py<PyAny>> {
        let decorator = move |args: &Bound<'_, PyTuple>,
                              _kwargs: Option<&Bound<'_, PyDict>>|
              -> PyResult<Py<PyAny>> {
            let py = args.py();
            let func: Py<PyAny> = args.get_item(0)?.unbind();
            let py_middleware = PyMiddleware::new(py, func.clone_ref(py));
            let entry = STARLETTE_MIDDLEWARE.get(py)?.call(
                (STARLETTE_BASE_HTTP_MIDDLEWARE.get(py)?,),
                Some(&[("dispatch", func.bind(py))].into_py_dict(py)?),
            )?;
            let mut app = slf.borrow_mut(py);
            app.user_middleware.bind(py).insert(0, entry)?;
            app.middlewares
                .order
                .push(DeclaredLayer::Decorator(Arc::new(py_middleware)));
            info!("🔗 Registered {} middleware", middleware_type);
            Ok(func)
        };
        PyCFunction::new_closure(
            py,
            Some(c"middleware"),
            Some(c"Registers middleware of given type"),
            decorator,
        )
        .map(Into::into)
    }

    #[getter]
    fn middleware_stack(slf: &Bound<'_, Self>) -> PyResult<Option<Py<PyAny>>> {
        let app = slf.borrow();
        if let Some(stack) = &app.stack_override {
            return Ok(Some(stack.clone_ref(slf.py())));
        }
        if app.asgi.get(slf.py()).is_none() {
            return Ok(None);
        }
        drop(app);
        Self::server_error_stack(slf).map(|stack| Some(stack.unbind()))
    }

    #[setter]
    fn set_middleware_stack(&mut self, stack: Option<Py<PyAny>>) {
        if stack.is_none() {
            self.asgi = new_asgi_cell();
        }
        self.stack_override = stack;
    }

    #[getter(_middleware_stack_override)]
    fn middleware_stack_override(&self, py: Python<'_>) -> Option<Py<PyAny>> {
        self.stack_override
            .as_ref()
            .map(|stack| stack.clone_ref(py))
    }

    /// Like FastAPI, the stack is a `ServerErrorMiddleware` with the handler of `500` or
    /// `Exception`. It wraps the native stack, which has the other layers.
    fn build_middleware_stack<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        slf.borrow_mut().asgi = new_asgi_cell();
        Self::server_error_stack(slf)
    }

    #[pyo3(name = "_asgi")]
    fn call_asgi<'py>(
        slf: &Bound<'py, Self>,
        scope: &Bound<'py, PyDict>,
        receive: Bound<'py, PyAny>,
        send: Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        call(Self::asgi_app(slf)?, scope, receive, send)
    }
}
