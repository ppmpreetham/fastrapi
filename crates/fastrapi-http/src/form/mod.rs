//! The form data of a request: the decoding of request bytes into text, the parser of urlencoded and
//! multipart bodies, the `FormData` class that holds the fields, and the `UploadFile` class of a file field.

pub mod data;
pub mod parse;
pub mod text;
pub mod upload_file;
