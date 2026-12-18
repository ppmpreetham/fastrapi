//! This module contains `FormData`, a class that is compatible with starlette.
//! `FormData` is an immutable multidict of text fields and `UploadFile` objects.
//! It keeps duplicate keys in the order of insertion.

use pyo3::prelude::*;
use pyo3::types::{PyAny, PyDict, PyList, PyTuple};

use super::upload_file::PyUploadFile;
use fastrapi_runtime::py_bridge;
use pyo3::Bound;
use pyo3::class::basic::CompareOp;
use pyo3::exceptions::PyKeyError;

/// An immutable multidict, containing both file uploads and text input.
#[pyclass(frozen, name = "FormData", module = "fastrapi.datastructures", get_all)]
pub struct PyFormData {
    /// The key-value pairs in the order of insertion, with duplicates.
    items: Vec<(String, Py<PyAny>)>,
    /// A view that keeps only the last value for each key, as the starlette `_dict` does.
    dict: Py<PyDict>,
}

impl PyFormData {
    /// A form of the `(key, value)` pairs, in this order.
    pub fn from_pairs(py: Python<'_>, items: Vec<(String, Py<PyAny>)>) -> PyResult<Self> {
        let dict = PyDict::new(py);
        for (key, value) in &items {
            dict.set_item(key, value)?;
        }
        Ok(Self {
            items,
            dict: dict.unbind(),
        })
    }

    fn is_upload(value: &Bound<'_, PyAny>) -> bool {
        value.cast::<PyUploadFile>().is_ok()
    }
}

#[pymethods]
impl PyFormData {
    #[new]
    #[pyo3(signature = (*args, **kwargs))]
    fn py_new(
        py: Python<'_>,
        args: &Bound<'_, PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let mut items: Vec<(String, Py<PyAny>)> = Vec::new();
        for arg in args.iter() {
            append_from(&mut items, py, &arg)?;
        }
        if let Some(kwargs) = kwargs {
            for (key, value) in kwargs.iter() {
                items.push((key.extract()?, value.unbind()));
            }
        }
        Self::from_pairs(py, items)
    }

    fn getlist<'py>(&self, py: Python<'py>, key: &str) -> PyResult<Bound<'py, PyList>> {
        PyList::new(
            py,
            self.items
                .iter()
                .filter(|(item_key, _)| item_key == key)
                .map(|(_, value)| value),
        )
    }

    fn multi_items<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let pairs: Vec<Bound<'py, PyTuple>> = self
            .items
            .iter()
            .map(|(key, value)| {
                let value = value.bind(py);
                PyTuple::new(
                    py,
                    [key.as_str().into_pyobject(py)?.as_any(), value.as_any()],
                )
            })
            .collect::<PyResult<_>>()?;
        PyList::new(py, pairs)
    }

    /// D.keys() -> a set-like object providing a view on D's keys
    fn keys<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.dict.bind(py).call_method0(pyo3::intern!(py, "keys"))
    }

    /// D.values() -> an object providing a view on D's values
    fn values<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.dict.bind(py).call_method0(pyo3::intern!(py, "values"))
    }

    /// D.items() -> a set-like object providing a view on D's items
    fn items<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.dict.bind(py).call_method0(pyo3::intern!(py, "items"))
    }

    fn __getitem__<'py>(&self, py: Python<'py>, key: &str) -> PyResult<Bound<'py, PyAny>> {
        let value = self
            .dict
            .bind(py)
            .get_item(key)?
            .ok_or_else(|| PyKeyError::new_err(key.to_string()))?;
        Ok(value)
    }

    #[pyo3(signature = (key, default=None))]
    fn get<'py>(
        &self,
        py: Python<'py>,
        key: &str,
        default: Option<Bound<'py, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        Ok(self
            .dict
            .bind(py)
            .get_item(key)?
            .map(Bound::unbind)
            .or_else(|| default.map(Bound::unbind))
            .unwrap_or_else(|| py.None()))
    }

    fn __contains__(&self, key: &str) -> bool {
        self.items.iter().any(|(item_key, _)| item_key == key)
    }

    fn __iter__<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        slf.getattr(pyo3::intern!(slf.py(), "keys"))?.call0()
    }

    const fn __len__(&self) -> usize {
        self.items.len()
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        Ok(format!("FormData({})", self.multi_items(py)?.repr()?))
    }

    fn __richcmp__(
        &self,
        py: Python<'_>,
        other: &Bound<'_, PyAny>,
        op: CompareOp,
    ) -> PyResult<bool> {
        let eq = match other.cast::<Self>() {
            Ok(other) => self.sorted_eq(py, other.get())?,
            Err(_) => false,
        };
        Ok(match op {
            CompareOp::Eq => eq,
            CompareOp::Ne => !eq,
            _ => false,
        })
    }

    fn close(slf: Py<Self>, py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
        py_bridge::future_into_py(py, async move {
            Python::attach(|py| {
                slf.get()
                    .items
                    .iter()
                    .map(|(_, value)| value.bind(py))
                    .filter(|value| Self::is_upload(value))
                    .try_for_each(|upload| {
                        upload.call_method0(pyo3::intern!(py, "close")).map(drop)
                    })
            })
        })
    }
}

impl PyFormData {
    /// Compares two forms after it sorts their pairs.
    /// starlette compares `sorted(self._list)`. This method sorts by key and value `repr`.
    /// This order is always the same, and it does not raise an error for mixed value types.
    fn sorted_eq(&self, py: Python<'_>, other: &Self) -> PyResult<bool> {
        fn sorted_keys<'a>(
            form: &'a PyFormData,
            py: Python<'_>,
        ) -> PyResult<Vec<(&'a str, String)>> {
            let mut reprs: Vec<(&str, String)> = form
                .items
                .iter()
                .map(|(key, value)| Ok((key.as_str(), value.bind(py).repr()?.to_string())))
                .collect::<PyResult<_>>()?;
            reprs.sort();
            Ok(reprs)
        }
        Ok(sorted_keys(self, py)? == sorted_keys(other, py)?)
    }
}

fn append_from(
    items: &mut Vec<(String, Py<PyAny>)>,
    py: Python<'_>,
    value: &Bound<'_, PyAny>,
) -> PyResult<()> {
    if let Ok(existing) = value.cast::<PyFormData>() {
        let copied = existing.get().items.iter();
        items.extend(copied.map(|(key, item)| (key.clone(), item.clone())));
        return Ok(());
    }
    if let Ok(mapping) = value.cast::<PyDict>() {
        for (key, item) in mapping.iter() {
            items.push((key.extract()?, item.unbind()));
        }
        return Ok(());
    }
    let pairs = value
        .call_method0(pyo3::intern!(py, "multi_items"))
        .or_else(|_| value.call_method0(pyo3::intern!(py, "items")));
    for pair in pairs.as_ref().unwrap_or(value).try_iter()? {
        let pair = pair?;
        let key: String = pair.get_item(0)?.extract()?;
        items.push((key, pair.get_item(1)?.unbind()));
    }
    Ok(())
}
