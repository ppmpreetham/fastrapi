//! The decoding of request bytes into text, as Starlette decodes them.

use std::borrow::Cow;
use std::str::from_utf8;

/// The bytes as latin-1 text: each byte is one character.
#[must_use]
pub(crate) fn latin1(bytes: &[u8]) -> String {
    bytes.iter().copied().map(char::from).collect()
}

/// The bytes as UTF-8 text, or as latin-1 text when they are not UTF-8, like Starlette's `_user_safe_decode`.
/// Only bytes that are not UTF-8 allocate.
#[must_use]
pub fn utf8_or_latin1(bytes: &[u8]) -> Cow<'_, str> {
    from_utf8(bytes).map_or_else(|_| Cow::Owned(latin1(bytes)), Cow::Borrowed)
}

/// The bytes of a URL-encoded form as Starlette reads them: each raw byte is a latin-1 character,
/// and only the percent escapes are UTF-8. Only a body that is not plain ASCII allocates.
#[must_use]
pub fn urlencoded_bytes(raw: &[u8]) -> Cow<'_, [u8]> {
    if raw.is_ascii() {
        Cow::Borrowed(raw)
    } else {
        Cow::Owned(latin1(raw).into_bytes())
    }
}
