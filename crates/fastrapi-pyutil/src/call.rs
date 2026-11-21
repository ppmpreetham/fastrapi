use pyo3::IntoPyObjectExt;
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyFunction, PyString, PyTuple};
use smallvec::SmallVec;

/// The `CO_COROUTINE` flag of a code object. Python sets it for an `async def` function.
const CO_COROUTINE: u32 = 0x80;

/// Whether `code` is the code object of an `async def` function.
pub fn is_coroutine_code(code: &Bound<'_, PyAny>) -> PyResult<bool> {
    let flags: u32 = code.getattr(intern!(code.py(), "co_flags"))?.extract()?;
    Ok(flags & CO_COROUTINE != 0)
}

/// The name of an argument: a Python string that is always interned.
///
/// The only constructor interns the text, so two equal names are the same object. `CallArgs`
/// uses this to find a name by pointer alone. Make the names at startup, not for each request.
#[derive(Clone, Debug)]
pub struct ArgName(Py<PyString>);

impl ArgName {
    #[must_use]
    pub fn intern(py: Python<'_>, name: &str) -> Self {
        Self(PyString::intern(py, name).unbind())
    }

    #[inline]
    #[must_use]
    pub fn bind<'py>(&self, py: Python<'py>) -> &Bound<'py, PyString> {
        self.0.bind(py)
    }

    #[inline]
    #[must_use]
    pub fn clone_ref(&self, py: Python<'_>) -> Self {
        Self(self.0.clone_ref(py))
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

    fn position(&self, name: &ArgName) -> Option<usize> {
        self.entries
            .iter()
            .position(|(key, _)| key.0.as_ptr() == name.0.as_ptr())
    }

    pub fn set<'py, V>(&mut self, py: Python<'py>, name: &ArgName, value: V) -> PyResult<()>
    where
        V: IntoPyObject<'py>,
    {
        let value = value.into_bound_py_any(py)?.unbind();
        match self.position(name) {
            Some(index) => self.entries[index].1 = value,
            None => self.entries.push((name.clone_ref(py), value)),
        }
        Ok(())
    }

    #[must_use]
    pub fn get<'py>(&self, py: Python<'py>, name: &ArgName) -> Option<Bound<'py, PyAny>> {
        self.position(name)
            .map(|index| self.entries[index].1.bind(py).clone())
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
                .map(|name| self.position(name).map(|index| &self.entries[index].1))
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
