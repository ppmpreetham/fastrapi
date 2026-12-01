//! The Prometheus metrics support of fastrapi.
//! It contains the `Instrumentator` Python class, which adds the metrics page to an app.

use crate::engine::app::FastrAPI;
use pyo3::prelude::*;

#[pyclass(
    frozen,
    new = "from_fields",
    name = "Instrumentator",
    skip_from_py_object
)]
pub struct PyInstrumentator;

#[pymethods]
impl PyInstrumentator {
    #[pyo3(signature = (app))]
    fn instrument(slf: Py<Self>, app: Bound<'_, FastrAPI>) -> Py<Self> {
        drop(app);
        slf
    }

    #[pyo3(signature = (app, endpoint = "/metrics"))]
    fn expose(slf: Py<Self>, app: &Bound<'_, FastrAPI>, endpoint: &str) -> PyResult<Py<Self>> {
        app.borrow_mut().expose_metrics(endpoint)?;
        Ok(slf)
    }
}
