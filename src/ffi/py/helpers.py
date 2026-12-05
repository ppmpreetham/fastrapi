import abc
import datetime
import importlib
import re
from collections import defaultdict, deque
from collections.abc import Callable
from contextlib import AsyncExitStack, asynccontextmanager
from decimal import Decimal
from enum import Enum
from ipaddress import (
    IPv4Address,
    IPv4Interface,
    IPv4Network,
    IPv6Address,
    IPv6Interface,
    IPv6Network,
)
from pathlib import Path
from types import GeneratorType
from typing import Any
from uuid import UUID

import anyio
import anyio.to_thread
from pydantic import AnyUrl, NameEmail, PydanticSchemaGenerationError, SecretBytes, SecretStr
from pydantic.fields import FieldInfo
from pydantic.main import IncEx
from pydantic_core import PydanticUndefined, Url
from starlette.concurrency import run_in_threadpool
from starlette.requests import HTTPConnection

from fastrapi._compat.shared import annotation_is_pydantic_v1, is_pydantic_v1_model_instance
from fastrapi._compat.v2 import ModelField


def install_lazy_attributes(module, sources, listed):
    """Imports each attribute of `module` from its source module on first use.

    Some Starlette modules warn when they are imported, so importing fastrapi must not import them.
    When `listed` is false, the names stay out of `dir()` and `vars()`, like names that FastAPI
    does not have.
    """

    def __getattr__(name):
        try:
            source = sources[name]
        except KeyError:
            raise AttributeError(f"module {module.__name__!r} has no attribute {name!r}") from None
        value = getattr(importlib.import_module(source), name)
        if listed:
            setattr(module, name, value)
        return value

    def __dir__():
        # like a module that imports the names, `dir()` lists them before their first use.
        return sorted({*vars(module), *sources})

    module.__getattr__ = __getattr__
    if listed:
        module.__dir__ = __dir__


try:
    from pydantic.color import Color
except ImportError:

    class Color:
        pass


try:
    from pydantic_extra_types.color import Color as PyExtraColor
except ImportError:

    class PyExtraColor:
        pass


def get_path_param_names(path):
    return set(re.findall("{(.*?)}", path))


def isoformat(o: datetime.date | datetime.time) -> str:
    return o.isoformat()


def decimal_encoder(dec_value: Decimal) -> int | float:
    exponent = dec_value.as_tuple().exponent
    if isinstance(exponent, int) and exponent >= 0:
        return int(dec_value)
    return float(dec_value)


ENCODERS_BY_TYPE = {
    bytes: lambda o: o.decode(),
    Color: str,
    PyExtraColor: str,
    datetime.date: isoformat,
    datetime.datetime: isoformat,
    datetime.time: isoformat,
    datetime.timedelta: lambda td: td.total_seconds(),
    Decimal: decimal_encoder,
    Enum: lambda o: o.value,
    frozenset: list,
    deque: list,
    GeneratorType: list,
    IPv4Address: str,
    IPv4Interface: str,
    IPv4Network: str,
    IPv6Address: str,
    IPv6Interface: str,
    IPv6Network: str,
    NameEmail: str,
    Path: str,
    re.Pattern: lambda o: o.pattern,
    SecretBytes: str,
    SecretStr: str,
    set: list,
    UUID: str,
    Url: str,
    AnyUrl: str,
}


def generate_encoders_by_class_tuples(
    type_encoder_map: dict[Any, Callable[[Any], Any]],
) -> dict[Callable[[Any], Any], tuple[Any, ...]]:
    encoders_by_class_tuples = defaultdict(tuple)
    for type_, encoder in type_encoder_map.items():
        encoders_by_class_tuples[encoder] += (type_,)
    return encoders_by_class_tuples


encoders_by_class_tuples = generate_encoders_by_class_tuples(ENCODERS_BY_TYPE)


def _async_lifespan(factory):
    import inspect
    from contextlib import contextmanager

    if inspect.isasyncgenfunction(factory):
        return asynccontextmanager(factory)
    if inspect.isgeneratorfunction(factory):
        sync_factory = contextmanager(factory)

        @asynccontextmanager
        async def wrapped(app):
            with sync_factory(app) as state:
                yield state

        return wrapped
    return factory


def merge_lifespan_context(original, nested):
    original = _async_lifespan(original)
    nested = _async_lifespan(nested)

    @asynccontextmanager
    async def merged_lifespan(app):
        async with original(app) as maybe_original_state:
            async with nested(app) as maybe_nested_state:
                if maybe_nested_state is None and maybe_original_state is None:
                    yield None
                else:
                    yield {**(maybe_nested_state or {}), **(maybe_original_state or {})}

    return merged_lifespan


async def _run_handlers(handlers):
    import inspect

    for handler in handlers or []:
        result = handler()
        if inspect.isawaitable(result):
            await result


def handlers_lifespan(on_startup, on_shutdown):
    @asynccontextmanager
    async def lifespan(app):
        await _run_handlers(on_startup)
        yield None
        await _run_handlers(on_shutdown)

    return lifespan


class _DefaultLifespan:
    """The lifespan of a router without one: it runs the `on_startup` and `on_shutdown` handlers, as in FastAPI."""

    def __init__(self, router):
        self._router = router

    async def __aenter__(self):
        await _run_handlers(self._router.on_startup)

    async def __aexit__(self, *exc_info):
        await _run_handlers(self._router.on_shutdown)

    def __call__(self, app):
        return self


_endpoint_context_cache = {}


def extract_endpoint_context(func):
    """FastAPI's `_extract_endpoint_context`: the file, line and name of an endpoint, cached by id."""
    import inspect

    func_id = id(func)
    if func_id in _endpoint_context_cache:
        return _endpoint_context_cache[func_id]
    try:
        ctx = {}
        if (source_file := inspect.getsourcefile(func)) is not None:
            ctx["file"] = source_file
        if (line_number := inspect.getsourcelines(func)[1]) is not None:
            ctx["line"] = line_number
        if (func_name := getattr(func, "__name__", None)) is not None:
            ctx["function"] = func_name
    except Exception:
        ctx = {}
    _endpoint_context_cache[func_id] = ctx
    return ctx


def request_endpoint(endpoint):
    import inspect

    from fastrapi import Request

    if inspect.iscoroutinefunction(endpoint):

        async def route(request: Request):
            return await endpoint(request)

    else:

        def route(request: Request):
            return endpoint(request)

    route.__name__ = getattr(endpoint, "__name__", "route")
    route.__doc__ = endpoint.__doc__
    return route


class SecurityBase(abc.ABC):
    pass


def _not_authenticated(headers):
    from fastrapi.exceptions import HTTPException

    return HTTPException(status_code=401, detail="Not authenticated", headers=headers)


class APIKeyBase(SecurityBase):
    def __init__(self, location, name, description, scheme_name, auto_error):
        from fastrapi.openapi.models import APIKey

        self.auto_error = auto_error
        self.model = APIKey(**{"in": location}, name=name, description=description)
        self.scheme_name = scheme_name or self.__class__.__name__

    def make_not_authenticated_error(self):
        return _not_authenticated({"WWW-Authenticate": "APIKey"})

    def check_api_key(self, api_key):
        if not api_key:
            if self.auto_error:
                raise self.make_not_authenticated_error()
            return None
        return api_key


class HTTPBase(SecurityBase):
    def __init__(self, *, scheme, scheme_name=None, description=None, auto_error=True):
        from fastrapi.openapi.models import HTTPBase as HTTPBaseModel

        self.model = HTTPBaseModel(scheme=scheme, description=description)
        self.scheme_name = scheme_name or self.__class__.__name__
        self.auto_error = auto_error

    def make_authenticate_headers(self):
        return {"WWW-Authenticate": self.model.scheme.title()}

    def make_not_authenticated_error(self):
        return _not_authenticated(self.make_authenticate_headers())

    # the credentials class is native: `register_security` adds it to this module.
    async def __call__(self, request: HTTPConnection) -> "HTTPAuthorizationCredentials | None":
        scheme, _, credentials = (request.headers.get("Authorization") or "").partition(" ")
        if not (scheme and credentials.strip()):
            if self.auto_error:
                raise self.make_not_authenticated_error()
            return None
        return HTTPAuthorizationCredentials(scheme=scheme, credentials=credentials.strip())


class AsyncExitStackMiddleware:
    def __init__(self, app, context_name="fastapi_middleware_astack"):
        self.app = app
        self.context_name = context_name

    async def __call__(self, scope, receive, send):
        async with AsyncExitStack() as stack:
            scope[self.context_name] = stack
            await self.app(scope, receive, send)


_invalid_args_message = (
    "Invalid args for response field! Hint: "
    "check that {type_} is a valid Pydantic field type. "
    "If you are using a return type annotation that is not a valid Pydantic "
    "field (e.g. Union[Response, dict, None]) you can disable generating the "
    "response model from the type annotation with the path operation decorator "
    "parameter response_model=None. Read more: "
    "https://fastapi.tiangolo.com/tutorial/response-model/"
)


def create_model_field(name, type_, default=PydanticUndefined, field_info=None, alias=None, mode="validation"):
    from fastrapi.exceptions import FastAPIError, PydanticV1NotSupportedError

    if annotation_is_pydantic_v1(type_):
        raise PydanticV1NotSupportedError(f"pydantic.v1 models are no longer supported by FastAPI. Please update the response model {type_!r}.")
    field_info = field_info or FieldInfo(annotation=type_, default=default, alias=alias)
    try:
        return ModelField(mode=mode, name=name, field_info=field_info)
    except PydanticSchemaGenerationError:
        raise FastAPIError(_invalid_args_message.format(type_=type_)) from None


def docs_routes(app, openapi_path, docs_path, oauth2_redirect_path, redoc_path):
    """The routes FastAPI adds in `setup()`: the paths are fixed at init, the handlers read the app."""
    from starlette.routing import Route

    from fastrapi.openapi.docs import get_redoc_html, get_swagger_ui_html, get_swagger_ui_oauth2_redirect_html
    from fastrapi.responses import JSONResponse

    if not openapi_path:
        return []

    def openapi_url(request):
        return request.scope.get("root_path", "").rstrip("/") + app.openapi_url

    async def openapi(request):
        return JSONResponse(app.openapi())

    async def swagger_ui_html(request):
        root = request.scope.get("root_path", "").rstrip("/")
        redirect = app.swagger_ui_oauth2_redirect_url
        return get_swagger_ui_html(
            openapi_url=openapi_url(request),
            title=f"{app.title} - Swagger UI",
            oauth2_redirect_url=root + redirect if redirect else None,
            init_oauth=app.swagger_ui_init_oauth,
            swagger_ui_parameters=app.swagger_ui_parameters,
        )

    async def swagger_ui_redirect(request):
        return get_swagger_ui_oauth2_redirect_html()

    async def redoc_html(request):
        return get_redoc_html(openapi_url=openapi_url(request), title=f"{app.title} - ReDoc")

    routes = [Route(openapi_path, openapi, include_in_schema=False)]
    if docs_path:
        routes.append(Route(docs_path, swagger_ui_html, include_in_schema=False))
    if oauth2_redirect_path:
        routes.append(Route(oauth2_redirect_path, swagger_ui_redirect, include_in_schema=False))
    if redoc_path:
        routes.append(Route(redoc_path, redoc_html, include_in_schema=False))
    return routes


async def asgi_call(self, scope, receive, send):
    # like FastAPI's and Starlette's `__call__`, the scope gets the app and its `root_path`.
    if self.root_path:
        scope["root_path"] = self.root_path
    scope["app"] = self
    stack = self._middleware_stack_override
    await (self._asgi if stack is None else stack)(scope, receive, send)


@asynccontextmanager
async def contextmanager_in_threadpool(cm):
    exit_limiter = anyio.CapacityLimiter(1)
    try:
        yield await run_in_threadpool(cm.__enter__)
    except Exception as e:
        ok = bool(
            await anyio.to_thread.run_sync(
                cm.__exit__, type(e), e, e.__traceback__, limiter=exit_limiter
            )
        )
        if not ok:
            raise e
    else:
        await anyio.to_thread.run_sync(
            cm.__exit__, None, None, None, limiter=exit_limiter
        )


def route_decorator(add_route, path, methods, name, include_in_schema):
    def decorator(func):
        add_route(path, func, methods=methods, name=name, include_in_schema=include_in_schema)
        return func

    return decorator
