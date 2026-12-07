//! Lazy handles to Python modules and attributes.
//! A handle imports its target one time, on first use, and keeps the result.
//! The `cached_py_import!` macro declares these handles as statics.

use pyo3::Bound;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::PyModule;

pub struct LazyPyModule {
    module_name: &'static str,
    cell: PyOnceLock<Py<PyModule>>,
}

impl LazyPyModule {
    #[must_use]
    pub const fn new(module_name: &'static str) -> Self {
        Self {
            module_name,
            cell: PyOnceLock::new(),
        }
    }

    #[inline]
    pub fn get<'a, 'py>(&'a self, py: Python<'py>) -> PyResult<&'a Bound<'py, PyModule>> {
        let module_ref = self
            .cell
            .get_or_try_init(py, || py.import(self.module_name).map(Bound::unbind))?;
        Ok(module_ref.bind(py))
    }
}

pub struct LazyPyAttr {
    module_name: &'static str,
    attr_name: &'static str,
    cell: PyOnceLock<Py<PyAny>>,
}

impl LazyPyAttr {
    #[must_use]
    pub const fn new(module_name: &'static str, attr_name: &'static str) -> Self {
        Self {
            module_name,
            attr_name,
            cell: PyOnceLock::new(),
        }
    }

    #[inline]
    pub fn get<'a, 'py>(&'a self, py: Python<'py>) -> PyResult<&'a Bound<'py, PyAny>> {
        self.cell.import(py, self.module_name, self.attr_name)
    }

    #[inline]
    pub fn is_instance(&self, py: Python<'_>, value: &Bound<'_, PyAny>) -> bool {
        self.get(py)
            .and_then(|cls| value.is_instance(cls))
            .unwrap_or(false)
    }

    #[inline]
    pub fn is(&self, py: Python<'_>, value: &Bound<'_, PyAny>) -> bool {
        self.get(py).is_ok_and(|target| value.is(target))
    }

    /// Whether `value` is the attribute, without importing a module that is not loaded yet:
    /// an object can only come from an imported module, so an unloaded module means no.
    /// This keeps optional dependencies of the module (such as `itsdangerous`) optional.
    pub fn is_if_loaded(&self, py: Python<'_>, value: &Bound<'_, PyAny>) -> PyResult<bool> {
        if self.cell.get(py).is_none()
            && !py
                .import("sys")?
                .getattr("modules")?
                .contains(self.module_name)?
        {
            return Ok(false);
        }
        Ok(value.is(self.get(py)?))
    }
}

pub struct LazyPyNestedAttr {
    module_name: &'static str,
    parent_attr: &'static str,
    child_attr: &'static str,
    cell: PyOnceLock<Py<PyAny>>,
}

impl LazyPyNestedAttr {
    #[must_use]
    pub const fn new(
        module_name: &'static str,
        parent_attr: &'static str,
        child_attr: &'static str,
    ) -> Self {
        Self {
            module_name,
            parent_attr,
            child_attr,
            cell: PyOnceLock::new(),
        }
    }

    #[inline]
    pub fn get<'a, 'py>(&'a self, py: Python<'py>) -> PyResult<&'a Bound<'py, PyAny>> {
        let attr_ref = self.cell.get_or_try_init(py, || {
            let module = py.import(self.module_name)?;
            let parent = module.getattr(self.parent_attr)?;
            parent.getattr(self.child_attr).map(Bound::unbind)
        })?;
        Ok(attr_ref.bind(py))
    }

    #[inline]
    pub fn is(&self, py: Python<'_>, value: &Bound<'_, PyAny>) -> bool {
        self.get(py).is_ok_and(|target| value.is(target))
    }
}

#[macro_export]
macro_rules! cached_py_import {
    ($vis:vis $name:ident, $module:literal) => {
        $vis static $name: $crate::lazy::LazyPyModule = $crate::lazy::LazyPyModule::new($module);
    };
    ($vis:vis $name:ident, $module:literal, $attr:literal) => {
        $vis static $name: $crate::lazy::LazyPyAttr = $crate::lazy::LazyPyAttr::new($module, $attr);
    };
    ($vis:vis $name:ident, $module:literal, $parent:literal, $child:literal) => {
        $vis static $name: $crate::lazy::LazyPyNestedAttr =
            $crate::lazy::LazyPyNestedAttr::new($module, $parent, $child);
    };
}
