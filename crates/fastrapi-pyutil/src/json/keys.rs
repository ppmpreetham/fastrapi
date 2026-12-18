//! The cache of Python strings for JSON object keys.

use pyo3::Bound;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyString};
use std::cell::Cell;

const KEY_CACHE_SLOTS: usize = 512;
const KEY_CACHE_MAX_LEN: usize = 64;

type KeySlot = Option<(Box<str>, Py<PyString>)>;

thread_local! {
    static KEY_CACHE: Box<[Cell<KeySlot>]> = (0..KEY_CACHE_SLOTS).map(|_| Cell::default()).collect();
}

fn key_slot(key: &str) -> usize {
    let hash = key.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    });
    (hash % KEY_CACHE_SLOTS as u64) as usize
}

/// Sets the item `key` of `dict`, with the cached Python string of the key.
///
/// The slot is empty while the key is in use, so a nested call that needs the same slot makes
/// its own string and the other slots stay cached.
pub fn set_cached_item<'py>(
    dict: &Bound<'py, PyDict>,
    key: &str,
    value: impl IntoPyObject<'py>,
) -> PyResult<()> {
    if key.len() > KEY_CACHE_MAX_LEN {
        return dict.set_item(key, value);
    }
    KEY_CACHE.with(|cache| {
        let slot = &cache[key_slot(key)];
        let entry = slot
            .take()
            .filter(|(cached, _)| **cached == *key)
            .unwrap_or_else(|| (key.into(), PyString::new(dict.py(), key).unbind()));
        let stored = dict.set_item(&entry.1, value);
        slot.set(Some(entry));
        stored
    })
}
