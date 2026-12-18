use papaya::HashMap;
use pyo3::IntoPyObjectExt;
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyFunction, PyString, PyTuple};
use smallvec::SmallVec;
use std::ptr;
use std::sync::LazyLock;

/// The `CO_COROUTINE` flag of a code object. Python sets it for an `async def` function.
const CO_COROUTINE: u32 = 0x80;

/// Whether `code` is the code object of an `async def` function.
pub fn is_coroutine_code(code: &Bound<'_, PyAny>) -> PyResult<bool> {
    let flags: u32 = code.getattr(intern!(code.py(), "co_flags"))?.extract()?;
    Ok(flags & CO_COROUTINE != 0)
}

/// The name of an argument: a Python string that is always interned.
///
/// The only constructor keeps one string for each text, so two equal names are the same object.
/// `CallArgs` uses this to find a name by pointer alone. A name is never freed, so make the
/// names at startup, not for each request.
#[derive(Clone, Copy, Debug)]
pub struct ArgName(&'static Py<PyString>);

/// The names made so far, by the pointer of their interned string.
static ARG_NAMES: LazyLock<HashMap<usize, ArgName>> = LazyLock::new(HashMap::new);

impl PartialEq for ArgName {
    fn eq(&self, other: &Self) -> bool {
        ptr::eq(self.0, other.0)
    }
}

impl Eq for ArgName {}

impl ArgName {
    #[must_use]
    pub fn intern(py: Python<'_>, name: &str) -> Self {
        let name = PyString::intern(py, name);
        *ARG_NAMES
            .pin()
            .get_or_insert_with(name.as_ptr() as usize, || {
                Self(Box::leak(Box::new(name.unbind())))
            })
    }

    #[inline]
    #[must_use]
    pub fn bind(self, py: Python<'_>) -> &Bound<'_, PyString> {
        self.0.bind(py)
    }
}

#[derive(Debug)]
pub struct CallLayout {
    names: Box<[ArgName]>,
}

impl CallLayout {
    #[must_use]
    pub fn of(func: &Bound<'_, PyAny>) -> Option<Self> {
        let py = func.py();
        if !func.is_exact_instance_of::<PyFunction>() {
            return None;
        }
        let code = func.getattr(intern!(py, "__code__")).ok()?;
        let posonly: usize = code
            .getattr(intern!(py, "co_posonlyargcount"))
            .ok()?
            .extract()
            .ok()?;
        let argcount: usize = code
            .getattr(intern!(py, "co_argcount"))
            .ok()?
            .extract()
            .ok()?;
        if posonly != 0 || argcount == 0 {
            return None;
        }
        let varnames = code
            .getattr(intern!(py, "co_varnames"))
            .ok()?
            .cast_into::<PyTuple>()
            .ok()?;
        let names = varnames
            .iter()
            .take(argcount)
            .map(|name| {
                let name = name.cast_into::<PyString>().ok()?;
                name.to_str().ok().map(|name| ArgName::intern(py, name))
            })
            .collect::<Option<Box<[_]>>>()?;
        (names.len() == argcount).then_some(Self { names })
    }
}

/// The keyword arguments of one call, in the order they were set.
///
/// Every name is an `ArgName`, as `CallLayout` names are: equal names are the same object, so a
/// name is found by pointer alone.
#[derive(Default)]
pub struct CallArgs {
    entries: SmallVec<[(ArgName, Py<PyAny>); 8]>,
}

impl CallArgs {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn position(&self, name: ArgName) -> Option<usize> {
        self.entries.iter().position(|(key, _)| *key == name)
    }

    pub fn set<'py, V>(&mut self, py: Python<'py>, name: ArgName, value: V) -> PyResult<()>
    where
        V: IntoPyObject<'py>,
    {
        let value = value.into_bound_py_any(py)?.unbind();
        match self.position(name) {
            Some(index) => self.entries[index].1 = value,
            None => self.entries.push((name, value)),
        }
        Ok(())
    }

    #[must_use]
    pub fn get(&self, name: ArgName) -> Option<&Py<PyAny>> {
        self.position(name).map(|index| &self.entries[index].1)
    }

    pub fn to_dict<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let dict = PyDict::new(py);
        for (name, value) in &self.entries {
            dict.set_item(name.bind(py), value.bind(py))?;
        }
        Ok(dict)
    }

    pub fn call<'py>(
        &self,
        func: &Bound<'py, PyAny>,
        layout: Option<&CallLayout>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = func.py();
        if self.entries.is_empty() {
            return func.call0();
        }
        if let Some(layout) = layout
            && let Some(names) = layout.names.get(..self.entries.len())
        {
            let ordered = names
                .iter()
                .map(|&name| self.position(name).map(|index| &self.entries[index].1))
                .collect::<Option<SmallVec<[&Py<PyAny>; 8]>>>();
            if let Some(ordered) = ordered {
                return match ordered.as_slice() {
                    [a] => func.call1((*a,)),
                    [a, b] => func.call1((*a, *b)),
                    [a, b, c] => func.call1((*a, *b, *c)),
                    [a, b, c, d] => func.call1((*a, *b, *c, *d)),
                    _ => func.call1(PyTuple::new(py, ordered)?),
                };
            }
        }
        func.call((), Some(&self.to_dict(py)?))
    }
}
