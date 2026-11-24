//! The limits of the Python helper crate.

/// The deepest nesting of containers that the walkers of user data follow:
/// `jsonable_encoder`, `write_py_json` and `py_any_to_json`. A deeper or a cyclic
/// value raises `RecursionError`, like Python's recursion limit (1000). The limit is
/// lower than Python's: a debug build of `jsonable_encoder` overflows a 1 MB thread
/// stack at about 840 levels, so 512 keeps a wide margin.
pub const MAX_JSON_DEPTH: usize = 512;

/// The deepest nesting that the plain JSON writer follows. A deeper value goes to the full writer.
pub const PLAIN_JSON_MAX_DEPTH: usize = 128;
