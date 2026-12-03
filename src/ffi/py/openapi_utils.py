import re
import warnings
from dataclasses import dataclass, field
from typing import Any

REF_PREFIX = "#/components/schemas/"

validation_error_definition = {
    "title": "ValidationError",
    "type": "object",
    "properties": {
        "loc": {
            "title": "Location",
            "type": "array",
            "items": {"anyOf": [{"type": "string"}, {"type": "integer"}]},
        },
        "msg": {"title": "Message", "type": "string"},
        "type": {"title": "Error Type", "type": "string"},
        "input": {"title": "Input"},
        "ctx": {"title": "Context", "type": "object"},
    },
    "required": ["loc", "msg", "type"],
}

validation_error_response_definition = {
    "title": "HTTPValidationError",
    "type": "object",
    "properties": {
        "detail": {
            "title": "Detail",
            "type": "array",
            "items": {"$ref": REF_PREFIX + "ValidationError"},
        }
    },
}

status_code_ranges: dict[str, str] = {
    "1XX": "Information",
    "2XX": "Success",
    "3XX": "Redirection",
    "4XX": "Client Error",
    "5XX": "Server Error",
    "DEFAULT": "Default Response",
}


@dataclass
class _OpenAPIDependencyData:
    path_params: list = field(default_factory=list)
    query_params: list = field(default_factory=list)
    header_params: list = field(default_factory=list)
    cookie_params: list = field(default_factory=list)
    security_dependencies: list = field(default_factory=list)


def _security_scheme(dependant: Any) -> Any:
    from fastrapi.params import _unwrapped_call
    from fastrapi.security.base import SecurityBase

    scheme = None if dependant.call is None else _unwrapped_call(dependant.call)
    return scheme if isinstance(scheme, SecurityBase) else None


def _get_openapi_dependency_data(dependant: Any) -> _OpenAPIDependencyData:
    # a port of FastAPI's function: the parameters and the security dependencies of the whole tree.
    dependency_data = _OpenAPIDependencyData()
    visited = []
    dependants = [(dependant, [], True)]
    while dependants:
        current, parent_oauth_scopes, is_root = dependants.pop()
        if current.cache_key in visited:
            continue
        visited.append(current.cache_key)
        dependency_data.path_params.extend(current.path_params)
        dependency_data.query_params.extend(current.query_params)
        dependency_data.header_params.extend(current.header_params)
        dependency_data.cookie_params.extend(current.cookie_params)
        oauth_scopes = parent_oauth_scopes.copy()
        oauth_scopes.extend(scope for scope in current.oauth_scopes if scope not in oauth_scopes)
        if not is_root and _security_scheme(current) is not None:
            dependency_data.security_dependencies.append((current, oauth_scopes))
        dependants.extend((sub, oauth_scopes, False) for sub in reversed(current.dependencies))
    return dependency_data


def _get_openapi_security_definitions(
    security_dependencies: list[tuple[Any, list[str]]],
) -> tuple[dict[str, Any], list[dict[str, Any]]]:
    from fastrapi.encoders import jsonable_encoder

    security_definitions = {}
    operation_security: dict[str, list[str]] = {}
    for dependant, oauth_scopes in security_dependencies:
        scheme = _security_scheme(dependant)
        assert scheme is not None
        security_definitions[scheme.scheme_name] = jsonable_encoder(scheme.model, by_alias=True, exclude_none=True)
        scopes = operation_security.setdefault(scheme.scheme_name, [])
        scopes.extend(scope for scope in oauth_scopes if scope not in scopes)
    return security_definitions, [{name: scopes} for name, scopes in operation_security.items()]


def _get_openapi_operation_parameters(
    *,
    dependency_data: _OpenAPIDependencyData,
    model_name_map: Any,
    field_mapping: Any,
    separate_input_output_schemas: bool = True,
) -> list[dict[str, Any]]:
    from fastrapi._compat import get_schema_from_model_field
    from fastrapi.dependencies.utils import _get_flat_fields_from_params, _get_param_aliases, _get_param_model
    from fastrapi.encoders import jsonable_encoder
    from fastrapi.params import ParamTypes, _Unset

    parameters = []
    parameter_groups = [
        (ParamTypes.path, dependency_data.path_params),
        (ParamTypes.query, dependency_data.query_params),
        (ParamTypes.header, dependency_data.header_params),
        (ParamTypes.cookie, dependency_data.cookie_params),
    ]
    for param_type, param_group in parameter_groups:
        for parent in param_group:
            if not getattr(parent.field_info, "include_in_schema", True):
                continue
            model = _get_param_model(parent)
            optional_model = (
                model is not None and parent.field_info.annotation is not model and not parent.field_info.is_required()
            )
            for param in _get_flat_fields_from_params([parent]):
                field_info = param.field_info
                convert_underscores = param_type == ParamTypes.header and getattr(
                    field_info, "convert_underscores", getattr(parent.field_info, "convert_underscores", True)
                )
                alias, name = _get_param_aliases(param, convert_underscores=convert_underscores)[0]
                parameter = {
                    "name": name,
                    "in": param_type.value,
                    "required": field_info.is_required() and not optional_model,
                    "schema": get_schema_from_model_field(
                        field=param,
                        model_name_map=model_name_map,
                        field_mapping=field_mapping,
                        separate_input_output_schemas=separate_input_output_schemas,
                        field_alias=alias,
                    ),
                }
                if field_info.description:
                    parameter["description"] = field_info.description
                openapi_examples = getattr(field_info, "openapi_examples", None)
                example = getattr(field_info, "example", None)
                if openapi_examples:
                    parameter["examples"] = jsonable_encoder(openapi_examples)
                elif example is not _Unset:
                    parameter["example"] = jsonable_encoder(example)
                if getattr(field_info, "deprecated", None):
                    parameter["deprecated"] = True
                parameters.append(parameter)
    return parameters


def _path_format(route: Any) -> str:
    return getattr(route, "path_format", None) or re.sub(r"\{([^}:]+)(:[^}]*)?\}", r"{\1}", route.path)


def generate_operation_id(*, route: Any, method: str) -> str:
    from fastrapi.exceptions import FastAPIDeprecationWarning
    from fastrapi.utils import generate_operation_id_for_path

    warnings.warn(
        message="fastapi.openapi.utils.generate_operation_id() was deprecated, "
        "it is not used internally, and will be removed soon",
        category=FastAPIDeprecationWarning,
        stacklevel=2,
    )
    if route.operation_id:
        return route.operation_id
    return generate_operation_id_for_path(name=route.name, path=_path_format(route), method=method)


def generate_operation_summary(*, route: Any, method: str) -> str:
    if route.summary:
        return route.summary
    return route.name.replace("_", " ").title()


def get_openapi_operation_metadata(*, route: Any, method: str, operation_ids: set[str]) -> dict[str, Any]:
    operation: dict[str, Any] = {}
    if route.tags:
        operation["tags"] = route.tags
    operation["summary"] = generate_operation_summary(route=route, method=method)
    if route.description:
        operation["description"] = route.description
    operation_id = route.operation_id or getattr(route, "unique_id", None)
    if not operation_id:
        operation_id = re.sub(r"\W", "_", f"{route.name}{_path_format(route)}")
        operation_id = f"{operation_id}_{method.lower()}"
    if operation_id in operation_ids:
        endpoint_name = getattr(route.endpoint, "__name__", "<unnamed_endpoint>")
        message = f"Duplicate Operation ID {operation_id} for function {endpoint_name}"
        file_name = getattr(route.endpoint, "__globals__", {}).get("__file__")
        if file_name:
            message += f" at {file_name}"
        warnings.warn(message, stacklevel=1)
    operation_ids.add(operation_id)
    operation["operationId"] = operation_id
    if route.deprecated:
        operation["deprecated"] = route.deprecated
    return operation


def get_openapi_path(
    *,
    route: Any,
    operation_ids: set[str],
    model_name_map: Any,
    field_mapping: Any,
    separate_input_output_schemas: bool = True,
) -> tuple[dict[str, Any], dict[str, Any], dict[str, Any]]:
    from fastrapi.openapi.utils import get_openapi

    spec = get_openapi(
        title="",
        version="",
        routes=[route],
        separate_input_output_schemas=separate_input_output_schemas,
    )
    components = spec.get("components", {})
    path = spec.get("paths", {}).get(_path_format(route), {})
    if operation_ids is not None:
        for operation in path.values():
            if isinstance(operation, dict) and "operationId" in operation:
                operation_ids.add(operation["operationId"])
    return path, components.get("securitySchemes", {}), components.get("schemas", {})
