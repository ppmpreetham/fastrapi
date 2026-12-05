import contextvars
from collections.abc import Callable, Iterator, MutableMapping
from contextlib import AbstractContextManager, contextmanager, nullcontext
from dataclasses import dataclass, field
from time import time_ns
from typing import Any

from opentelemetry import context as otel_context
from opentelemetry import trace
from opentelemetry._logs import Logger, SeverityNumber
from opentelemetry.context import Context
from opentelemetry.trace import Span, StatusCode, Tracer
from starlette.exceptions import HTTPException, WebSocketException
from starlette.websockets import WebSocketDisconnect

from fastrapi.exceptions import RequestValidationError, WebSocketRequestValidationError
from fastrapi.telemetry._types import TelemetryConfig as TelemetryConfig
from fastrapi.telemetry._types import TelemetryData as TelemetryData

_HTTP_METHODS = frozenset({"CONNECT", "DELETE", "GET", "HEAD", "OPTIONS", "PATCH", "POST", "PUT", "QUERY", "TRACE"})
_DEFERRED_PROVIDERS = frozenset(
    {
        ("opentelemetry.trace", "ProxyTracerProvider"),
        ("opentelemetry.metrics._internal", "_ProxyMeterProvider"),
        ("opentelemetry._logs._internal", "ProxyLoggerProvider"),
    }
)



@dataclass(kw_only=True)
class _RequestTelemetry:
    span: Span | None
    span_method: str
    tracer: Tracer | None = None
    logger: Logger | None = None
    route: str | None = None
    status_code: int | None = None
    data: TelemetryData | None = field(default_factory=TelemetryData)
    _mount_prefix: str = ""
    _exceptions: list[BaseException] = field(default_factory=list, repr=False)


_REQUEST_TELEMETRY_KEY = otel_context.create_key("fastapi.request")
_NO_OPERATION = nullcontext()


def _get_request_telemetry(context: Context | None = None) -> _RequestTelemetry | None:
    value = otel_context.get_value(_REQUEST_TELEMETRY_KEY, context)
    return value if isinstance(value, _RequestTelemetry) else None


def get_telemetry_data(context: Context | None = None) -> TelemetryData | None:
    """Read local FastAPI data from an OpenTelemetry context.

    Defaults to the current context. Log processors can pass `record.context`.
    Read the data synchronously while FastAPI handles the request or connection.
    After it finishes, this returns `None`, including for retained contexts.
    This data is not automatically added to exported spans or logs.
    """
    request_telemetry = _get_request_telemetry(context)
    return request_telemetry.data if request_telemetry is not None else None


def _validation_failed(exc: RequestValidationError | WebSocketRequestValidationError) -> None:
    request_telemetry = _get_request_telemetry()
    if request_telemetry is None:
        return
    if request_telemetry.data is not None:
        if isinstance(exc, RequestValidationError):
            request_telemetry.data.body = exc.body
        request_telemetry.data.errors = exc.errors()
    if request_telemetry.logger is not None:
        attributes: dict[str, Any] = {"fastapi.validation.error_count": len(exc.errors())}
        if request_telemetry.route is not None:
            attributes["http.route"] = request_telemetry.route
        request_telemetry.logger.emit(
            event_name="fastapi.validation.failed",
            timestamp=time_ns(),
            severity_number=SeverityNumber.WARN,
            severity_text="WARN",
            body="Request validation failed",
            attributes=attributes,
        )


def _exception_type(exc: BaseException) -> str:
    cls = type(exc)
    if cls.__module__ == "builtins":
        return cls.__qualname__
    # fastrapi reports its own classes with the FastAPI module names, as FastAPI does.
    package, dot, rest = cls.__module__.partition(".")
    module = f"fastapi{dot}{rest}" if package == "fastrapi" else cls.__module__
    return f"{module}.{cls.__qualname__}"


def _normal_websocket_disconnect(exc: BaseException) -> bool:
    return isinstance(exc, WebSocketDisconnect) and exc.code in (1000, 1001)


def _operation(*, name: str, function: Callable[..., Any] | None = None) -> AbstractContextManager[None]:
    request_telemetry = _get_request_telemetry()
    if request_telemetry is None or request_telemetry.tracer is None:
        return _NO_OPERATION
    return _traced_operation(request_telemetry=request_telemetry, name=name, function=function)


@contextmanager
def _traced_operation(*, request_telemetry: _RequestTelemetry, name: str, function: Callable[..., Any] | None) -> Iterator[None]:
    assert request_telemetry.tracer is not None
    with request_telemetry.tracer.start_as_current_span(
        f"fastapi.{name}",
        attributes=_operation_attributes(function),
        record_exception=False,
        set_status_on_exception=False,
    ) as span:
        try:
            yield
        except Exception as exc:
            expected = (HTTPException, RequestValidationError, WebSocketException, WebSocketRequestValidationError)
            if name == "background_task" or (not isinstance(exc, expected) and not _normal_websocket_disconnect(exc)):
                span.set_attribute("error.type", _exception_type(exc))
                span.set_status(StatusCode.ERROR)
            raise


def _run_sync_endpoint(*, function: Callable[..., Any], arguments: dict[str, Any]) -> Any:
    with _operation(name="endpoint", function=function):
        return function(**arguments)


def _route_selected(*, scope: MutableMapping[str, Any], path: str | None, mount: bool = False) -> None:
    request_telemetry = scope.get("fastapi.telemetry")
    if not isinstance(request_telemetry, _RequestTelemetry) or path is None:
        return
    # Mount's path_format ends in /{path}. The child contributes its own path.
    if mount:
        path = path.removesuffix("/{path}")
        request_telemetry._mount_prefix += path
        request_telemetry.route = request_telemetry._mount_prefix + "/{path}"
    else:
        request_telemetry.route = request_telemetry._mount_prefix + path
    if request_telemetry.span is not None:
        request_telemetry.span.set_attribute("http.route", request_telemetry.route)
        request_telemetry.span.update_name(f"{request_telemetry.span_method} {request_telemetry.route}")


def _operation_attributes(function: Callable[..., Any] | None) -> dict[str, str]:
    if function is None:
        return {}
    module = getattr(function, "__module__", type(function).__module__)
    qualname = getattr(function, "__qualname__", type(function).__qualname__)
    return {"code.function.name": f"{module}.{qualname}"}


def start_operation(context: contextvars.Context, name: str, function: Callable[..., Any] | None) -> tuple[Span, Context] | None:
    """Opens a `fastapi.{name}` span and makes it current in the request's context."""

    def start() -> tuple[Span, Context] | None:
        request_telemetry = _get_request_telemetry()
        if request_telemetry is None or request_telemetry.tracer is None:
            return None
        previous = otel_context.get_current()
        span = request_telemetry.tracer.start_span(f"fastapi.{name}", attributes=_operation_attributes(function))
        otel_context.attach(trace.set_span_in_context(span))
        return span, previous

    return context.run(start)


def finish_operation(context: contextvars.Context, name: str, operation: tuple[Span, Context], error: BaseException | None) -> None:
    span, previous = operation
    if name == "dependencies" and isinstance(error, (RequestValidationError, WebSocketRequestValidationError)):
        context.run(_validation_failed, error)
    expected = (HTTPException, RequestValidationError, WebSocketException, WebSocketRequestValidationError)
    if isinstance(error, Exception) and (name == "background_task" or (not isinstance(error, expected) and not _normal_websocket_disconnect(error))):
        span.set_attribute("error.type", _exception_type(error))
        span.set_status(StatusCode.ERROR)
    span.end()
    context.run(otel_context.attach, previous)


def _unconfigured(provider: Any) -> bool:
    cls = type(provider)
    return (cls.__module__, cls.__name__) in _DEFERRED_PROVIDERS

