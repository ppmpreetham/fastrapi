//! The settings that `__init__` gives to a security class.
//! `__new__` makes an object without settings, so a Python subclass can call `super().__init__(...)`
//! with its own arguments, as it does in FastAPI.

use pyo3::exceptions::{PyAttributeError, PyTypeError};
use pyo3::prelude::*;
use std::sync::OnceLock;

/// The settings of one security object. `__init__` sets them one time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings<T>(OnceLock<T>);

impl<T> Default for Settings<T> {
    fn default() -> Self {
        Self(OnceLock::new())
    }
}

impl<T> Settings<T> {
    /// Returns the settings, or `None` when `__init__` did not run.
    pub(crate) fn get(&self) -> Option<&T> {
        self.0.get()
    }

    /// Returns the settings, or the `AttributeError` that FastAPI gives when `__init__` did not run.
    pub(crate) fn read(&self, owner: &Bound<'_, PyAny>, attribute: &str) -> PyResult<&T> {
        let Some(settings) = self.0.get() else {
            let class = owner.get_type().name()?;
            return Err(PyAttributeError::new_err(format!(
                "'{class}' object has no attribute '{attribute}'"
            )));
        };
        Ok(settings)
    }

    /// Stores the settings that `__init__` makes.
    pub(crate) fn init(&self, owner: &Bound<'_, PyAny>, settings: T) -> PyResult<()> {
        if self.0.set(settings).is_ok() {
            return Ok(());
        }
        let class = owner.get_type().name()?;
        Err(PyTypeError::new_err(format!(
            "'{class}' object is already initialized"
        )))
    }
}
