import contextvars
import os
from collections.abc import Callable, MutableMapping
from time import perf_counter, time_ns
from typing import Any
from urllib.parse import parse_qsl, urlencode, urlsplit

from opentelemetry import _logs, metrics, propagate, trace
from opentelemetry import context as otel_context
from opentelemetry._logs import SeverityNumber
from opentelemetry.metrics import Histogram, UpDownCounter
from opentelemetry.propagators.textmap import Getter
from opentelemetry.trace import Span, SpanKind, StatusCode
from starlette.datastructures import Headers

import fastrapi
from fastrapi.logger import logger
from fastrapi.telemetry._api import (
    _HTTP_METHODS,
    _REQUEST_TELEMETRY_KEY,
    TelemetryConfig,
    _exception_type,
    _normal_websocket_disconnect,
    _RequestTelemetry,
    _unconfigured,
)
from fastrapi.telemetry._runtime import _configure_from_environment

_DURATION_BUCKETS = (0.005, 0.01, 0.025, 0.05, 0.075, 0.1, 0.25, 0.5, 0.75, 1.0, 2.5, 5.0, 7.5, 10.0)
_SCHEMA_URL = "https://opentelemetry.io/schemas/1.44.0"
_SENSITIVE_QUERY_PARAMETERS = frozenset({"X-Amz-Signature", "X-Amz-Credential", "X-Amz-Security-Token", "sig", "X-Goog-Signature"})


class _HeadersGetter(Getter[Headers]):
    def get(self, carrier: Headers, key: str) -> list[str] | None:
        values = carrier.getlist(key)
        if not values:
            return None
        if key.lower() == "baggage":
            return [",".join(values)]
        return values

    def keys(self, carrier: Headers) -> list[str]:
        return carrier.keys()


_HEADERS_GETTER = _HeadersGetter()


def _exception(*, scope: MutableMapping[str, Any], request_telemetry: _RequestTelemetry, exc: BaseException) -> None:
    if scope["type"] == "websocket" and _normal_websocket_disconnect(exc):
        return
    seen = request_telemetry._exceptions
    if any(previous is exc for previous in seen):
        return
    seen.append(exc)
    if request_telemetry.logger is not None and isinstance(exc, Exception):
        websocket = scope["type"] == "websocket"
        request_telemetry.logger.emit(
            exception=exc,
            event_name="fastapi.websocket.exception" if websocket else "http.server.request.exception",
            timestamp=time_ns(),
            severity_number=SeverityNumber.ERROR,
            severity_text="ERROR",
            body="Unhandled exception in FastAPI WebSocket connection" if websocket else "Unhandled exception in FastAPI request",
            attributes={"http.route": request_telemetry.route} if request_telemetry.route else None,
        )


def _server_attributes(scope: MutableMapping[str, Any]) -> dict[str, Any]:
    authority = Headers(scope=scope).get("host")
    if authority is not None:
        try:
            url = urlsplit("//" + authority)
            address, port = url.hostname, url.port
        except ValueError:
            return {}
        if url.username is not None or url.path or url.query or url.fragment:
            return {}
        if port is None:
            port = {"http": 80, "https": 443, "ws": 80, "wss": 443}.get(scope.get("scheme", "http"))
    else:
        address, port = scope.get("server") or (None, None)
    if address is None:
        return {}
    attributes: dict[str, Any] = {"server.address": address}
    if port is not None:
        attributes["server.port"] = port
    return attributes


def _attach_value(key: str, value: Any) -> None:
    otel_context.attach(otel_context.set_value(key, value))


def _attach_span(span: Span) -> None:
    otel_context.attach(trace.set_span_in_context(span))


class _Exchange:
    """One request or connection: the context its handlers run in and the work left when it ends."""

    __slots__ = ("context", "_finish")

    def __init__(self, context: contextvars.Context, finish: Callable[..., None] | None) -> None:
        self.context = context
        self._finish = finish

    def finish(self, status_code: int | None = None, error: BaseException | None = None) -> None:
        if self._finish is not None:
            finish, self._finish = self._finish, None
            finish(status_code, error)


class NativeTelemetry:
    def __init__(self, config: TelemetryConfig) -> None:
        self.config = config
        known_methods = os.getenv("OTEL_INSTRUMENTATION_HTTP_KNOWN_METHODS", "").strip()
        self._known_methods = (
            frozenset(method.strip() for method in known_methods.split(",") if method.strip()) if known_methods else _HTTP_METHODS
        )
        self._provider: metrics.MeterProvider | None = None
        self._duration: Histogram | None = None
        self._active: UpDownCounter | None = None
        self._tracer_provider: trace.TracerProvider | None = None
        self._tracer: trace.Tracer | None = None

    def configure(self) -> None:
        try:
            _configure_from_environment(self.config)
        except Exception as exc:
            logger.warning("FastAPI automatic telemetry configuration failed: %s", exc)

    def enabled(self) -> bool:
        config = self.config
        return bool(
            (config["tracing"] and (config["tracer_provider"] is not None or not _unconfigured(trace.get_tracer_provider())))
            or (config["metrics"] and (config["meter_provider"] is not None or not _unconfigured(metrics.get_meter_provider())))
            or (config["logs"] and (config["logger_provider"] is not None or not _unconfigured(_logs.get_logger_provider())))
        )

    def _instruments(self) -> tuple[Histogram, UpDownCounter]:
        provider = self.config["meter_provider"] or metrics.get_meter_provider()
        if provider is not self._provider:
            meter = provider.get_meter("fastapi", fastrapi.__version__, schema_url=_SCHEMA_URL)
            self._duration = meter.create_histogram(
                "http.server.request.duration",
                unit="s",
                description="Duration of HTTP server requests.",
                explicit_bucket_boundaries_advisory=_DURATION_BUCKETS,
            )
            self._active = meter.create_up_down_counter(
                "http.server.active_requests",
                unit="{request}",
                description="Number of active HTTP server requests.",
            )
            self._provider = provider
        assert self._duration is not None and self._active is not None
        return self._duration, self._active

    def _get_tracer(self, *, provider: trace.TracerProvider) -> trace.Tracer:
        if provider is not self._tracer_provider:
            self._tracer = provider.get_tracer("fastapi", fastrapi.__version__, schema_url=_SCHEMA_URL)
            self._tracer_provider = provider
        assert self._tracer is not None
        return self._tracer

    def start(self, scope: MutableMapping[str, Any], route: str | None = None) -> _Exchange | None:
        config = self.config
        context = contextvars.copy_context()
        if config["exclude"] is not None and config["exclude"](scope):
            context.run(_attach_value, _REQUEST_TELEMETRY_KEY, None)
            return _Exchange(context, None)
        tracing = config["tracing"]
        logging = config["logs"]
        if logging:
            logger_provider = config["logger_provider"] or _logs.get_logger_provider()
            logging = not (
                (config["logger_provider"] is None and _unconfigured(logger_provider))
                or isinstance(logger_provider, _logs.NoOpLoggerProvider)
            )
        is_websocket = scope["type"] == "websocket"
        metering = config["metrics"] and not is_websocket
        if tracing:
            provider = config["tracer_provider"] or trace.get_tracer_provider()
            tracing = not ((config["tracer_provider"] is None and _unconfigured(provider)) or isinstance(provider, trace.NoOpTracerProvider))
        if metering:
            meter_provider = config["meter_provider"] or metrics.get_meter_provider()
            metering = not (
                (config["meter_provider"] is None and _unconfigured(meter_provider))
                or isinstance(meter_provider, metrics.NoOpMeterProvider)
            )
        if not tracing and not metering and not logging:
            return None
        original_method = scope.get("method", "")
        method = original_method if original_method in self._known_methods else "_OTHER"
        span_method = "WS" if is_websocket else "HTTP" if method == "_OTHER" else method
        attributes: dict[str, Any] = {"url.scheme": scope.get("scheme", "ws" if is_websocket else "http")}
        if is_websocket:
            attributes["network.protocol.name"] = "websocket"
        else:
            attributes["http.request.method"] = method
            if scope.get("http_version"):
                attributes["network.protocol.version"] = scope["http_version"]
        duration, active = self._instruments() if metering else (None, None)
        active_attributes = {k: v for k, v in attributes.items() if k != "network.protocol.version"}
        if active is not None:
            active.add(1, active_attributes)
        started = perf_counter()
        span = None
        tracer = None
        if tracing:
            parent = propagate.extract(Headers(scope=scope), getter=_HEADERS_GETTER)
            context.run(otel_context.attach, parent)
            tracer = self._get_tracer(provider=provider)
            span_attributes = {**attributes, **_server_attributes(scope)}
            if not is_websocket:
                span_attributes["url.path"] = scope["path"]
                if scope.get("query_string"):
                    span_attributes["url.query"] = urlencode(
                        [
                            (key, "REDACTED" if key in _SENSITIVE_QUERY_PARAMETERS else value)
                            for key, value in parse_qsl(scope["query_string"].decode("latin-1"), keep_blank_values=True)
                        ]
                    )
                if original_method != method:
                    span_attributes["http.request.method_original"] = original_method
            span = tracer.start_span(span_method, context=parent, kind=SpanKind.SERVER, attributes=span_attributes)
        request_telemetry = _RequestTelemetry(
            span=span,
            span_method=span_method,
            tracer=tracer if config["operation_spans"] else None,
            logger=_logs.get_logger("fastapi", fastrapi.__version__, config["logger_provider"], schema_url=_SCHEMA_URL) if logging else None,
            _mount_prefix=scope.get("app_root_path", scope.get("root_path", "")).rstrip("/"),
        )
        if route is not None:
            request_telemetry.route = request_telemetry._mount_prefix + route
            if span is not None:
                span.set_attribute("http.route", request_telemetry.route)
                span.update_name(f"{span_method} {request_telemetry.route}")
        context.run(_attach_value, _REQUEST_TELEMETRY_KEY, request_telemetry)
        if span is not None:
            context.run(_attach_span, span)

        def finish(status_code: int | None, error: BaseException | None) -> None:
            if error is not None:
                _exception(scope=scope, request_telemetry=request_telemetry, exc=error)
            request_telemetry.status_code = None if is_websocket else status_code
            if request_telemetry.route is not None:
                attributes["http.route"] = request_telemetry.route
            if request_telemetry.status_code is not None:
                attributes["http.response.status_code"] = request_telemetry.status_code
            failed = error is not None or not is_websocket and (request_telemetry.status_code is None or request_telemetry.status_code >= 500)
            if failed:
                errors = request_telemetry._exceptions
                failure = error or (errors[-1] if errors else None)
                attributes["error.type"] = (
                    _exception_type(failure) if failure else str(request_telemetry.status_code or "incomplete_response")
                )
            if span is not None:
                span.set_attributes(attributes)
                if failed:
                    span.set_status(StatusCode.ERROR)
            if duration is not None:
                context.run(duration.record, max(0, perf_counter() - started), attributes)
            if active is not None:
                active.add(-1, active_attributes)
            if span is not None:
                span.end()
            request_telemetry.data = None
            request_telemetry._exceptions.clear()

        return _Exchange(context, finish)
