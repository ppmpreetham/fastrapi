//! The teardown of generator dependencies for the sync and the async driver.
//! The teardowns run in reverse order, and each generator gets the exception in flight at its `yield`.

use super::node::DependencyNode;
use fastrapi_pyutil::cached_py_import;
use fastrapi_runtime::py_bridge::{IfMissing, current_server};
use fastrapi_runtime::server_state::EventLoop;
use fastrapi_runtime::{blocking, py_bridge};
use pyo3::PyTypeInfo;
use pyo3::exceptions::{PyBaseException, PyRuntimeError, PyStopAsyncIteration, PyStopIteration};
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::types::PyAny;
use smallvec::SmallVec;
use std::mem::take;

cached_py_import!(
    RUN_COROUTINE_THREADSAFE,
    "asyncio",
    "run_coroutine_threadsafe"
);

#[derive(Debug)]
pub struct TeardownTask {
    pub generator: Py<PyAny>,
    pub is_async: bool,
    pub function_scope: bool,
}

impl TeardownTask {
    /// The teardown of a generator dependency, with the scope of its node.
    #[inline]
    pub(super) const fn new(node: &DependencyNode, generator: Py<PyAny>, is_async: bool) -> Self {
        Self {
            generator,
            is_async,
            function_scope: node.function_scope,
        }
    }
}

pub type TeardownTasks = SmallVec<[TeardownTask; 4]>;

#[must_use]
pub fn split_function_scope(teardowns: TeardownTasks) -> (TeardownTasks, TeardownTasks) {
    teardowns.into_iter().partition(|task| task.function_scope)
}

/// Finishes the yield dependencies of a sync route and logs a teardown failure, for callers
/// with no request left to fail. See `run_teardowns_sync`.
#[inline(always)]
pub fn execute_teardowns_sync(py: Python<'_>, teardowns: TeardownTasks, error: Option<&PyErr>) {
    if teardowns.is_empty() {
        return;
    }
    if let Err(raised) = run_teardowns_sync(py, teardowns, error) {
        log_teardown_error(py, &raised);
    }
}

/// Finishes the yield dependencies in reverse order, as `ExitStack.__exit__` does in FastAPI:
/// each one sees the exception in flight at its `yield`, a new exception raised by a teardown
/// replaces it for the teardowns after it, and that new exception is returned. Re-raising the
/// exception that was thrown in is not a new failure.
pub fn run_teardowns_sync(
    py: Python<'_>,
    teardowns: TeardownTasks,
    error: Option<&PyErr>,
) -> PyResult<()> {
    let mut unwind = Unwind::new(error);
    for task in teardowns.into_iter().rev() {
        let in_flight = unwind.in_flight();
        let outcome = if task.is_async {
            close_async_from_sync(py, task.generator.bind(py), in_flight)
        } else {
            py_bridge::enter_request_copy(py, IfMissing::Create)
                .and_then(|_entered| finish_sync_generator(py, task.generator.bind(py), in_flight))
        };
        unwind.record(outcome);
    }
    unwind.finish()
}

/// Finishes the yield dependencies of an async route or a websocket and logs a teardown failure,
/// as uvicorn logs an exception that escapes the application. See `run_teardowns_async`.
pub async fn execute_teardowns_async(
    event_loop: EventLoop,
    teardowns: TeardownTasks,
    error: Option<&PyErr>,
) {
    if teardowns.is_empty() {
        return;
    }
    if let Err(raised) = run_teardowns_async(event_loop, teardowns, error).await {
        Python::attach(|py| log_teardown_error(py, &raised));
    }
}

/// `run_teardowns_sync` for an async route: async generators are resumed on the event loop and
/// sync ones on the blocking pool, as FastAPI runs them through `contextmanager_in_threadpool`.
pub async fn run_teardowns_async(
    event_loop: EventLoop,
    teardowns: TeardownTasks,
    error: Option<&PyErr>,
) -> PyResult<()> {
    let mut unwind = Unwind::new(error);
    let mut sync_batch: Vec<Py<PyAny>> = Vec::new();

    for task in teardowns.into_iter().rev() {
        if task.is_async {
            flush_sync_teardowns(&mut sync_batch, &mut unwind).await;
            let outcome =
                finish_async_generator(event_loop, task.generator, unwind.in_flight()).await;
            unwind.record(outcome);
        } else {
            sync_batch.push(task.generator);
        }
    }
    flush_sync_teardowns(&mut sync_batch, &mut unwind).await;
    unwind.finish()
}

/// The exception state while yield dependencies finish. The sync and the async teardown share this rule:
/// each generator sees the exception in flight, and an exception that a teardown raises replaces it.
struct Unwind<'a> {
    /// The exception the teardown started with.
    error: Option<&'a PyErr>,
    /// The last exception a teardown raised.
    raised: Option<PyErr>,
}

impl<'a> Unwind<'a> {
    #[inline]
    const fn new(error: Option<&'a PyErr>) -> Self {
        Self {
            error,
            raised: None,
        }
    }

    /// The exception the next generator sees at its `yield`.
    #[inline]
    fn in_flight(&self) -> Option<&PyErr> {
        self.raised.as_ref().or(self.error)
    }

    #[inline]
    fn record(&mut self, outcome: PyResult<()>) {
        if let Err(new) = outcome {
            self.raised = Some(new);
        }
    }

    #[inline]
    fn finish(self) -> PyResult<()> {
        self.raised.map_or(Ok(()), Err)
    }
}

async fn flush_sync_teardowns(batch: &mut Vec<Py<PyAny>>, unwind: &mut Unwind<'_>) {
    if batch.is_empty() {
        return;
    }
    let generators = take(batch);
    let in_flight = Python::attach(|py| unwind.in_flight().map(|error| error.clone_ref(py)));
    let outcome = blocking::run_python(move |py| {
        let mut unwind = Unwind::new(in_flight.as_ref());
        for generator in generators {
            let outcome = finish_sync_generator(py, generator.bind(py), unwind.in_flight());
            unwind.record(outcome);
        }
        unwind.finish()
    })
    .await;
    unwind.record(
        outcome.unwrap_or_else(|panicked| Err(PyRuntimeError::new_err(panicked.to_string()))),
    );
}

/// Resumes one sync generator at its `yield`, as `contextmanager.__exit__` does.
fn finish_sync_generator(
    py: Python<'_>,
    generator: &Bound<'_, PyAny>,
    error: Option<&PyErr>,
) -> PyResult<()> {
    let finished = match error {
        Some(error) => generator.call_method1(intern!(py, "throw"), (thrown(py, error),)),
        None => generator.call_method0(intern!(py, "__next__")),
    };
    match teardown_outcome::<PyStopIteration>(py, finished.map(Bound::unbind), error) {
        Ok(true) => Ok(()),
        Ok(false) => {
            // It yielded again; close it before reporting, as contextlib does.
            let closed = generator.call_method0(intern!(py, "close"));
            Err(closed.err().unwrap_or_else(|| didnt_stop(error, "throw()")))
        }
        Err(raised) => Err(raised),
    }
}

/// Resumes one async generator at its `yield`, as `asynccontextmanager.__aexit__` does.
async fn finish_async_generator(
    event_loop: EventLoop,
    generator: Py<PyAny>,
    error: Option<&PyErr>,
) -> PyResult<()> {
    let resume = Python::attach(|py| {
        let generator = generator.bind(py);
        let coroutine = match error {
            Some(error) => generator.call_method1(intern!(py, "athrow"), (thrown(py, error),)),
            None => generator.call_method0(intern!(py, "__anext__")),
        }?;
        py_bridge::schedule_task(py, event_loop, coroutine)
    });
    let finished = match resume {
        Ok(future) => future.await,
        Err(raised) => Err(raised),
    };
    let stopped =
        Python::attach(|py| teardown_outcome::<PyStopAsyncIteration>(py, finished, error))?;
    if stopped {
        return Ok(());
    }
    // It yielded again; close it before reporting, as contextlib does.
    let close = Python::attach(|py| {
        let coroutine = generator.bind(py).call_method0(intern!(py, "aclose"))?;
        py_bridge::schedule_task(py, event_loop, coroutine)
    });
    let closed = match close {
        Ok(future) => future.await.map(drop),
        Err(raised) => Err(raised),
    };
    Err(closed
        .err()
        .unwrap_or_else(|| didnt_stop(error, "athrow()")))
}

/// A sync route cannot await an async generator's teardown, so it is handed to the server's
/// event loop to finish there.
fn close_async_from_sync(
    py: Python<'_>,
    generator: &Bound<'_, PyAny>,
    error: Option<&PyErr>,
) -> PyResult<()> {
    let coroutine = match error {
        Some(error) => generator.call_method1(intern!(py, "athrow"), (thrown(py, error),))?,
        None => generator.call_method0(intern!(py, "aclose"))?,
    };
    let Some(event_loop) = current_server() else {
        drop(coroutine.call_method0(intern!(py, "close")));
        return Err(PyRuntimeError::new_err(
            "async generator dependency could not be finished: no running event loop",
        ));
    };
    RUN_COROUTINE_THREADSAFE
        .get(py)?
        .call1((coroutine, event_loop.locals().event_loop(py)))
        .map(drop)
}

/// The exception thrown into a generator, carrying its traceback.
fn thrown<'py>(py: Python<'py>, error: &PyErr) -> Bound<'py, PyBaseException> {
    error.clone_ref(py).into_value(py).into_bound(py)
}

#[cold]
fn didnt_stop(error: Option<&PyErr>, after: &str) -> PyErr {
    PyRuntimeError::new_err(match error {
        Some(_) => format!("generator didn't stop after {after}"),
        None => "generator didn't stop".to_owned(),
    })
}

/// `Ok(true)` when the generator finished, `Ok(false)` when it yielded again, and the error when
/// it raised something other than the exception that was thrown into it.
fn teardown_outcome<Done: PyTypeInfo>(
    py: Python<'_>,
    finished: PyResult<Py<PyAny>>,
    error: Option<&PyErr>,
) -> PyResult<bool> {
    match finished {
        Ok(_) => Ok(false),
        Err(raised) if raised.is_instance_of::<Done>(py) => Ok(true),
        Err(raised) if error.is_some_and(|error| raised.value(py).is(error.value(py))) => Ok(true),
        Err(raised) => Err(raised),
    }
}

#[cold]
fn log_teardown_error(py: Python<'_>, raised: &PyErr) {
    tracing::error!("Exception in generator dependency teardown: {raised}");
    raised.display(py);
}
