//! The cache of Python strings for JSON object keys.

use pyo3::Bound;
use pyo3::prelude::*;
use pyo3::types::PyString;
use std::cell::RefCell;

const KEY_CACHE_SLOTS: usize = 512;
const KEY_CACHE_MAX_LEN: usize = 64;

type KeySlot = Option<(Box<str>, Py<PyString>)>;

thread_local! {
    static KEY_CACHE: RefCell<Box<[KeySlot]>> =
        RefCell::new((0..KEY_CACHE_SLOTS).map(|_| None).collect());
}

fn key_slot(key: &str) -> usize {
    let hash = key.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    });
    (hash % KEY_CACHE_SLOTS as u64) as usize
}

#[must_use]
pub fn cached_key<'py>(py: Python<'py>, key: &str) -> Bound<'py, PyString> {
    if key.len() > KEY_CACHE_MAX_LEN {
        return PyString::new(py, key);
    }
    KEY_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        let slot = &mut cache[key_slot(key)];
        if let Some((cached, value)) = slot.as_ref()
            && **cached == *key
        {
            return value.bind(py).clone();
        }
        let value = PyString::new(py, key);
        *slot = Some((key.into(), value.clone().unbind()));
        value
    })
}
