//! The OpenTelemetry spans of the steps of a route handler: the dependencies, the endpoint
//! and the serialization.

use fastrapi_pyutil::cached_py_import;
use fastrapi_routing::route::RouteHandler;
use fastrapi_runtime::py_bridge::request_context;
use pyo3::prelude::*;

cached_py_import!(
    START_OPERATION,
    "fastrapi.telemetry._api",
    "start_operation"
);
cached_py_import!(
    FINISH_OPERATION,
    "fastrapi.telemetry._api",
    "finish_operation"
);

/// A `fastapi.dependencies`, `fastapi.endpoint` or `fastapi.serialization` span, current in the
/// request's context while it is open. It does nothing on routes without operation spans.
pub(crate) struct Operation {
    name: &'static str,
    open: Option<(Py<PyAny>, Py<PyAny>)>,
}

impl Operation {
    pub(crate) fn start(py: Python<'_>, handler: &RouteHandler, name: &'static str) -> Self {
        let open = handler
            .execution
            .operation_spans
            .then(|| Self::open(py, name, handler.execution.func.bind(py)))
            .and_then(|opened| {
                opened.unwrap_or_else(|err| {
                    err.print(py);
                    None
                })
            });
        Self { name, open }
    }

    fn open(
        py: Python<'_>,
        name: &'static str,
        function: &Bound<'_, PyAny>,
    ) -> PyResult<Option<(Py<PyAny>, Py<PyAny>)>> {
        let Some(context) = request_context(py)? else {
            return Ok(None);
        };
        let operation = START_OPERATION.get(py)?.call1((&context, name, function))?;
        Ok((!operation.is_none()).then(|| (context, operation.unbind())))
    }

    pub(crate) fn finish(self, error: Option<&PyErr>) {
        let Some((context, operation)) = self.open else {
            return;
        };
        Python::attach(|py| {
            let error = error.map(|err| err.value(py).clone());
            if let Err(err) = FINISH_OPERATION
                .get(py)
                .and_then(|finish| finish.call1((context, self.name, operation, error)))
            {
                err.print(py);
            }
        });
    }
}
