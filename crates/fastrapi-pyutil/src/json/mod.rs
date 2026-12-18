//! Conversion between Python objects and JSON.
//! It writes Python values, Pydantic models, and dataclasses as JSON, and it makes axum JSON responses.
//! It also converts JSON values back into Python objects.

mod classify;
mod keys;
mod library;
mod plain;
mod response;
mod scalars;
mod value;
mod write;

pub use classify::{
    PyJsonKind, SerializationHint, classify_py_value, dataclasses_asdict, is_enum_instance,
    object_fields,
};
pub use keys::set_cached_item;
pub use library::{JsonLibrary, library_json_bytes};
pub use plain::{plain_json_bytes, write_dumps_object, write_plain_json};
pub use response::{
    json_response, json_response_with_status, plain_json_response_with_status, py_json_response,
    py_json_response_with_dump_options, py_json_response_with_status,
    py_json_response_with_status_hint,
};
pub use scalars::{
    json_io_error, json_ser_error, write_json_bytes, write_json_float, write_json_string,
};
pub use value::{
    bytes_to_json, json_key_for, json_to_py_object, json_value_to_py, py_any_to_json,
    py_dict_to_json, py_list_to_json,
};
pub use write::{
    write_dataclass_json, write_json_array, write_py_json, write_pydantic_model_json,
    write_pydantic_model_json_opts,
};

use papaya::{HashMap, LocalGuard, OwnedGuard};

pub fn local_guard<K, V, S>(map: &HashMap<K, V, S>) -> LocalGuard<'_> {
    map.guard()
}

pub fn owned_guard<K, V, S>(map: &HashMap<K, V, S>) -> OwnedGuard<'_> {
    map.owned_guard()
}
