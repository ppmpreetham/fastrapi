//! The event handlers and the exception handlers of the `FastrAPI` application class.

use super::FastrAPI;
use crate::engine::exception_dispatch::invalidate_handler_cache;
use crate::ffi::decorators::{LifespanEvent, warn_on_event_deprecated};
use pyo3::prelude::*;
use pyo3::types::{PyAny, PyCFunction, PyDict, PyList, PyTuple};

impl FastrAPI {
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
