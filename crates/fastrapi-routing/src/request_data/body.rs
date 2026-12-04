//! The values of the JSON body parameters, and the selection of the body kind.

use super::errors::{Errors, Loc};
use super::fast::fast_json;
use super::form::{apply_form_body, form_data, form_fields};
use super::params::{choose, resolve};
use crate::kernel_validation::KernelOutcome;
use crate::params::{ParsedParameter, PydanticValidator, embeds_body_fields, json_error};
use crate::pydantic::parse_json;
use axum::http::HeaderMap;
use axum::http::header::CONTENT_TYPE;
use fastrapi_core::body::{BodyPayload, BodyRules};
use fastrapi_http::request::input::RequestInput;
use fastrapi_pyutil::call::CallArgs;
use fastrapi_pyutil::json::json_value_to_py;
use pyo3::prelude::*;
use pyo3::types::{PyAny, PyBytes, PyDict};
use simd_json::prelude::ValueAsObject;
use smallvec::SmallVec;
use std::slice;

fn is_json_content_type(headers: &HeaderMap, strict: bool) -> bool {
    let Some(value) = headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
    else {
        return !strict;
    };
    let mime = value.split(';').next().unwrap_or_default().trim();
    let Some((main, sub)) = mime.split_once('/') else {
        return false;
    };
    let sub = sub.trim().as_bytes();
    main.trim().eq_ignore_ascii_case("application")
        && (sub.eq_ignore_ascii_case(b"json")
            || sub
                .len()
                .checked_sub(5)
                .is_some_and(|start| sub[start..].eq_ignore_ascii_case(b"+json")))
}

#[derive(Clone, Copy)]
enum JsonBody<'a> {
    Absent,
    Bytes(&'a [u8]),
    Json(&'a [u8]),
}

/// The rules and the validators that read one set of body fields.
#[derive(Clone, Copy)]
struct BodyReader<'a> {
    rules: BodyRules,
    validators: &'a [PydanticValidator],
}

fn json_body<'a>(
    rules: BodyRules,
    payload: Option<&'a BodyPayload>,
    headers: &HeaderMap,
) -> JsonBody<'a> {
    match payload {
        Some(BodyPayload::Json { raw }) if !raw.is_empty() => {
            if is_json_content_type(headers, rules.strict_content_type.unwrap_or(true)) {
                // `json.loads` accepts a UTF-8 BOM.
                JsonBody::Json(raw.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(raw))
            } else {
                JsonBody::Bytes(raw)
            }
        }
        _ => JsonBody::Absent,
    }
}

fn json_document<'py>(
    py: Python<'py>,
    raw: &[u8],
) -> PyResult<(Bound<'py, PyAny>, Bound<'py, PyAny>)> {
    json_error(py)?.call1((PyBytes::new(py, raw),))?.extract()
}

fn single_json_body<'py>(
    py: Python<'py>,
    validators: &[PydanticValidator],
    param: &ParsedParameter,
    raw: &[u8],
    errors: &mut Errors<'py>,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    let kernel = param
        .validator_index
        .and_then(|index| validators.get(index))
        .and_then(|validator| validator.validate_with_kernel(py, raw));
    match kernel {
        Some(KernelOutcome::Valid(value)) => return Ok(Some(value.into_bound(py))),
        Some(KernelOutcome::Invalid(details))
            if details.iter().all(|detail| detail.loc.len() > 1) =>
        {
            errors.extend_kernel(details);
            return Ok(None);
        }
        _ => {}
    }
    let loc = Loc::Source(&param.source);
    if let Some(kernel) = &param.kernel
        && let Ok(parsed) = pydantic_core_kernel::json::parse_json(raw)
        && let Some(value) = kernel.validate(py, &parsed)
    {
        return Ok(Some(value));
    }
    let Some(validate_json) = &param.validate_json else {
        return resolve(
            py,
            param,
            Some(PyBytes::new(py, raw).into_any()),
            loc,
            errors,
        );
    };
    if let Ok(value) = validate_json.bind(py).call1((PyBytes::new(py, raw),)) {
        return Ok(Some(value));
    }
    // Validation failed, so the errors are built from the document `json.loads` gives, as FastAPI's are.
    let (found, document) = json_document(py, raw)?;
    if found.is_truthy()? {
        errors.extend(&found)?;
        return Ok(None);
    }
    resolve(py, param, Some(document), loc, errors)
}

/// Rare path: JSON that `simd_json` rejects but `json.loads` accepts (BOM, `1e999`, lone surrogates).
fn apply_python_document<'py>(
    py: Python<'py>,
    params: &[&ParsedParameter],
    raw: &[u8],
    kwargs: &mut CallArgs,
    errors: &mut Errors<'py>,
) -> PyResult<()> {
    let (found, document) = json_document(py, raw)?;
    if found.is_truthy()? {
        return errors.extend(&found);
    }
    let object = document.cast::<PyDict>().ok();
    for param in params {
        let (value, loc) = choose(param, |name| {
            object.and_then(|object| object.get_item(name).ok().flatten())
        });
        if let Some(value) = resolve(py, param, value, loc, errors)? {
            kwargs.set(py, &param.name_py, value)?;
        }
    }
    Ok(())
}

fn apply_json_body<'py>(
    py: Python<'py>,
    reader: BodyReader<'_>,
    params: &[&ParsedParameter],
    body: JsonBody<'_>,
    kwargs: &mut CallArgs,
    errors: &mut Errors<'py>,
) -> PyResult<()> {
    if !reader.rules.embed {
        let param = params[0];
        let value = match body {
            JsonBody::Json(raw) => single_json_body(py, reader.validators, param, raw, errors)?,
            JsonBody::Bytes(raw) => resolve(
                py,
                param,
                Some(PyBytes::new(py, raw).into_any()),
                Loc::Source(&param.source),
                errors,
            )?,
            JsonBody::Absent => resolve(py, param, None, Loc::Source(&param.source), errors)?,
        };
        if let Some(value) = value {
            kwargs.set(py, &param.name_py, value)?;
        }
        return Ok(());
    }
    let parsed = match body {
        JsonBody::Json(raw) => {
            let Some(parsed) = parse_json(py, raw) else {
                return apply_python_document(py, params, raw, kwargs, errors);
            };
            Some(parsed)
        }
        JsonBody::Bytes(_) | JsonBody::Absent => None,
    };
    let object = parsed.as_ref().map(ValueAsObject::as_object);
    if let Some(None) = object {
        for param in params {
            errors.missing(Loc::Field(param));
        }
        return Ok(());
    }
    let object = object.flatten();
    for param in params {
        let (found, loc) = choose(param, |name| object.and_then(|object| object.get(name)));
        if let Some(converted) = found.and_then(|value| fast_json(py, param, value)) {
            kwargs.set(py, &param.name_py, converted)?;
            continue;
        }
        let raw = found.map(|value| json_value_to_py(py, value)).transpose()?;
        if let Some(value) = resolve(py, param, raw, loc, errors)? {
            kwargs.set(py, &param.name_py, value)?;
        }
    }
    Ok(())
}

/// The request body as FastAPI gives it in a validation error: the form, the JSON document, or the bytes.
pub fn received_body<'py>(
    py: Python<'py>,
    rules: BodyRules,
    payload: Option<&BodyPayload>,
    headers: &HeaderMap,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    if rules.form {
        let content_type = headers
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        return form_data(py, payload, content_type).map(Some);
    }
    Ok(match json_body(rules, payload, headers) {
        JsonBody::Absent => None,
        JsonBody::Bytes(raw) => Some(PyBytes::new(py, raw).into_any()),
        JsonBody::Json(raw) => Some(json_document(py, raw)?.1),
    })
}

/// The body fields that one dependency declares. The route reads them from its one request body.
#[derive(Clone, Debug)]
pub struct BodyFields {
    params: Box<[ParsedParameter]>,
    /// whether these fields alone go in an object, as FastAPI's `_should_embed_body_fields` of one dependency.
    embed: bool,
}

impl BodyFields {
    /// The body fields of one dependency, embedded as FastAPI embeds them.
    #[must_use]
    pub fn new(params: Vec<ParsedParameter>) -> Self {
        let embed = embeds_body_fields(&params.iter().collect::<SmallVec<[_; 4]>>());
        Self {
            params: params.into_boxed_slice(),
            embed,
        }
    }

    /// The parameters of the body fields.
    pub fn iter(&self) -> slice::Iter<'_, ParsedParameter> {
        self.params.iter()
    }

    /// Sets the values of these fields, read from the one request body with the rules of its route.
    /// Like FastAPI's `request_body_to_args` for one dependency, the fields are also embedded when they alone need it.
    pub fn apply<'py>(
        &self,
        py: Python<'py>,
        input: &RequestInput<'_>,
        kwargs: &mut CallArgs,
        errors: &mut Errors<'py>,
    ) -> PyResult<()> {
        let view = input.body();
        let rules = BodyRules {
            embed: view.rules.embed || self.embed,
            ..view.rules
        };
        let params: SmallVec<[&ParsedParameter; 4]> = self.params.iter().collect();
        apply_body(
            py,
            &params,
            rules,
            &[],
            view.payload,
            input.headers,
            kwargs,
            errors,
        )
    }
}

impl<'a> IntoIterator for &'a BodyFields {
    type Item = &'a ParsedParameter;
    type IntoIter = slice::Iter<'a, ParsedParameter>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// Sets the values of the body fields `params`, read from the request body with `rules`.
pub fn apply_body<'py>(
    py: Python<'py>,
    params: &[&ParsedParameter],
    rules: BodyRules,
    validators: &[PydanticValidator],
    payload: Option<&BodyPayload>,
    headers: &HeaderMap,
    kwargs: &mut CallArgs,
    errors: &mut Errors<'py>,
) -> PyResult<()> {
    if rules.form {
        let fields = form_fields(payload);
        return apply_form_body(py, rules.embed, params, fields, kwargs, errors);
    }
    let body = json_body(rules, payload, headers);
    let reader = BodyReader { rules, validators };
    apply_json_body(py, reader, params, body, kwargs, errors)
}
