//! The fast conversion of raw text values into Python scalars, without a validator call.

use crate::params::{FastKind, ParsedParameter};
use pyo3::IntoPyObjectExt;
use pyo3::prelude::*;
use pyo3::types::{PyAny, PyBool, PyFloat, PyList, PyString};
use simd_json::{OwnedValue as Value, StaticNode};
use smallvec::SmallVec;

fn parse_bool(raw: &str) -> Option<bool> {
    const TRUE: [&str; 6] = ["1", "true", "t", "on", "yes", "y"];
    const FALSE: [&str; 6] = ["0", "false", "f", "off", "no", "n"];
    if TRUE.iter().any(|value| raw.eq_ignore_ascii_case(value)) {
        Some(true)
    } else {
        FALSE
            .iter()
            .any(|value| raw.eq_ignore_ascii_case(value))
            .then_some(false)
    }
}

fn fast_scalar<'py>(py: Python<'py>, kind: FastKind, raw: &str) -> Option<Bound<'py, PyAny>> {
    match kind {
        FastKind::Str => Some(PyString::new(py, raw).into_any()),
        FastKind::Int => raw.parse::<i64>().ok()?.into_bound_py_any(py).ok(),
        FastKind::Float => raw
            .parse::<f64>()
            .ok()
            .filter(|value| value.is_finite())
            .map(|value| PyFloat::new(py, value).into_any()),
        FastKind::Bool => parse_bool(raw).map(|value| PyBool::new(py, value).to_owned().into_any()),
    }
}

const EXACT_FLOAT: u64 = 1 << 53;

fn within_bounds(param: &ParsedParameter, value: f64) -> bool {
    let bounds = &param.constraints;
    bounds.gt.is_none_or(|limit| value > limit)
        && bounds.ge.is_none_or(|limit| value >= limit)
        && bounds.lt.is_none_or(|limit| value < limit)
        && bounds.le.is_none_or(|limit| value <= limit)
}

fn within_text(param: &ParsedParameter, value: &str) -> bool {
    let bounds = &param.constraints;
    let length =
        (bounds.min_length.is_some() || bounds.max_length.is_some()).then(|| value.chars().count());
    bounds.min_length.is_none_or(|min| length >= Some(min))
        && bounds.max_length.is_none_or(|max| length <= Some(max))
        && param
            .fast_pattern
            .as_ref()
            .is_none_or(|pattern| pattern.is_match(value))
}

fn fast_int<'py>(
    py: Python<'py>,
    param: &ParsedParameter,
    value: i64,
) -> Option<Bound<'py, PyAny>> {
    let bounded = param.constraints.gt.is_some()
        || param.constraints.ge.is_some()
        || param.constraints.lt.is_some()
        || param.constraints.le.is_some();
    #[expect(
        clippy::cast_precision_loss,
        reason = "guarded by the exact float range check"
    )]
    let allowed =
        !bounded || (value.unsigned_abs() < EXACT_FLOAT && within_bounds(param, value as f64));
    allowed.then(|| value.into_bound_py_any(py).ok()).flatten()
}

fn fast_float<'py>(
    py: Python<'py>,
    param: &ParsedParameter,
    value: f64,
) -> Option<Bound<'py, PyAny>> {
    (value.is_finite() && within_bounds(param, value)).then(|| PyFloat::new(py, value).into_any())
}

fn fast_text<'py>(
    py: Python<'py>,
    param: &ParsedParameter,
    value: &str,
) -> Option<Bound<'py, PyAny>> {
    within_text(param, value).then(|| PyString::new(py, value).into_any())
}

pub(super) fn fast_value<'py>(
    py: Python<'py>,
    param: &ParsedParameter,
    raw: &str,
) -> Option<Bound<'py, PyAny>> {
    let fast = match param.fast {
        Some(FastKind::Int) => raw
            .parse()
            .ok()
            .and_then(|value| fast_int(py, param, value)),
        Some(FastKind::Float) => raw
            .parse()
            .ok()
            .and_then(|value| fast_float(py, param, value)),
        Some(FastKind::Str) => fast_text(py, param, raw),
        Some(FastKind::Bool) => fast_scalar(py, FastKind::Bool, raw),
        None => None,
    };
    fast.or_else(|| param.kernel.as_ref()?.validate_str(py, raw))
}

pub(super) fn fast_values<'py, S: AsRef<str>>(
    py: Python<'py>,
    param: &ParsedParameter,
    values: &[S],
) -> Option<Bound<'py, PyAny>> {
    if values.is_empty() {
        return None;
    }
    param
        .fast_list
        .and_then(|kind| fast_list(py, kind, values))
        .or_else(|| param.kernel.as_ref()?.validate_strs(py, values))
}

pub(super) fn fast_json<'py>(
    py: Python<'py>,
    param: &ParsedParameter,
    value: &Value,
) -> Option<Bound<'py, PyAny>> {
    fast_json_scalar(py, param, value).or_else(|| param.kernel.as_ref()?.validate_json(py, value))
}

fn fast_json_scalar<'py>(
    py: Python<'py>,
    param: &ParsedParameter,
    value: &Value,
) -> Option<Bound<'py, PyAny>> {
    match (param.fast?, value) {
        (FastKind::Str, Value::String(text)) => fast_text(py, param, text),
        (FastKind::Int, Value::Static(StaticNode::I64(number))) => fast_int(py, param, *number),
        (FastKind::Int, Value::Static(StaticNode::U64(number))) => {
            fast_int(py, param, i64::try_from(*number).ok()?)
        }
        (FastKind::Float, Value::Static(StaticNode::F64(number))) => fast_float(py, param, *number),
        (FastKind::Bool, Value::Static(StaticNode::Bool(flag))) => {
            Some(PyBool::new(py, *flag).to_owned().into_any())
        }
        _ => None,
    }
}

fn fast_list<'py, S: AsRef<str>>(
    py: Python<'py>,
    kind: FastKind,
    values: &[S],
) -> Option<Bound<'py, PyAny>> {
    let items = values
        .iter()
        .map(|value| fast_scalar(py, kind, value.as_ref()))
        .collect::<Option<SmallVec<[Bound<'py, PyAny>; 4]>>>()?;
    PyList::new(py, items).ok().map(Bound::into_any)
}
