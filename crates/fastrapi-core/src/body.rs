//! Types for a parsed request body.
//! A body is JSON or form data, and form data can contain text fields and uploaded files.

use ahash::AHashMap;
use bytes::Bytes;
use smallvec::SmallVec;
use smol_str::SmolStr;
use std::sync::Arc;

pub type FormText = SmolStr;

#[derive(Clone, Debug)]
pub struct UploadedFile {
    pub filename: Option<String>,
    pub content_type: Option<String>,
    pub headers: Arc<[(String, String)]>,
    pub content: Bytes,
}

#[derive(Clone, Debug)]
pub enum BodyField {
    Text(FormText),
    File(UploadedFile),
}

#[derive(Clone, Debug)]
pub enum BodyPayload {
    Json {
        raw: Bytes,
    },
    Form {
        fields: AHashMap<FormText, SmallVec<[BodyField; 2]>>,
        raw: Bytes,
    },
}

impl BodyPayload {
    #[must_use]
    pub const fn raw(&self) -> &Bytes {
        match self {
            Self::Json { raw } | Self::Form { raw, .. } => raw,
        }
    }
}

/// How a route reads its request body. It is the same for the endpoint and for its dependencies.
#[derive(Clone, Copy, Debug, Default)]
pub struct BodyRules {
    /// the body is an object with one key for each field, as FastAPI's `embed_body_fields`.
    pub embed: bool,
    /// the body is form data.
    pub form: bool,
    /// a JSON body needs a JSON content type. `None` takes the default.
    pub strict_content_type: Option<bool>,
}

/// The one request body and the rules of its route, which the dependencies with body fields read.
#[derive(Clone, Copy, Debug, Default)]
pub struct BodyView<'a> {
    pub payload: Option<&'a BodyPayload>,
    pub rules: BodyRules,
}
