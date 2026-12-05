//! The names that FastAPI's `fastapi.routing` and `fastapi.openapi.utils` modules import.
//! Third-party code reads some of them from there, so the fastrapi modules have them too.
//! it runs once at import time.

use super::helpers::{Listing, add_lazy_attributes, py_helpers};
use pyo3::prelude::*;
use pyo3::types::PyModule;

/// `(source module, names)`: each name is imported from the source module with the same name.
const ROUTING_IMPORTS: &[(&str, &[&str])] = &[
    (
        "collections.abc",
        &[
            "AsyncIterator",
            "Awaitable",
            "Callable",
            "Collection",
            "Coroutine",
            "Generator",
            "Iterator",
            "Mapping",
            "Sequence",
        ],
    ),
    (
        "contextlib",
        &[
            "AbstractAsyncContextManager",
            "AbstractContextManager",
            "AsyncExitStack",
            "asynccontextmanager",
        ],
    ),
    ("contextvars", &["ContextVar"]),
    ("dataclasses", &["dataclass", "field"]),
    ("enum", &["Enum", "IntEnum"]),
    (
        "typing",
        &["Annotated", "Any", "Literal", "Protocol", "TypeVar", "cast"],
    ),
    ("typing_extensions", &["deprecated"]),
    ("anyio.abc", &["ObjectReceiveStream"]),
    ("pydantic.main", &["IncEx"]),
    (
        "starlette._exception_handler",
        &["wrap_app_handling_exceptions"],
    ),
    ("starlette._utils", &["get_route_path", "is_async_callable"]),
    (
        "starlette.concurrency",
        &["iterate_in_threadpool", "run_in_threadpool"],
    ),
    ("starlette.datastructures", &["URL", "URLPath"]),
    ("starlette.exceptions", &["HTTPException"]),
    ("starlette.routing", &["NoMatchFound"]),
    (
        "starlette.types",
        &["AppType", "Lifespan", "Receive", "Scope", "Send"],
    ),
    (
        "fastrapi._compat",
        &["ModelField", "Undefined", "lenient_issubclass"],
    ),
    ("fastrapi.dependencies.models", &["Dependant"]),
    (
        "fastrapi.dependencies.utils",
        &[
            "SolvedDependency",
            "get_dependant",
            "get_parameterless_sub_dependant",
            "get_stream_item_type",
            "get_typed_return_annotation",
            "solve_dependencies",
        ],
    ),
    ("fastrapi.encoders", &["jsonable_encoder"]),
    (
        "fastrapi.exceptions",
        &[
            "EndpointContext",
            "FastAPIError",
            "RequestValidationError",
            "ResponseValidationError",
            "WebSocketRequestValidationError",
        ],
    ),
    ("fastrapi.requests", &["Request"]),
    (
        "fastrapi.responses",
        &[
            "JSONResponse",
            "PlainTextResponse",
            "RedirectResponse",
            "Response",
            "StreamingResponse",
        ],
    ),
    (
        "fastrapi.sse",
        &[
            "EventSourceResponse",
            "KEEPALIVE_COMMENT",
            "ServerSentEvent",
            "format_sse_event",
        ],
    ),
    ("fastrapi.staticfiles", &["StaticFiles"]),
    ("fastrapi.telemetry", &["get_telemetry_data"]),
    ("fastrapi.types", &["DecoratedCallable"]),
    (
        "fastrapi.utils",
        &[
            "create_model_field",
            "generate_unique_id",
            "get_value_or_default",
            "is_body_allowed_for_status_code",
        ],
    ),
    ("fastrapi.websockets", &["WebSocket"]),
];

/// `(name, module)`: the modules that `fastapi.routing` imports as a whole.
const ROUTING_MODULES: &[(&str, &str)] = &[
    ("anyio", "anyio"),
    ("contextlib", "contextlib"),
    ("copy", "copy"),
    ("email", "email"),
    ("errno", "errno"),
    ("functools", "functools"),
    ("inspect", "inspect"),
    ("json", "json"),
    ("math", "math"),
    ("os", "os"),
    ("params", "fastrapi.params"),
    ("routing", "starlette.routing"),
    ("stat", "stat"),
    ("threading", "threading"),
    ("types", "types"),
    ("warnings", "warnings"),
];

/// FastAPI's private helpers in `fastapi.routing`, as `(name, name in fastrapi._helpers)`.
const ROUTING_HELPERS: &[(&str, &str)] = &[
    ("_DefaultLifespan", "_DefaultLifespan"),
    ("_extract_endpoint_context", "extract_endpoint_context"),
    ("_merge_lifespan_context", "merge_lifespan_context"),
];

/// The names of `fastapi.openapi.utils`, as in [`ROUTING_IMPORTS`].
const OPENAPI_UTILS_IMPORTS: &[(&str, &[&str])] = &[
    ("collections.abc", &["Sequence"]),
    ("dataclasses", &["dataclass", "field"]),
    ("typing", &["Any", "Literal", "cast"]),
    ("starlette.routing", &["BaseRoute"]),
    (
        "fastrapi._compat",
        &[
            "ModelField",
            "get_definitions",
            "get_flat_models_from_fields",
            "get_model_name_map",
            "get_schema_from_model_field",
            "lenient_issubclass",
        ],
    ),
    ("fastrapi.datastructures", &["DefaultPlaceholder", "_Unset"]),
    ("fastrapi.dependencies.models", &["Dependant"]),
    (
        "fastrapi.dependencies.utils",
        &[
            "_get_flat_fields_from_params",
            "_get_param_aliases",
            "_get_param_model",
            "get_flat_params",
        ],
    ),
    ("fastrapi.encoders", &["jsonable_encoder"]),
    ("fastrapi.exceptions", &["FastAPIDeprecationWarning"]),
    (
        "fastrapi.openapi.constants",
        &["METHODS_WITH_BODY", "REF_PREFIX"],
    ),
    ("fastrapi.openapi.models", &["OpenAPI"]),
    ("fastrapi.params", &["Body", "ParamTypes"]),
    ("fastrapi.responses", &["JSONResponse", "Response"]),
    ("fastrapi.types", &["DependencyCacheKey", "ModelNameMap"]),
    (
        "fastrapi.utils",
        &[
            "deep_dict_update",
            "generate_operation_id_for_path",
            "is_body_allowed_for_status_code",
        ],
    ),
];

/// The modules of `fastapi.openapi.utils`, as in [`ROUTING_MODULES`].
const OPENAPI_UTILS_MODULES: &[(&str, &str)] = &[
    ("copy", "copy"),
    ("http", "http"),
    ("inspect", "inspect"),
    ("routing", "fastrapi.routing"),
    ("warnings", "warnings"),
];

/// Sets each imported name and module on `target`.
fn add_imports(
    target: &Bound<'_, PyAny>,
    imports: &[(&str, &[&str])],
    modules: &[(&str, &str)],
) -> PyResult<()> {
    let py = target.py();
    for &(source, names) in imports {
        let module = py.import(source)?;
        for &name in names {
            target.setattr(name, module.getattr(name)?)?;
        }
    }
    for &(name, source) in modules {
        target.setattr(name, py.import(source)?)?;
    }
    Ok(())
}

/// Adds the names of `fastapi.routing` and `fastapi.openapi.utils` to the fastrapi modules.
/// it runs after all submodules are in `sys.modules`.
pub(crate) fn add_module_imports(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = parent.py();
    let routing = parent.getattr("routing")?;
    add_imports(&routing, ROUTING_IMPORTS, ROUTING_MODULES)?;
    let helpers = py_helpers(py)?;
    for &(name, helper) in ROUTING_HELPERS {
        routing.setattr(name, helpers.getattr(helper)?)?;
    }
    add_lazy_attributes(
        routing.cast()?,
        &[("Doc", "annotated_doc")],
        Listing::Listed,
    )?;
    add_imports(
        &parent.getattr("openapi")?.getattr("utils")?,
        OPENAPI_UTILS_IMPORTS,
        OPENAPI_UTILS_MODULES,
    )
}
