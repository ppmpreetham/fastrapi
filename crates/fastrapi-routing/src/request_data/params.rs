//! The values of the path, query, header and cookie parameters.

use super::errors::{Errors, Loc};
use super::fast::{fast_value, fast_values};
use crate::params::{EmptyDefault, ModelKey, ModelPresence, ParamModel, ParsedParameter};
use crate::security::PySecurityScopes;
use fastrapi_core::params::ParameterSource;
use fastrapi_http::request::input::{RequestInput, header_text};
use percent_encoding::percent_decode_str;
use pyo3::prelude::*;
use pyo3::types::{PyAny, PyDict, PyList, PySet, PyString};
use smallvec::SmallVec;
use std::borrow::Cow;

pub(super) fn choose<T>(
    param: &ParsedParameter,
    lookup: impl Fn(&str) -> Option<T>,
) -> (Option<T>, Loc<'_>) {
    let Some(choices) = &param.alias_choices else {
        return (lookup(&param.external_name), Loc::Field(param));
    };
    choices
        .iter()
        .find_map(|(name, alias)| {
            lookup(name).map(|found| (Some(found), Loc::Alias(&param.source, alias)))
        })
        .unwrap_or((None, Loc::Field(param)))
}

fn default_value<'py>(py: Python<'py>, param: &ParsedParameter) -> PyResult<Bound<'py, PyAny>> {
    match param.empty_default {
        Some(EmptyDefault::List) => return Ok(PyList::empty(py).into_any()),
        Some(EmptyDefault::Dict) => return Ok(PyDict::new(py).into_any()),
        Some(EmptyDefault::Set) => return Ok(PySet::empty(py)?.into_any()),
        None => {}
    }
    match (&param.make_default, &param.default_value) {
        (Some(make), _) => make.bind(py).call0(),
        (None, Some(value)) => Ok(value.bind(py).clone()),
        (None, None) => Ok(py.None().into_bound(py)),
    }
}

pub(super) fn resolve<'py>(
    py: Python<'py>,
    param: &ParsedParameter,
    raw: Option<Bound<'py, PyAny>>,
    loc: Loc<'_>,
    errors: &mut Errors<'py>,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    let Some(raw) = raw else {
        if param.required {
            errors.missing(loc);
            return Ok(None);
        }
        return match default_value(py, param) {
            Ok(value) => Ok(Some(value)),
            Err(err) => errors.rejected(err, loc).map(|()| None),
        };
    };
    match param.validate.bind(py).call1((raw,)) {
        Ok(value) => Ok(Some(value)),
        Err(err) => errors.rejected(err, loc).map(|()| None),
    }
}

fn unquote_cookie(value: &str) -> Cow<'_, str> {
    let Some(inner) = value
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
    else {
        return Cow::Borrowed(value);
    };
    if !inner.contains('\\') {
        return Cow::Borrowed(inner);
    }
    let bytes = inner.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while let Some(&byte) = bytes.get(index) {
        let Some(&next) = bytes.get(index + 1).filter(|_| byte == b'\\') else {
            decoded.push(byte);
            index += 1;
            continue;
        };
        let octal = bytes
            .get(index + 1..index + 4)
            .filter(|digits| digits.iter().all(|digit| (b'0'..=b'7').contains(digit)));
        if let Some(digits) = octal {
            decoded.push(digits.iter().fold(0u8, |acc, digit| {
                acc.wrapping_mul(8).wrapping_add(digit - b'0')
            }));
            index += 4;
        } else {
            decoded.push(next);
            index += 2;
        }
    }
    Cow::Owned(String::from_utf8_lossy(&decoded).into_owned())
}

fn source_value<'a>(
    source: &ParameterSource,
    key: &str,
    input: &'a RequestInput<'_>,
) -> Option<Cow<'a, str>> {
    match source {
        ParameterSource::Path => input
            .get_path_param(key)
            .map(|value| percent_decode_str(value).decode_utf8_lossy()),
        ParameterSource::Query => input.get_query_param(key).map(Cow::Borrowed),
        ParameterSource::Header => input.get_header(key),
        ParameterSource::Cookie => input.get_cookie(key).map(unquote_cookie),
        ParameterSource::Body
        | ParameterSource::BackgroundTasks
        | ParameterSource::SecurityScopes => None,
    }
}

fn source_values<'a>(
    source: &ParameterSource,
    key: &str,
    input: &'a RequestInput<'_>,
) -> SmallVec<[Cow<'a, str>; 4]> {
    match source {
        ParameterSource::Query => input
            .get_all_query_params()
            .iter()
            .filter(|(name, _)| name == key)
            .map(|(_, value)| Cow::Borrowed(&**value))
            .collect(),
        ParameterSource::Header => input.get_header_values(key),
        _ => source_value(source, key, input).into_iter().collect(),
    }
}

fn param_value<'a>(param: &ParsedParameter, input: &'a RequestInput<'_>) -> Option<Cow<'a, str>> {
    match &param.header_name {
        Some(name) => input.get_header_by_name(name),
        None => source_value(&param.source, &param.external_name, input),
    }
}

fn string_list<S: AsRef<str>>(
    py: Python<'_>,
    values: impl ExactSizeIterator<Item = S>,
) -> PyResult<Option<Bound<'_, PyAny>>> {
    if values.len() == 0 {
        return Ok(None);
    }
    PyList::new(py, values.map(|value| PyString::new(py, value.as_ref())))
        .map(|list| Some(list.into_any()))
}

fn add_received(dict: &Bound<'_, PyDict>, key: &str, value: &str, multi: bool) -> PyResult<()> {
    let py = dict.py();
    let value = PyString::new(py, value).into_any();
    match dict.get_item(key)? {
        Some(existing) if multi => match existing.cast::<PyList>() {
            Ok(list) => list.append(value),
            Err(_) => dict.set_item(key, PyList::new(py, [existing, value])?),
        },
        _ => dict.set_item(key, value),
    }
}

pub(super) fn model_dict<'py>(
    py: Python<'py>,
    keys: &[ModelKey],
    dict: &Bound<'py, PyDict>,
    value: impl Fn(&ModelKey) -> PyResult<Option<Bound<'py, PyAny>>>,
) -> PyResult<bool> {
    let mut found_any = false;
    for key in keys {
        if let Some(found) = value(key)? {
            dict.set_item(key.alias.bind(py), found)?;
            found_any = true;
        }
    }
    Ok(found_any)
}

pub(super) fn is_model_key(py: Python<'_>, keys: &[ModelKey], name: &str) -> bool {
    keys.iter().any(|key| {
        key.lookup == name || key.alias.bind(py).to_str().is_ok_and(|alias| alias == name)
    })
}

fn model_param<'py>(
    py: Python<'py>,
    param: &ParsedParameter,
    model: &ParamModel,
    input: &RequestInput<'_>,
    errors: &mut Errors<'py>,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    let source = &param.source;
    let keys = &model.keys;
    let dict = PyDict::new(py);
    let found_own = model_dict(py, keys, &dict, |key| {
        if key.sequence {
            string_list(py, source_values(source, &key.lookup, input).iter())
        } else {
            Ok(source_value(source, &key.lookup, input)
                .map(|value| PyString::new(py, &value).into_any()))
        }
    })?;
    match source {
        ParameterSource::Query => {
            for (name, value) in input.get_all_query_params() {
                if !is_model_key(py, keys, name) {
                    add_received(&dict, name, value, true)?;
                }
            }
        }
        ParameterSource::Header => {
            for (name, value) in input.headers {
                if !is_model_key(py, keys, name.as_str()) {
                    add_received(&dict, name.as_str(), &header_text(value), true)?;
                }
            }
        }
        ParameterSource::Cookie => {
            for (name, value) in input.get_all_cookies() {
                if !is_model_key(py, keys, name) {
                    add_received(&dict, name, &unquote_cookie(value), false)?;
                }
            }
        }
        _ => {}
    }
    let present = match model.presence {
        None => true,
        Some(ModelPresence::OwnKeys) => found_own,
        Some(ModelPresence::AnyKey) => !dict.is_empty(),
    };
    if !present {
        return resolve(py, param, None, Loc::Source(source), errors);
    }
    match param.validate.bind(py).call1((dict,)) {
        Ok(value) => Ok(Some(value)),
        Err(err) => errors
            .rejected_renamed(err, Loc::Source(source), param.loc_renames.as_ref())
            .map(|()| None),
    }
}

pub fn request_param_value<'py>(
    py: Python<'py>,
    param: &ParsedParameter,
    input: &RequestInput<'_>,
    errors: &mut Errors<'py>,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    match param.source {
        ParameterSource::BackgroundTasks => {
            return Ok(Some(input.background_tasks(py)?.into_bound(py).into_any()));
        }
        ParameterSource::SecurityScopes => {
            return Ok(Some(
                Bound::new(py, PySecurityScopes::new(None))?.into_any(),
            ));
        }
        _ => {}
    }
    if let Some(model) = &param.model {
        return model_param(py, param, model, input, errors);
    }
    if param.alias_choices.is_some() {
        return choice_param(py, param, input, errors);
    }
    let raw = if param.is_list {
        let values = source_values(&param.source, &param.external_name, input);
        if let Some(converted) = fast_values(py, param, &values) {
            return Ok(Some(converted));
        }
        string_list(py, values.iter())?
    } else {
        let value = param_value(param, input);
        if let Some(converted) = value
            .as_deref()
            .and_then(|text| fast_value(py, param, text))
        {
            return Ok(Some(converted));
        }
        value.map(|text| PyString::new(py, &text).into_any())
    };
    resolve(py, param, raw, Loc::Field(param), errors)
}

fn choice_param<'py>(
    py: Python<'py>,
    param: &ParsedParameter,
    input: &RequestInput<'_>,
    errors: &mut Errors<'py>,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    let (values, loc) = choose(param, |name| {
        let values = if param.is_list {
            source_values(&param.source, name, input)
        } else {
            source_value(&param.source, name, input)
                .into_iter()
                .collect()
        };
        Some(values).filter(|values| !values.is_empty())
    });
    let raw = match values {
        Some(values) if param.is_list => string_list(py, values.iter())?,
        Some(values) => values
            .last()
            .map(|value| PyString::new(py, value).into_any()),
        None => None,
    };
    resolve(py, param, raw, loc, errors)
}
