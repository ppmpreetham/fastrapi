import dataclasses
import inspect
from contextlib import asynccontextmanager, contextmanager
from types import UnionType
from typing import Any, Callable, Literal, Optional, Sequence, Union, get_args, get_origin

from pydantic import BaseModel, create_model
from pydantic_core import PydanticUndefined
from starlette.background import BackgroundTasks as StarletteBackgroundTasks
from starlette.concurrency import run_in_threadpool
from starlette.requests import HTTPConnection, Request
from starlette.responses import Response as StarletteResponse
from starlette.websockets import WebSocket


@dataclasses.dataclass
class Dependant:
    path_params: list = dataclasses.field(default_factory=list)
    query_params: list = dataclasses.field(default_factory=list)
    header_params: list = dataclasses.field(default_factory=list)
    cookie_params: list = dataclasses.field(default_factory=list)
    body_params: list = dataclasses.field(default_factory=list)
    dependencies: list = dataclasses.field(default_factory=list)
    name: Optional[str] = None
    call: Optional[Callable[..., Any]] = None
    request_param_name: Optional[str] = None
    websocket_param_name: Optional[str] = None
    http_connection_param_name: Optional[str] = None
    response_param_name: Optional[str] = None
    background_tasks_param_name: Optional[str] = None
    security_scopes_param_name: Optional[str] = None
    own_oauth_scopes: Optional[list] = None
    parent_oauth_scopes: Optional[list] = None
    use_cache: bool = True
    path: Optional[str] = None
    scope: Optional[Literal["function", "request"]] = None

    # The four properties below are the rules of FastAPI's public `Dependant`. They stay in Python because
    # this tree is a different data model from the Rust route plan (`fastrapi-routing`, `dependencies/`): the
    # cache key here is FastAPI's public tuple of the callable, the scopes and the scope name, and callers of
    # `solve_dependencies` can read and fill `dependency_cache` with it. The Rust plan has one node for each
    # key and no run-time cache, and its key holds an object address and string scopes only. A registered
    # route never uses this code. Change the two together: the Rust owners are `CacheKey` in `node.rs`, and
    # `oauth_scopes` and `extract_and_flatten` in `plan.rs`.
    @property
    def oauth_scopes(self):
        scopes = list(self.parent_oauth_scopes or [])
        scopes.extend(scope for scope in self.own_oauth_scopes or [] if scope not in scopes)
        return scopes

    @property
    def uses_scopes(self):
        from fastrapi.params import _unwrapped_call
        from fastrapi.security.base import SecurityBase

        return bool(
            self.own_oauth_scopes
            or self.security_scopes_param_name is not None
            or isinstance(_unwrapped_call(self.call), SecurityBase)
            or any(sub.uses_scopes for sub in self.dependencies)
        )

    @property
    def computed_scope(self):
        from fastrapi.params import is_async_gen_callable, is_gen_callable

        if self.scope:
            return self.scope
        if is_gen_callable(self.call) or is_async_gen_callable(self.call):
            return "request"
        return None

    @property
    def cache_key(self):
        scopes = tuple(sorted(set(self.oauth_scopes))) if self.uses_scopes else ()
        return (self.call, scopes, self.computed_scope or "")


@dataclasses.dataclass
class SecurityRequirement:
    security_scheme: Any
    scopes: Optional[Sequence[str]] = None


@dataclasses.dataclass
class SolvedDependency:
    values: dict
    errors: list
    background_tasks: Optional[StarletteBackgroundTasks]
    response: StarletteResponse
    dependency_cache: dict


def _subclass(value, *classes):
    return inspect.isclass(value) and any(issubclass(value, cls) for cls in classes)


def _fastrapi():
    import fastrapi
    import fastrapi.params
    import fastrapi.security

    return fastrapi


def _model_field(field_info, name, mode="validation"):
    from fastrapi._helpers import ModelField

    return ModelField(field_info=field_info, name=name, mode=mode)


def get_dependant(*, path, call, name=None, own_oauth_scopes=None, parent_oauth_scopes=None, use_cache=True, scope=None):
    from fastrapi.dependencies.utils import analyze_param, get_path_param_names, get_typed_signature

    dependant = Dependant(
        call=call,
        name=name,
        path=path,
        use_cache=use_cache,
        scope=scope,
        own_oauth_scopes=own_oauth_scopes,
        parent_oauth_scopes=parent_oauth_scopes,
    )
    current_scopes = (parent_oauth_scopes or []) + (own_oauth_scopes or [])
    path_param_names = get_path_param_names(path)
    for param_name, param in get_typed_signature(call).parameters.items():
        details = analyze_param(
            param_name=param_name,
            annotation=param.annotation,
            value=param.default,
            path_param_names=path_param_names,
        )
        if details.depends is not None:
            scopes = list(getattr(details.depends, "scopes", None) or [])
            dependant.dependencies.append(
                get_dependant(
                    path=path,
                    call=details.depends.dependency,
                    name=param_name,
                    own_oauth_scopes=scopes,
                    parent_oauth_scopes=current_scopes,
                    use_cache=details.depends.use_cache,
                    scope=getattr(details.depends, "scope", None),
                )
            )
        elif not add_non_field_param_to_dependency(
            param_name=param_name, type_annotation=details.type_annotation, dependant=dependant
        ):
            if isinstance(details.field.field_info, _fastrapi().params.Body):
                dependant.body_params.append(details.field)
            else:
                add_param_to_fields(field=details.field, dependant=dependant)
    return dependant


def add_non_field_param_to_dependency(*, param_name, type_annotation, dependant):
    fastrapi = _fastrapi()
    slots = (
        ("request_param_name", (Request, fastrapi.Request)),
        ("websocket_param_name", (WebSocket, fastrapi.WebSocket)),
        ("http_connection_param_name", (HTTPConnection,)),
        ("response_param_name", (StarletteResponse, fastrapi.Response)),
        ("background_tasks_param_name", (StarletteBackgroundTasks, fastrapi.BackgroundTasks)),
        ("security_scopes_param_name", (fastrapi.security.SecurityScopes,)),
    )
    for slot, classes in slots:
        if _subclass(type_annotation, *classes):
            setattr(dependant, slot, param_name)
            return True
    return None


def add_param_to_fields(*, field, dependant):
    location = getattr(getattr(field.field_info, "in_", None), "value", None)
    target = {
        "path": dependant.path_params,
        "query": dependant.query_params,
        "header": dependant.header_params,
        "cookie": dependant.cookie_params,
    }.get(location)
    assert target is not None, f"non-body parameters must be in path, query, header or cookie: {field.name}"
    target.append(field)


def get_parameterless_sub_dependant(*, depends, path):
    assert callable(depends.dependency), "A parameter-less dependency must have a callable dependency"
    return get_dependant(
        path=path,
        call=depends.dependency,
        scope=getattr(depends, "scope", None),
        own_oauth_scopes=list(getattr(depends, "scopes", None) or []),
    )


def _get_model_type(annotation):
    if get_origin(annotation) in (Union, UnionType):
        args = get_args(annotation)
        if len(args) == 2 and type(None) in args:
            annotation = next(arg for arg in args if arg is not type(None))
    return annotation if _subclass(annotation, BaseModel) else None


def _get_param_model(field):
    from pydantic import Json

    params = _fastrapi().params
    annotation = field.field_info.annotation
    if isinstance(field.field_info, (params.Query, params.Header, params.Cookie)):
        annotation = _get_model_type(annotation)
    is_json = any(type(item) is Json for item in field.field_info.metadata)
    return annotation if _subclass(annotation, BaseModel) and not is_json else None


def _get_flat_fields_from_params(fields):
    from fastrapi._compat import get_cached_model_fields

    flat = []
    for field in fields:
        model = _get_param_model(field)
        if model is None:
            flat.append(field)
        else:
            flat.extend(get_cached_model_fields(model))
    return flat


def _get_param_aliases(field, *, convert_underscores=False):
    # a port of FastAPI's function: (validation alias, request key) pairs in preference order.
    from pydantic import AliasChoices, AliasPath

    alias = getattr(field, "validation_alias", None) or field.alias
    request_alias = alias.replace("_", "-") if convert_underscores and alias == field.name else alias
    validation_alias = field.field_info.validation_alias
    if isinstance(field.field_info, _fastrapi().params.Path) or isinstance(validation_alias, AliasPath):
        return [(alias, request_alias)]
    aliases = [(alias, request_alias)]
    if isinstance(validation_alias, AliasChoices):
        if any(isinstance(choice, AliasPath) for choice in validation_alias.choices):
            return aliases
        aliases = [(choice, choice) for choice in validation_alias.choices]
    config = field.config or {}
    if config.get("validate_by_alias") is False or config.get(
        "validate_by_name", config.get("populate_by_name", False)
    ):
        request_name = field.name.replace("_", "-") if convert_underscores else field.name
        if config.get("validate_by_alias") is False:
            return [(field.name, request_name)]
        if field.name not in [alias for alias, _ in aliases]:
            aliases.append((field.name, request_name))
    return aliases


def get_flat_params(dependant):
    groups = {"path_params": [], "query_params": [], "header_params": [], "cookie_params": []}
    visited = []
    pending = [dependant]
    while pending:
        current = pending.pop()
        if current.cache_key in visited:
            continue
        visited.append(current.cache_key)
        for group, fields in groups.items():
            fields.extend(getattr(current, group))
        pending.extend(reversed(current.dependencies))
    return [field for fields in groups.values() for field in _get_flat_fields_from_params(fields)]


def _flat_body_params(dependant):
    body = list(dependant.body_params)
    for sub in dependant.dependencies:
        body.extend(field for field in _flat_body_params(sub) if field not in body)
    return body


def should_embed_body_fields(fields):
    if not fields:
        return False
    if len({field.name for field in fields}) > 1:
        return True
    first = fields[0].field_info
    form = isinstance(first, _fastrapi().params.Form)
    return bool(getattr(first, "embed", None)) or (form and not _subclass(first.annotation, BaseModel))


def get_body_field(*, dependant, name):
    fields = _flat_body_params(dependant)
    if not fields:
        return None
    if not should_embed_body_fields(fields):
        return fields[0]
    model = create_model(name, **{field.alias: (field.field_info.annotation, field.field_info) for field in fields})
    required = any(field.field_info.is_required() for field in fields)
    body_class = type(fields[0].field_info) if isinstance(fields[0].field_info, _fastrapi().params.Form) else _fastrapi().params.Body
    info = body_class(annotation=model, default=PydanticUndefined if required else None)
    return _model_field(info, "body")


def route_dependant(route):
    dependant = get_dependant(path=route.path_format, call=route.endpoint, scope="function")
    for depends in reversed(route.dependencies or []):
        dependant.dependencies.insert(0, get_parameterless_sub_dependant(depends=depends, path=route.path_format))
    return dependant


def route_body_field(route):
    return get_body_field(dependant=route.dependant, name=f"Body_{route.unique_id}")


def route_response_field(route):
    from fastrapi._helpers import create_model_field

    model = route.response_model
    if model is None or isinstance(model, type(None)) or getattr(model, "value", model) is None:
        return None
    return create_model_field(name=f"Response_{route.unique_id}", type_=getattr(model, "value", model), mode="serialization")


def request_params_to_args(fields, received_params):
    values, errors = {}, []
    getlist = getattr(received_params, "getlist", None)
    for field in fields:
        alias = field.alias
        sequence = get_origin(field.field_info.annotation) in (list, set, tuple, frozenset)
        value = getlist(alias) if sequence and getlist else received_params.get(alias)
        location = getattr(getattr(field.field_info, "in_", None), "value", "query")
        loc = (location, alias)
        if value is None or value == []:
            if field.field_info.is_required():
                errors.append({"type": "missing", "loc": loc, "msg": "Field required", "input": None})
            else:
                values[field.name] = field.get_default()
            continue
        validated, field_errors = field.validate(value, values, loc=loc)
        if field_errors:
            errors.extend(field_errors)
        else:
            values[field.name] = validated
    return values, errors


async def request_body_to_args(body_fields, received_body, embed_body_fields):
    assert body_fields, "request_body_to_args() should be called with fields"
    values, errors = {}, []
    single = len(body_fields) == 1 and not embed_body_fields
    for field in body_fields:
        loc = ("body",) if single else ("body", field.alias)
        value = received_body if single else (received_body or {}).get(field.alias)
        if value is None:
            if field.field_info.is_required():
                errors.append({"type": "missing", "loc": loc, "msg": "Field required", "input": None})
            else:
                values[field.name] = field.get_default()
            continue
        validated, field_errors = field.validate(value, values, loc=loc)
        if field_errors:
            errors.extend(field_errors)
        else:
            values[field.name] = validated
    return values, errors


async def _call_dependency(call, values, stack):
    from fastrapi.params import is_async_gen_callable, is_coroutine_callable, is_gen_callable

    # `_sync_resolve` is the Rust rule of the route plan. Rust adds it to this module when it loads it.
    call = _sync_resolve(call)
    if is_async_gen_callable(call):
        return await stack.enter_async_context(asynccontextmanager(call)(**values))
    if is_gen_callable(call):
        from fastrapi._helpers import contextmanager_in_threadpool

        return await stack.enter_async_context(contextmanager_in_threadpool(contextmanager(call)(**values)))
    if is_coroutine_callable(call):
        return await call(**values)
    return await run_in_threadpool(call, **values)


async def solve_dependencies(
    *,
    request,
    dependant,
    body=PydanticUndefined,
    background_tasks=None,
    response=None,
    dependency_overrides_provider=None,
    dependency_cache=None,
    async_exit_stack,
    embed_body_fields,
    _uses_scopes_cache=None,
):
    fastrapi = _fastrapi()
    values, errors = {}, []
    if response is None:
        response = StarletteResponse()
        del response.headers["content-length"]
        response.status_code = None
    cache = {} if dependency_cache is None else dependency_cache
    overrides = getattr(dependency_overrides_provider, "dependency_overrides", None) or {}
    for sub in dependant.dependencies:
        call = overrides.get(sub.call, sub.call)
        used = sub
        if call is not sub.call:
            # like FastAPI, the override gets all the scopes of the dependency as its parent scopes.
            used = get_dependant(
                path=sub.path,
                call=call,
                name=sub.name,
                parent_oauth_scopes=sub.oauth_scopes,
                scope=sub.scope,
            )
        solved = await solve_dependencies(
            request=request,
            dependant=used,
            body=body,
            background_tasks=background_tasks,
            response=response,
            dependency_overrides_provider=dependency_overrides_provider,
            dependency_cache=cache,
            async_exit_stack=async_exit_stack,
            embed_body_fields=embed_body_fields,
        )
        background_tasks = solved.background_tasks
        if solved.errors:
            errors.extend(solved.errors)
            continue
        # like FastAPI, the cache key is the key of the dependency, not of its override.
        key = sub.cache_key
        if sub.use_cache and key in cache:
            value = cache[key]
        else:
            value = await _call_dependency(call, solved.values, async_exit_stack)
            # like FastAPI, a `use_cache=False` dependency does not replace the cached value.
            cache.setdefault(key, value)
        if sub.name is not None:
            values[sub.name] = value
    sources = (
        (dependant.path_params, request.path_params),
        (dependant.query_params, request.query_params),
        (dependant.header_params, request.headers),
        (dependant.cookie_params, request.cookies),
    )
    for fields, received in sources:
        param_values, param_errors = request_params_to_args(fields, received)
        values.update(param_values)
        errors.extend(param_errors)
    if dependant.body_params:
        body_values, body_errors = await request_body_to_args(
            dependant.body_params, None if body is PydanticUndefined else body, embed_body_fields
        )
        values.update(body_values)
        errors.extend(body_errors)
    if dependant.request_param_name and isinstance(request, Request):
        values[dependant.request_param_name] = request
    if dependant.websocket_param_name and isinstance(request, WebSocket):
        values[dependant.websocket_param_name] = request
    if dependant.http_connection_param_name:
        values[dependant.http_connection_param_name] = request
    if dependant.background_tasks_param_name:
        background_tasks = background_tasks if background_tasks is not None else fastrapi.BackgroundTasks()
        values[dependant.background_tasks_param_name] = background_tasks
    if dependant.response_param_name:
        values[dependant.response_param_name] = response
    if dependant.security_scopes_param_name:
        values[dependant.security_scopes_param_name] = fastrapi.security.SecurityScopes(scopes=dependant.oauth_scopes)
    return SolvedDependency(values, errors, background_tasks, response, cache)


async def serialize_response(
    *,
    field=None,
    response_content,
    include=None,
    exclude=None,
    by_alias=True,
    exclude_unset=False,
    exclude_defaults=False,
    exclude_none=False,
    is_coroutine=True,
    endpoint_ctx=None,
    dump_json=False,
):
    from fastrapi.encoders import jsonable_encoder
    from fastrapi.exceptions import ResponseValidationError

    if field is None:
        return jsonable_encoder(response_content)
    if is_coroutine:
        value, errors = field.validate(response_content, {}, loc=("response",))
    else:
        value, errors = await run_in_threadpool(field.validate, response_content, {}, loc=("response",))
    if errors:
        raise ResponseValidationError(errors=errors, body=response_content)
    serializer = field.serialize_json if dump_json else field.serialize
    return serializer(
        value,
        include=include,
        exclude=exclude,
        by_alias=by_alias,
        exclude_unset=exclude_unset,
        exclude_defaults=exclude_defaults,
        exclude_none=exclude_none,
    )


async def run_endpoint_function(*, dependant, values, is_coroutine):
    assert dependant.call is not None, "dependant.call must be a function"
    if is_coroutine:
        return await dependant.call(**values)
    return await run_in_threadpool(dependant.call, **values)


def _is_json_request(request, strict_content_type):
    """FastAPI's content type check: a JSON type, or no type when the route is not strict."""
    import email.message

    content_type = request.headers.get("content-type")
    if not content_type:
        return not strict_content_type
    message = email.message.Message()
    message["content-type"] = content_type
    subtype = message.get_content_subtype()
    return message.get_content_maintype() == "application" and (subtype == "json" or subtype.endswith("+json"))


def get_request_handler(
    dependant,
    body_field=None,
    status_code=None,
    response_class=None,
    response_field=None,
    response_model_include=None,
    response_model_exclude=None,
    response_model_by_alias=True,
    response_model_exclude_unset=False,
    response_model_exclude_defaults=False,
    response_model_exclude_none=False,
    dependency_overrides_provider=None,
    embed_body_fields=False,
    strict_content_type=True,
    stream_item_field=None,
    is_json_stream=False,
):
    from contextlib import AsyncExitStack

    from fastrapi.exceptions import RequestValidationError
    from fastrapi.responses import JSONResponse

    from fastrapi.params import is_coroutine_callable

    response_class = getattr(response_class, "value", response_class) or JSONResponse
    strict_content_type = getattr(strict_content_type, "value", strict_content_type)
    is_coroutine = is_coroutine_callable(dependant.call)

    async def app(request):
        body = PydanticUndefined
        if body_field is not None:
            raw = await request.body()
            if raw:
                form = isinstance(body_field.field_info, _fastrapi().params.Form)
                if form:
                    body = await request.form()
                elif _is_json_request(request, strict_content_type):
                    body = await request.json()
                else:
                    body = raw
        async with AsyncExitStack() as stack:
            solved = await solve_dependencies(
                request=request,
                dependant=dependant,
                body=body,
                dependency_overrides_provider=dependency_overrides_provider,
                async_exit_stack=stack,
                embed_body_fields=embed_body_fields,
            )
            if solved.errors:
                raise RequestValidationError(solved.errors, body=None if body is PydanticUndefined else body)
            content = await run_endpoint_function(dependant=dependant, values=solved.values, is_coroutine=is_coroutine)
            if isinstance(content, (StarletteResponse, _fastrapi().Response)):
                return content
            serialized = await serialize_response(
                field=response_field,
                response_content=content,
                include=response_model_include,
                exclude=response_model_exclude,
                by_alias=response_model_by_alias,
                exclude_unset=response_model_exclude_unset,
                exclude_defaults=response_model_exclude_defaults,
                exclude_none=response_model_exclude_none,
                is_coroutine=is_coroutine,
            )
            arguments = {"background": solved.background_tasks}
            code = solved.response.status_code or status_code
            if code is not None:
                arguments["status_code"] = code
            response = response_class(serialized, **arguments)
            response.headers.raw.extend(solved.response.headers.raw)
            return response

    return app


def get_websocket_app(dependant, dependency_overrides_provider=None, embed_body_fields=False):
    from contextlib import AsyncExitStack

    from fastrapi.exceptions import WebSocketRequestValidationError

    async def app(websocket):
        async with AsyncExitStack() as stack:
            solved = await solve_dependencies(
                request=websocket,
                dependant=dependant,
                dependency_overrides_provider=dependency_overrides_provider,
                async_exit_stack=stack,
                embed_body_fields=embed_body_fields,
            )
            if solved.errors:
                raise WebSocketRequestValidationError(solved.errors)
            assert dependant.call is not None, "dependant.call must be a function"
            await dependant.call(**solved.values)

    return app


def get_fields_from_routes(routes):
    fields = []
    for route in routes:
        if not getattr(route, "include_in_schema", False) or getattr(route, "dependant", None) is None:
            continue
        if route.body_field is not None:
            fields.append(route.body_field)
        if route.response_field is not None:
            fields.append(route.response_field)
        if route.callbacks:
            fields.extend(get_fields_from_routes(route.callbacks))
        fields.extend(get_flat_params(route.dependant))
    return fields


def get_openapi_operation_request_body(
    *,
    body_field,
    model_name_map,
    field_mapping,
    separate_input_output_schemas=True,
):
    # a port of FastAPI's function: a field missing from `field_mapping` raises `KeyError`.
    from fastrapi._compat import ModelField, get_schema_from_model_field
    from fastrapi.encoders import jsonable_encoder
    from fastrapi.params import _Unset

    if not body_field:
        return None
    assert isinstance(body_field, ModelField)
    body_schema = get_schema_from_model_field(
        field=body_field,
        model_name_map=model_name_map,
        field_mapping=field_mapping,
        separate_input_output_schemas=separate_input_output_schemas,
    )
    field_info = body_field.field_info
    request_media_type = field_info.media_type
    required = body_field.field_info.is_required()
    request_body_oai = {}
    if required:
        request_body_oai["required"] = required
    request_media_content = {"schema": body_schema}
    if field_info.openapi_examples:
        request_media_content["examples"] = jsonable_encoder(field_info.openapi_examples)
    elif field_info.example is not _Unset:
        request_media_content["example"] = jsonable_encoder(field_info.example)
    request_body_oai["content"] = {request_media_type: request_media_content}
    return request_body_oai


__all__ = [name for name in dir() if not name.startswith("_") and name not in {"Any", "Callable", "Literal", "Optional", "Sequence", "get_origin"}]
