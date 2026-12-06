//! The values of the form parameters.

use super::errors::{Errors, Loc};
use super::fast::{fast_value, fast_values};
use super::params::{choose, is_model_key, model_dict, resolve};
use crate::params::{ModelPresence, ParamModel, ParsedParameter};
use ahash::AHashMap;
use fastrapi_core::body::{BodyField, BodyPayload, FormText};
use fastrapi_http::form::data::PyFormData;
use fastrapi_http::form::parse::read_form_data;
use fastrapi_http::form::upload_file::PyUploadFile;
use fastrapi_pyutil::call::CallArgs;
use pyo3::prelude::*;
use pyo3::types::{PyAny, PyBytes, PyDict, PyList, PyString};
use smallvec::SmallVec;

type FormFields = AHashMap<FormText, SmallVec<[BodyField; 2]>>;

fn form_field_to_py<'py>(
    py: Python<'py>,
    field: &BodyField,
    read_bytes: bool,
) -> PyResult<Bound<'py, PyAny>> {
    match field {
        BodyField::Text(raw) => Ok(PyString::new(py, raw).into_any()),
        BodyField::File(file) if read_bytes => Ok(PyBytes::new(py, &file.content).into_any()),
        BodyField::File(file) => PyUploadFile::from_bytes(
            py,
            file.filename.clone(),
            file.content_type.clone(),
            file.headers.clone(),
            file.content.clone(),
        )
        .into_python(py),
    }
}

fn form_values<'py>(
    py: Python<'py>,
    values: &[BodyField],
    sequence: bool,
    read_bytes: bool,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    if !sequence {
        return values
            .last()
            .map(|value| form_field_to_py(py, value, read_bytes))
            .transpose();
    }
    let items = values
        .iter()
        .filter(|value| !is_empty_file(value))
        .map(|value| form_field_to_py(py, value, read_bytes))
        .collect::<PyResult<SmallVec<[Bound<'py, PyAny>; 4]>>>()?;
    if items.is_empty() {
        return Ok(None);
    }
    PyList::new(py, items).map(|list| Some(list.into_any()))
}

fn form_param_value<'py>(
    py: Python<'py>,
    param: &ParsedParameter,
    values: Option<&[BodyField]>,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    let Some(values) = values else {
        return Ok(None);
    };
    if !param.is_list && param.is_form && is_blank(values) {
        return Ok(None);
    }
    form_values(py, values, param.is_list, param.read_bytes)
}

/// Whether the last value is an empty text or file input, which FastAPI reads as missing.
fn is_blank(values: &[BodyField]) -> bool {
    values.last().is_some_and(|value| {
        matches!(value, BodyField::Text(text) if text.is_empty()) || is_empty_file(value)
    })
}

/// The file input that a browser sends when no file is picked, as FastAPI's `_is_empty_file_input`.
fn is_empty_file(value: &BodyField) -> bool {
    matches!(value, BodyField::File(file) if file.filename.as_deref() == Some("") && file.content.is_empty())
}

fn form_dict<'py>(
    py: Python<'py>,
    fields: Option<&FormFields>,
    skip: impl Fn(&str) -> bool,
    dict: &Bound<'py, PyDict>,
) -> PyResult<()> {
    for (name, values) in fields.into_iter().flatten() {
        if !skip(name) {
            dict.set_item(
                name.as_str(),
                form_values(py, values, values.len() > 1, false)?,
            )?;
        }
    }
    Ok(())
}

/// The form as the `FormData` multidict that FastAPI gives in a validation error.
/// The body is parsed again to keep the request order of the fields; the field table is the fallback.
pub(super) fn form_data<'py>(
    py: Python<'py>,
    payload: Option<&BodyPayload>,
    content_type: &str,
) -> PyResult<Bound<'py, PyAny>> {
    if let Some(payload) = payload
        && let Some(form) = read_form_data(py, content_type, payload.raw().clone())?
    {
        return Ok(form.into_bound(py));
    }
    let pairs = form_fields(payload)
        .into_iter()
        .flatten()
        .flat_map(|(name, values)| values.iter().map(move |value| (name, value)))
        .map(|(name, value)| {
            Ok((
                name.to_string(),
                form_field_to_py(py, value, false)?.unbind(),
            ))
        })
        .collect::<PyResult<Vec<_>>>()?;
    Ok(Bound::new(py, PyFormData::from_pairs(py, pairs)?)?.into_any())
}

fn form_model<'py>(
    py: Python<'py>,
    model: &ParamModel,
    fields: Option<&FormFields>,
) -> PyResult<Bound<'py, PyAny>> {
    let dict = PyDict::new(py);
    if model.union {
        form_dict(py, fields, |_| false, &dict)?;
        return Ok(dict.into_any());
    }
    let keys = &model.keys;
    if let Some(fields) = fields {
        model_dict(py, keys, &dict, |key| {
            match fields.get(key.lookup.as_str()) {
                Some(values) if key.sequence || !is_blank(values) => {
                    form_values(py, values, key.sequence, false)
                }
                _ => Ok(None),
            }
        })?;
    }
    form_dict(
        py,
        fields,
        |name| is_model_key(py, keys, name, <str as PartialEq>::eq),
        &dict,
    )?;
    Ok(dict.into_any())
}

fn form_fast<'py>(
    py: Python<'py>,
    param: &ParsedParameter,
    values: &[BodyField],
) -> Option<Bound<'py, PyAny>> {
    if param.is_list {
        let texts = values
            .iter()
            .map(|value| match value {
                BodyField::Text(text) => Some(text.as_str()),
                BodyField::File(_) => None,
            })
            .collect::<Option<SmallVec<[&str; 4]>>>()?;
        return fast_values(py, param, &texts);
    }
    match values.last()? {
        BodyField::Text(text) if !text.is_empty() => fast_value(py, param, text),
        _ => None,
    }
}

pub(super) fn apply_form_body<'py>(
    py: Python<'py>,
    embed: bool,
    params: &[&ParsedParameter],
    fields: Option<&FormFields>,
    kwargs: &mut CallArgs,
    errors: &mut Errors<'py>,
) -> PyResult<()> {
    if !embed {
        let param = params[0];
        let value = if let Some(model) = &param.model {
            form_model_param(py, param, model, fields, errors)?
        } else {
            let values = fields.and_then(|fields| fields.get(param.external_name.as_str()));
            let raw = form_param_value(py, param, values.map(SmallVec::as_slice))?;
            resolve(py, param, raw, Loc::Source(&param.source), errors)?
        };
        if let Some(value) = value {
            kwargs.set(py, &param.name_py, value)?;
        }
        return Ok(());
    }
    for param in params {
        if let Some(model) = param.form_model() {
            if let Some(value) = form_model_param(py, param, model, fields, errors)? {
                kwargs.set(py, &param.name_py, value)?;
            }
            continue;
        }
        let (values, loc) = choose(param, |name| {
            fields
                .and_then(|fields| fields.get(name))
                .map(SmallVec::as_slice)
        });
        if let Some(value) = values.and_then(|values| form_fast(py, param, values)) {
            kwargs.set(py, &param.name_py, value)?;
            continue;
        }
        let raw = form_param_value(py, param, values)?;
        if let Some(value) = resolve(py, param, raw, loc, errors)? {
            kwargs.set(py, &param.name_py, value)?;
        }
    }
    Ok(())
}

fn form_model_param<'py>(
    py: Python<'py>,
    param: &ParsedParameter,
    model: &ParamModel,
    fields: Option<&FormFields>,
    errors: &mut Errors<'py>,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    let present = match model.presence {
        None => true,
        Some(ModelPresence::OwnKeys) => fields.is_some_and(|fields| {
            model
                .keys
                .iter()
                .any(|key| fields.contains_key(key.lookup.as_str()))
        }),
        Some(ModelPresence::AnyKey) => fields.is_some_and(|fields| !fields.is_empty()),
    };
    let raw = present.then(|| form_model(py, model, fields)).transpose()?;
    resolve(py, param, raw, Loc::Source(&param.source), errors)
}

pub(super) const fn form_fields(payload: Option<&BodyPayload>) -> Option<&FormFields> {
    match payload {
        Some(BodyPayload::Form { fields, .. }) => Some(fields),
        _ => None,
    }
}
