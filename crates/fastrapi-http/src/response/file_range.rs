//! The `Range` header rules of Starlette's `FileResponse`.
//! It is a port of `_parse_range_header` and `_parse_ranges`, so the same header gives the same
//! ranges, the same 400 text, or the same 416.

use std::ops::Range;

/// Why a `Range` header gives no ranges.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RangeError {
    /// A 400 response with this plain text body.
    Malformed(&'static str),
    /// A 416 response.
    NotSatisfiable,
}

const MALFORMED: &str = "Malformed range header.";
const ONLY_BYTES: &str = "Only support bytes range";
const NO_RANGE: &str = "Range header: range must be requested";
const START_AFTER_END: &str = "Range header: start must be less than end";

/// Parses a decimal integer like Python's `int(text)`: an optional sign, then digits with
/// single underscores between them. A value too large for `i128` saturates.
fn py_int(text: &str) -> Option<i128> {
    let text = text.trim();
    let (negative, digits) = match text.as_bytes().first()? {
        b'-' => (true, &text[1..]),
        b'+' => (false, &text[1..]),
        _ => (false, text),
    };
    if digits.is_empty()
        || digits.starts_with('_')
        || digits.ends_with('_')
        || digits.contains("__")
    {
        return None;
    }
    digits
        .bytes()
        .filter(|&byte| byte != b'_')
        .try_fold(0_i128, |value, byte| {
            byte.is_ascii_digit().then(|| {
                value
                    .saturating_mul(10)
                    .saturating_add(i128::from(byte - b'0'))
            })
        })
        .map(|value| if negative { -value } else { value })
}

/// One `start-end` part as a half-open range, or `None` when Starlette ignores the part.
fn parse_part(part: &str, size: i128) -> Option<(i128, i128)> {
    let part = part.trim();
    if part.is_empty() || part == "-" {
        return None;
    }
    let (start, end) = part.split_once('-')?;
    let (start, end) = (start.trim(), end.trim());
    if start.is_empty() {
        return Some((size.saturating_sub(py_int(end)?).max(0), size));
    }
    let start = py_int(start)?;
    if end.is_empty() {
        return Some((start, size));
    }
    let end = py_int(end)?;
    Some((start, if end < size { end + 1 } else { size }))
}

/// Joins sorted ranges that overlap, like Starlette's merge step.
fn merge(mut ranges: Vec<(i128, i128)>) -> Vec<(i128, i128)> {
    ranges.sort_unstable();
    let mut merged: Vec<(i128, i128)> = Vec::with_capacity(ranges.len());
    for (start, end) in ranges {
        match merged.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => merged.push((start, end)),
        }
    }
    merged
}

/// The half-open byte ranges that a `Range` header asks for. An empty result means
/// "send the whole file", which Starlette does when there are more than `max_ranges` parts.
pub(crate) fn parse_range_header(
    value: &str,
    size: u64,
    max_ranges: usize,
) -> Result<Vec<Range<u64>>, RangeError> {
    let (units, ranges) = value
        .split_once('=')
        .ok_or(RangeError::Malformed(MALFORMED))?;
    if units.trim().to_lowercase() != "bytes" {
        return Err(RangeError::Malformed(ONLY_BYTES));
    }
    if ranges.matches(',').count() + 1 > max_ranges {
        return Ok(Vec::new());
    }
    let size = i128::from(size);
    let ranges: Vec<(i128, i128)> = ranges
        .split(',')
        .filter_map(|part| parse_part(part, size))
        .collect();
    if ranges.is_empty() {
        return Err(RangeError::Malformed(NO_RANGE));
    }
    if ranges.iter().any(|(start, _)| !(0..size).contains(start)) {
        return Err(RangeError::NotSatisfiable);
    }
    if ranges.iter().any(|(start, end)| start >= end) {
        return Err(RangeError::Malformed(START_AFTER_END));
    }
    let ranges = if ranges.len() == 1 {
        ranges
    } else {
        merge(ranges)
    };
    ranges
        .into_iter()
        .map(|(start, end)| {
            u64::try_from(start)
                .ok()
                .zip(u64::try_from(end).ok())
                .map(|(start, end)| start..end)
                .ok_or(RangeError::NotSatisfiable)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{RangeError, parse_range_header};

    fn parse(value: &str) -> Result<Vec<(u64, u64)>, RangeError> {
        parse_range_header(value, 104, 100)
            .map(|ranges| ranges.into_iter().map(|r| (r.start, r.end)).collect())
    }

    #[test]
    fn matches_starlette_ranges() {
        assert_eq!(parse("bytes=0-1"), Ok(vec![(0, 2)]));
        assert_eq!(parse("bytes = 0-1"), Ok(vec![(0, 2)]));
        assert_eq!(parse("BYTES=0-0"), Ok(vec![(0, 1)]));
        assert_eq!(parse("bytes=0-5,3-8"), Ok(vec![(0, 9)]));
        assert_eq!(parse("bytes=0-0,1-1"), Ok(vec![(0, 2)]));
        assert_eq!(parse("bytes=0-0,2-2"), Ok(vec![(0, 1), (2, 3)]));
        assert_eq!(parse("bytes=50-60,0-1"), Ok(vec![(0, 2), (50, 61)]));
        assert_eq!(parse("bytes=-5"), Ok(vec![(99, 104)]));
        assert_eq!(parse("bytes=100-"), Ok(vec![(100, 104)]));
        assert_eq!(parse("bytes=0-1000"), Ok(vec![(0, 104)]));
        assert_eq!(parse("bytes=0-1,x"), Ok(vec![(0, 2)]));
        assert_eq!(parse("bytes=1_0-12"), Ok(vec![(10, 13)]));
        assert_eq!(parse("bytes=+1-3"), Ok(vec![(1, 4)]));
    }

    #[test]
    fn matches_starlette_errors() {
        let malformed = |text| Err(RangeError::Malformed(text));
        assert_eq!(parse("garbage"), malformed("Malformed range header."));
        assert_eq!(parse("items=0-1"), malformed("Only support bytes range"));
        assert_eq!(
            parse("bytes="),
            malformed("Range header: range must be requested")
        );
        assert_eq!(
            parse("bytes=-"),
            malformed("Range header: range must be requested")
        );
        assert_eq!(
            parse("bytes=a-b"),
            malformed("Range header: range must be requested")
        );
        assert_eq!(
            parse("bytes=1__0-2"),
            malformed("Range header: range must be requested")
        );
        assert_eq!(
            parse("bytes=5-2"),
            malformed("Range header: start must be less than end")
        );
        assert_eq!(
            parse("bytes=0--1"),
            malformed("Range header: start must be less than end")
        );
        assert_eq!(parse("bytes=200-300"), Err(RangeError::NotSatisfiable));
        assert_eq!(parse("bytes=--3"), Err(RangeError::NotSatisfiable));
    }

    #[test]
    fn too_many_ranges_send_the_whole_file() {
        let header = format!("bytes=0-1{}", ",2-3".repeat(100));
        assert_eq!(parse(&header), Ok(Vec::new()));
        assert_eq!(parse_range_header("bytes=0-1,4-5", 104, 1), Ok(Vec::new()));
    }
}
