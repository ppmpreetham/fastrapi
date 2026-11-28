//! The fixed limits of the HTTP layer.

/// The default `FileResponse.chunk_size`, like Starlette's `64 * 1024`.
pub(crate) const FILE_CHUNK_SIZE: usize = 64 * 1024;

/// The default `FileResponse.max_ranges`, like Starlette's.
pub(crate) const FILE_MAX_RANGES: usize = 100;

/// The name of the `fastrapi.exceptions` module, which its classes report as `__module__`.
pub(crate) const EXCEPTIONS_MODULE: &str = "fastrapi.exceptions";
