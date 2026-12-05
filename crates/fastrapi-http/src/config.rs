//! The fixed limits of the HTTP layer.

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC};

/// The default `FileResponse.chunk_size`, like Starlette's `64 * 1024`.
pub(crate) const FILE_CHUNK_SIZE: usize = 64 * 1024;

/// The default `FileResponse.max_ranges`, like Starlette's.
pub(crate) const FILE_MAX_RANGES: usize = 100;

/// The name of the `fastrapi.exceptions` module, which its classes report as `__module__`.
pub(crate) const EXCEPTIONS_MODULE: &str = "fastrapi.exceptions";

/// The bytes that `RedirectResponse` encodes in its `location` header: all but the ones that
/// Starlette's `quote(url, safe=":/%#?=@[]!$&'()*+,;")` keeps.
pub(crate) const LOCATION_ENCODE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'_')
    .remove(b'.')
    .remove(b'-')
    .remove(b'~')
    .remove(b':')
    .remove(b'/')
    .remove(b'%')
    .remove(b'#')
    .remove(b'?')
    .remove(b'=')
    .remove(b'@')
    .remove(b'[')
    .remove(b']')
    .remove(b'!')
    .remove(b'$')
    .remove(b'&')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')')
    .remove(b'*')
    .remove(b'+')
    .remove(b',')
    .remove(b';');
