//! Compatibility functions that copy the Python API of FastAPI.
//! This module builds the `fastrapi` submodules for dependencies, security, exception handlers, OpenAPI and docs.

use super::docs;
use super::helpers::{Listing, add_lazy_attributes, py_dependant, py_helpers};
use super::placeholder::get_value_or_default;
use fastrapi_core::path::extract_path_param_names;
use fastrapi_http::exceptions::deprecation_warning_type;
use fastrapi_openapi::schema::native_operation_id;
use fastrapi_pyutil::imports::python_source_module;
use pyo3::exceptions::PyAssertionError;
use pyo3::prelude::*;
use pyo3::types::{PyAny, PyDict, PyList, PyModule};
use pyo3::{Bound, intern};
use std::collections::HashSet;

pub(crate) fn register_security(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = parent.py();
    let base = PyModule::new(py, "base")?;
    let helpers = py_helpers(py)?;
    helpers.setattr(
        "HTTPAuthorizationCredentials",
        parent.getattr("HTTPAuthorizationCredentials")?,
    )?;
    for name in ["SecurityBase", "APIKeyBase", "HTTPBase"] {
        let class = helpers.getattr(name)?;
        class.setattr("__module__", "fastrapi.security.base")?;
        base.add(name, class)?;
    }
    for (submodule, name, classes) in [
        (
            "api_key",
            "APIKeyBase",
            &["APIKeyQuery", "APIKeyHeader", "APIKeyCookie"][..],
        ),
        (
            "http",
            "HTTPBase",
            &["HTTPBasic", "HTTPBearer", "HTTPDigest"][..],
        ),
        (
            "oauth2",
            "SecurityBase",
            &[
                "OAuth2",
                "OAuth2PasswordBearer",
                "OAuth2AuthorizationCodeBearer",
            ][..],
        ),
        (
            "open_id_connect_url",
            "SecurityBase",
            &["OpenIdConnect"][..],
        ),
    ] {
        let Ok(module) = parent.getattr(submodule) else {
            continue;
        };
        let base_class = base.getattr(name)?;
        if name != "SecurityBase" {
            module.setattr(name, &base_class)?;
        }
        for class in classes {
            if let Ok(class) = module.getattr(*class) {
                base_class.call_method1("register", (class,))?;
            }
        }
    }
    parent.add_submodule(&base)?;
    fastrapi_pyutil::imports::register_module(py, "fastrapi.security.base", &base)?;
    Ok(())
}

/// The names that FastAPI's `fastapi.security` submodules import, as
/// `(submodule, name, source module, source name)`.
const SECURITY_IMPORTS: &[(&str, &str, &str, &str)] = &[
    ("api_key", "Annotated", "typing", "Annotated"),
    ("api_key", "APIKey", "fastrapi.openapi.models", "APIKey"),
    ("api_key", "APIKeyIn", "fastrapi.openapi.models", "APIKeyIn"),
    (
        "api_key",
        "SecurityBase",
        "fastrapi.security.base",
        "SecurityBase",
    ),
    (
        "api_key",
        "HTTPException",
        "starlette.exceptions",
        "HTTPException",
    ),
    (
        "api_key",
        "HTTPConnection",
        "starlette.requests",
        "HTTPConnection",
    ),
    (
        "api_key",
        "HTTP_401_UNAUTHORIZED",
        "starlette.status",
        "HTTP_401_UNAUTHORIZED",
    ),
    (
        "base",
        "SecurityBaseModel",
        "fastrapi.openapi.models",
        "SecurityBase",
    ),
    ("http", "binascii", "binascii", ""),
    ("http", "b64decode", "base64", "b64decode"),
    ("http", "Annotated", "typing", "Annotated"),
    (
        "http",
        "HTTPException",
        "fastrapi.exceptions",
        "HTTPException",
    ),
    (
        "http",
        "HTTPBaseModel",
        "fastrapi.openapi.models",
        "HTTPBase",
    ),
    (
        "http",
        "HTTPBearerModel",
        "fastrapi.openapi.models",
        "HTTPBearer",
    ),
    (
        "http",
        "SecurityBase",
        "fastrapi.security.base",
        "SecurityBase",
    ),
    (
        "http",
        "get_authorization_scheme_param",
        "fastrapi.security.utils",
        "get_authorization_scheme_param",
    ),
    ("http", "BaseModel", "pydantic", "BaseModel"),
    (
        "http",
        "HTTPConnection",
        "starlette.requests",
        "HTTPConnection",
    ),
    (
        "http",
        "HTTP_401_UNAUTHORIZED",
        "starlette.status",
        "HTTP_401_UNAUTHORIZED",
    ),
    ("oauth2", "Annotated", "typing", "Annotated"),
    ("oauth2", "Any", "typing", "Any"),
    ("oauth2", "cast", "typing", "cast"),
    (
        "oauth2",
        "HTTPException",
        "fastrapi.exceptions",
        "HTTPException",
    ),
    ("oauth2", "OAuth2Model", "fastrapi.openapi.models", "OAuth2"),
    (
        "oauth2",
        "OAuthFlowsModel",
        "fastrapi.openapi.models",
        "OAuthFlows",
    ),
    ("oauth2", "Form", "fastrapi.param_functions", "Form"),
    (
        "oauth2",
        "SecurityBase",
        "fastrapi.security.base",
        "SecurityBase",
    ),
    (
        "oauth2",
        "get_authorization_scheme_param",
        "fastrapi.security.utils",
        "get_authorization_scheme_param",
    ),
    (
        "oauth2",
        "HTTPConnection",
        "starlette.requests",
        "HTTPConnection",
    ),
    (
        "oauth2",
        "HTTP_401_UNAUTHORIZED",
        "starlette.status",
        "HTTP_401_UNAUTHORIZED",
    ),
    ("open_id_connect_url", "Annotated", "typing", "Annotated"),
    (
        "open_id_connect_url",
        "OpenIdConnectModel",
        "fastrapi.openapi.models",
        "OpenIdConnect",
    ),
    (
        "open_id_connect_url",
        "SecurityBase",
        "fastrapi.security.base",
        "SecurityBase",
    ),
    (
        "open_id_connect_url",
        "HTTPException",
        "starlette.exceptions",
        "HTTPException",
    ),
    (
        "open_id_connect_url",
        "HTTPConnection",
        "starlette.requests",
        "HTTPConnection",
    ),
    (
        "open_id_connect_url",
        "HTTP_401_UNAUTHORIZED",
        "starlette.status",
        "HTTP_401_UNAUTHORIZED",
    ),
];

/// The submodules of `fastrapi.security` that import `Doc` in FastAPI. `annotated_doc` is not
/// a dependency of fastrapi, so `Doc` is imported on first use.
const SECURITY_DOC_SUBMODULES: [&str; 4] = ["api_key", "http", "oauth2", "open_id_connect_url"];

/// Adds the names that FastAPI's security submodules import. like FastAPI,
/// `fastrapi.security` has no `__all__`. it runs after all submodules are in `sys.modules`.
pub(crate) fn add_security_imports(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = parent.py();
    let security = parent.getattr("security")?;
    if security.hasattr("__all__")? {
        security.delattr("__all__")?;
    }
    for &(submodule, name, source, attribute) in SECURITY_IMPORTS {
        let module = py.import(source)?;
        let value = if attribute.is_empty() {
            module.into_any()
        } else {
            module.getattr(attribute)?
        };
        security.getattr(submodule)?.setattr(name, value)?;
    }
    for submodule in SECURITY_DOC_SUBMODULES {
        add_lazy_attributes(
            security.getattr(submodule)?.cast()?,
            &[("Doc", "annotated_doc")],
            Listing::Listed,
        )?;
    }
    Ok(())
}

#[pyfunction]
fn get_path_param_names(path: &str) -> HashSet<String> {
    extract_path_param_names(path).into_iter().collect()
}

/// FastAPI's `generate_unique_id`: a route without `path_format` raises `AttributeError`,
/// and one without methods raises `AssertionError`.
#[pyfunction]
#[pyo3(signature = (route))]
fn generate_unique_id(route: &Bound<'_, PyAny>) -> PyResult<String> {
    let py = route.py();
    let name = route.getattr(intern!(py, "name"))?.str()?;
    let path = route.getattr(intern!(py, "path_format"))?.str()?;
    let methods = route.getattr(intern!(py, "methods"))?;
    let Some(method) = methods
        .is_truthy()?
        .then(|| methods.try_iter())
        .transpose()?
        .and_then(|mut methods| methods.next())
    else {
        return Err(PyAssertionError::new_err(()));
    };
    Ok(native_operation_id(
        &name.to_cow()?,
        &path.to_cow()?,
        &method?.str()?.to_cow()?,
    ))
}

pub(crate) fn register_types(module: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = module.py();
    let builtins = py.import("builtins")?;
    let typing = py.import("typing")?;
    let any = typing.getattr("Any")?;
    let callable = py
        .import("collections.abc")?
        .getattr("Callable")?
        .get_item((builtins.getattr("Ellipsis")?, &any))?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("bound", &callable)?;
    module.add(
        "DecoratedCallable",
        typing
            .getattr("TypeVar")?
            .call(("DecoratedCallable",), Some(&kwargs))?,
    )?;
    module.add("IncEx", py.import("pydantic.main")?.getattr("IncEx")?)?;
    module.add("UnionType", py.import("types")?.getattr("UnionType")?)?;
    module.add("types", py.import("types")?)?;
    for (source, name) in [
        ("typing", "Any"),
        ("typing", "TypeVar"),
        ("typing", "Union"),
        ("collections.abc", "Callable"),
        ("enum", "Enum"),
        ("pydantic", "BaseModel"),
    ] {
        module.add(name, py.import(source)?.getattr(name)?)?;
    }
    let type_of = builtins.getattr("type")?;
    let model_or_enum = type_of
        .get_item(py.import("pydantic")?.getattr("BaseModel")?)?
        .bitor(type_of.get_item(py.import("enum")?.getattr("Enum")?)?)?;
    let str_type = builtins.getattr("str")?;
    module.add(
        "ModelNameMap",
        builtins
            .getattr("dict")?
            .get_item((model_or_enum, &str_type))?,
    )?;
    let tuple = builtins.getattr("tuple")?;
    module.add(
        "DependencyCacheKey",
        tuple.get_item((
            callable.bitor(py.None())?,
            tuple.get_item((&str_type, builtins.getattr("Ellipsis")?))?,
            &str_type,
        ))?,
    )
}

pub(crate) fn register_dependencies(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = parent.py();
    parent.add_function(wrap_pyfunction!(get_path_param_names, parent)?)?;
    let utils = PyModule::new(py, "utils")?;
    utils.add(
        "get_path_param_names",
        parent.getattr("get_path_param_names")?,
    )?;
    let dependant = py_dependant(py)?;
    for name in [
        "get_dependant",
        "get_flat_params",
        "get_parameterless_sub_dependant",
        "add_non_field_param_to_dependency",
        "add_param_to_fields",
        "solve_dependencies",
        "request_params_to_args",
        "request_body_to_args",
        "SolvedDependency",
        "_get_model_type",
        "_get_param_model",
        "_get_flat_fields_from_params",
        "_get_param_aliases",
    ] {
        utils.add(name, dependant.getattr(name)?)?;
    }
    parent.add("get_dependant", dependant.getattr("get_dependant")?)?;
    let params = fastrapi_routing::params::params_module(py)?;
    for name in [
        "analyze_param",
        "get_typed_signature",
        "get_typed_annotation",
        "get_typed_return_annotation",
        "get_validation_alias",
        "get_stream_item_type",
        "ensure_multipart_is_installed",
        "ParamDetails",
    ] {
        utils.add(name, params.getattr(name)?)?;
    }
    parent.add_submodule(&utils)?;
    fastrapi_pyutil::imports::register_module(py, "fastrapi.dependencies", parent)?;
    fastrapi_pyutil::imports::register_module(py, "fastrapi.dependencies.utils", &utils)?;
    let models = PyModule::new(py, "models")?;
    for name in ["Dependant", "SecurityRequirement"] {
        let class = dependant.getattr(name)?;
        class.setattr("__module__", "fastrapi.dependencies.models")?;
        models.add(name, class)?;
    }
    parent.add_submodule(&models)?;
    fastrapi_pyutil::imports::register_module(py, "fastrapi.dependencies.models", &models)?;
    Ok(())
}

pub(crate) fn register_openapi_helpers(module: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = module.py();
    let docs = docs::module(py)?;
    module.add_submodule(&docs)?;
    fastrapi_pyutil::imports::register_module(py, "fastrapi.openapi.docs", &docs)?;
    let models = python_source_module(
        py,
        include_str!("py/openapi_models.py"),
        c"fastrapi/openapi/models.py",
        c"fastrapi.openapi.models",
    )?;
    module.add_submodule(&models)?;
    fastrapi_pyutil::imports::register_module(py, "fastrapi.openapi.models", &models)?;
    Ok(())
}

#[pyfunction]
#[pyo3(signature = (*, name, path, method))]
fn generate_operation_id_for_path(
    py: Python<'_>,
    name: &str,
    path: &str,
    method: &str,
) -> PyResult<String> {
    PyErr::warn(
        py,
        deprecation_warning_type(py),
        c"fastapi.utils.generate_operation_id_for_path() was deprecated, it is not used internally, and will be removed soon",
        2,
    )?;
    Ok(native_operation_id(name, path, method))
}

/// FastAPI's `deep_dict_update`. like FastAPI, it reads `update_dict.items()`, so `None`
/// raises `AttributeError`.
#[pyfunction]
fn deep_dict_update(main_dict: &Bound<'_, PyDict>, update_dict: &Bound<'_, PyAny>) -> PyResult<()> {
    for item in update_dict
        .call_method0(intern!(update_dict.py(), "items"))?
        .try_iter()?
    {
        let (key, value) = item?.extract::<(Bound<'_, PyAny>, Bound<'_, PyAny>)>()?;
        if let Some(existing) = main_dict.get_item(&key)? {
            if let (Ok(left), true) = (existing.cast::<PyDict>(), value.is_instance_of::<PyDict>())
            {
                deep_dict_update(left, &value)?;
                continue;
            }
            if existing.is_instance_of::<PyList>() && value.is_instance_of::<PyList>() {
                main_dict.set_item(key, existing.add(value)?)?;
                continue;
            }
        }
        main_dict.set_item(key, value)?;
    }
    Ok(())
}

#[pyfunction]
#[pyo3(signature = (status_code))]
fn is_body_allowed_for_status_code(status_code: Option<&Bound<'_, PyAny>>) -> PyResult<bool> {
    let Some(status_code) = status_code.filter(|code| !code.is_none()) else {
        return Ok(true);
    };
    if status_code
        .extract::<&str>()
        .is_ok_and(|code| matches!(code, "default" | "1XX" | "2XX" | "3XX" | "4XX" | "5XX"))
    {
        return Ok(true);
    }
    let status: i64 = status_code
        .py()
        .get_type::<pyo3::types::PyInt>()
        .call1((status_code,))?
        .extract()?;
    Ok(u16::try_from(status).map_or(status >= 200, fastrapi_http::status::body_allowed))
}

pub(crate) fn register_compat_modules(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = parent.py();
    let concurrency = PyModule::new(py, "concurrency")?;
    let starlette = py.import("starlette.concurrency")?;
    for name in [
        "run_in_threadpool",
        "iterate_in_threadpool",
        "run_until_first_complete",
    ] {
        if let Ok(value) = starlette.getattr(name) {
            concurrency.add(name, value)?;
        }
    }
    let contextlib = py.import("contextlib")?;
    for name in ["asynccontextmanager", "AbstractContextManager"] {
        concurrency.add(name, contextlib.getattr(name)?)?;
    }
    concurrency.add("anyio", py.import("anyio")?)?;
    concurrency.add(
        "CapacityLimiter",
        py.import("anyio")?.getattr("CapacityLimiter")?,
    )?;
    let helpers = py_helpers(py)?;
    concurrency.add(
        "contextmanager_in_threadpool",
        helpers.getattr("contextmanager_in_threadpool")?,
    )?;
    helpers
        .getattr("contextmanager_in_threadpool")?
        .setattr("__module__", "fastrapi.concurrency")?;
    parent.add_submodule(&concurrency)?;

    let utils = PyModule::new(py, "utils")?;
    utils.add_function(wrap_pyfunction!(generate_operation_id_for_path, &utils)?)?;
    utils.add_function(wrap_pyfunction!(deep_dict_update, &utils)?)?;
    utils.add_function(wrap_pyfunction!(is_body_allowed_for_status_code, &utils)?)?;
    utils.add(
        "get_path_param_names",
        helpers.getattr("get_path_param_names")?,
    )?;
    utils.add_function(wrap_pyfunction!(generate_unique_id, &utils)?)?;
    utils.add_function(wrap_pyfunction!(get_value_or_default, &utils)?)?;
    for name in ["ModelField", "create_model_field"] {
        utils.add(name, helpers.getattr(name)?)?;
    }
    parent.add_submodule(&utils)?;

    let params = PyModule::new(py, "param_functions")?;
    for name in [
        "Body", "Cookie", "Depends", "File", "Form", "Header", "Path", "Query", "Security",
    ] {
        if let Ok(value) = parent.getattr(name) {
            params.add(name, value)?;
        }
    }
    parent.add_submodule(&params)?;
    for (name, module) in [
        ("fastrapi.concurrency", &concurrency),
        ("fastrapi.utils", &utils),
        ("fastrapi.param_functions", &params),
    ] {
        fastrapi_pyutil::imports::register_module(py, name, module)?;
    }
    Ok(())
}
