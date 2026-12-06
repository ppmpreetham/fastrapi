"""App, dependency, telemetry and routing parity fixes, batch 23: each test compares fastrapi with FastAPI 0.162."""

import importlib
import warnings

import fastapi
import pytest
from fastapi.testclient import TestClient

import fastrapi

LIBS = pytest.mark.parametrize("lib", [fastapi, fastrapi])


@LIBS
def test_openapi_routes_version_counts_the_docs_routes(lib):
    app = lib.FastAPI()

    @app.get("/a")
    def a():
        return 1

    assert app._openapi_routes_version is None
    app.openapi()
    assert app._openapi_routes_version == 5


@LIBS
def test_deprecated_root_path_with_a_mounted_app(lib):
    with warnings.catch_warnings():
        warnings.simplefilter("ignore")
        app = lib.FastAPI(root_path="/api")
    sub = lib.FastAPI()

    @sub.get("/x")
    def x(request: lib.Request):
        scope = request.scope
        return [scope["root_path"], scope["app_root_path"], scope["path"]]

    app.mount("/sub", sub)
    client = TestClient(app)
    assert client.get("/sub/x").status_code == 404
    assert client.get("/api/sub/x").json() == ["/api/sub", "/api", "/api/sub/x"]


@LIBS
def test_depends_and_security_are_functions(lib):
    params = importlib.import_module(f"{lib.__name__}.params")
    for function, marker in [(lib.Depends, params.Depends), (lib.Security, params.Security)]:
        assert isinstance(function(int), marker)
        with pytest.raises(TypeError):
            isinstance(function(int), function)
        with pytest.raises(TypeError):
            function(int, True)
    assert lib.param_functions.Depends is lib.Depends


@LIBS
def test_effective_route_context_var_is_none_outside_a_handler_build(lib):
    routing = importlib.import_module(f"{lib.__name__}.routing")
    assert routing._effective_route_context_var.get() is None


def telemetry_app(lib):
    """An app with in-memory span, metric and log exporters."""
    pytest.importorskip("opentelemetry.sdk")
    from opentelemetry.sdk._logs import LoggerProvider
    from opentelemetry.sdk._logs.export import SimpleLogRecordProcessor
    from opentelemetry.sdk.metrics import MeterProvider
    from opentelemetry.sdk.metrics.export import InMemoryMetricReader
    from opentelemetry.sdk.trace import TracerProvider
    from opentelemetry.sdk.trace.export import SimpleSpanProcessor
    from opentelemetry.sdk.trace.export.in_memory_span_exporter import InMemorySpanExporter

    with warnings.catch_warnings():
        warnings.simplefilter("ignore", DeprecationWarning)
        from opentelemetry.sdk._logs.export import InMemoryLogExporter

        logs = InMemoryLogExporter()
    spans = InMemorySpanExporter()
    tracer_provider = TracerProvider()
    tracer_provider.add_span_processor(SimpleSpanProcessor(spans))
    logger_provider = LoggerProvider()
    logger_provider.add_log_record_processor(SimpleLogRecordProcessor(logs))
    reader = InMemoryMetricReader()
    config = {
        "tracer_provider": tracer_provider,
        "meter_provider": MeterProvider(metric_readers=[reader]),
        "logger_provider": logger_provider,
        "logs": True,
    }
    app = lib.FastAPI(telemetry=config)

    @app.get("/ok")
    def ok():
        return 1

    @app.get("/slash/")
    def slash():
        return 1

    @app.get("/boom")
    def boom():
        raise ValueError("boom")

    return TestClient(app, raise_server_exceptions=False), spans, logs, reader


def server_spans(exporter):
    """The finished server spans, without the operation spans inside them."""
    from opentelemetry.trace import SpanKind

    return [span for span in exporter.get_finished_spans() if span.kind == SpanKind.SERVER]


@LIBS
def test_route_and_span_name_on_405_and_redirects(lib):
    client, spans, _, _ = telemetry_app(lib)
    for method, path in [("POST", "/ok"), ("BREW", "/ok"), ("GET", "/slash"), ("GET", "/ok/")]:
        client.request(method, path, follow_redirects=False)
    assert [(span.name, span.attributes.get("http.route")) for span in server_spans(spans)] == [
        ("POST /ok", "/ok"),
        ("HTTP /ok", "/ok"),
        ("GET /slash/", "/slash/"),
        ("GET /ok", "/ok"),
    ]


@LIBS
def test_exception_log_has_the_request_trace(lib):
    client, spans, logs, _ = telemetry_app(lib)
    assert client.get("/boom").status_code == 500
    [span] = server_spans(spans)
    [record] = logs.get_finished_logs()
    assert record.log_record.trace_id == span.context.trace_id
    assert record.log_record.span_id == span.context.span_id


@LIBS
def test_span_and_metric_are_finished_when_the_response_returns(lib):
    client, spans, _, reader = telemetry_app(lib)
    for count in range(1, 6):
        client.get("/boom")
        assert len(server_spans(spans)) == count
    active = [
        point.value
        for resource in reader.get_metrics_data().resource_metrics
        for scope in resource.scope_metrics
        for metric in scope.metrics
        if metric.name == "http.server.active_requests"
        for point in metric.data.data_points
    ]
    assert active == [0]
