"""Import-time API surface parity with FastAPI 0.162: module namespaces, helpers and route attributes."""

import importlib
import subprocess
import sys
import typing
import warnings

import fastapi
import pytest

import fastrapi


def outcome(call):
    try:
        with warnings.catch_warnings(record=True) as caught:
            warnings.simplefilter("always")
            result = call()
        return "ok", result, len(caught)
    except Exception as exc:
        return type(exc).__name__, str(exc).split(" Hint:")[0]


def public_names(module):
    return {name for name in dir(module) if not name.startswith("_")}


def test_package_dir_has_fastapi_names_and_no_all():
    # a fresh process: other tests import submodules such as `testclient`, which then show in `dir()`.
    def run(name):
        script = f"import {name} as lib; print(sorted(n for n in dir(lib) if not n.startswith('__')), hasattr(lib, '__all__'), lib.__doc__)"
        return subprocess.run([sys.executable, "-c", script], capture_output=True, text=True, timeout=120, check=True).stdout

    assert run("fastrapi") == run("fastapi")
    # names that FastAPI does not have stay importable.
    from fastrapi import FastrAPI, StaticFiles  # noqa: F401


def test_routing_namespace():
    routing = importlib.import_module("fastrapi.routing")
    assert public_names(importlib.import_module("fastapi.routing")) - {"Doc"} <= public_names(routing)
    assert not hasattr(routing, "__all__")
    for name in ["_merge_lifespan_context", "_DefaultLifespan", "_extract_endpoint_context"]:
        assert hasattr(routing, name), name

    def endpoint():
        pass

    context = routing._extract_endpoint_context(endpoint)
    assert context == importlib.import_module("fastapi.routing")._extract_endpoint_context(endpoint)


def test_openapi_utils_names():
    names = [
        "get_definitions",
        "get_flat_params",
        "get_model_name_map",
        "get_flat_models_from_fields",
        "get_schema_from_model_field",
        "generate_operation_id_for_path",
    ]
    utils = importlib.import_module("fastrapi.openapi.utils")
    assert all(hasattr(utils, name) for name in names)
    assert public_names(importlib.import_module("fastapi.openapi.utils")) <= public_names(utils)


def test_utils_helper_behaviour():
    class NoMethods:
        name = "r"
        path_format = "/r"
        methods = set()

    class NoPathFormat:
        name = "r"
        methods = {"GET"}

    class Route:
        name = "r"
        path_format = "/r"
        operation_id = None
        methods = {"GET"}

    def run(lib):
        utils = importlib.import_module(f"{lib.__name__}.utils")
        openapi_utils = importlib.import_module(f"{lib.__name__}.openapi.utils")
        return [
            outcome(lambda: utils.create_model_field("x", typing.Union[int, lib.Response]))[0],
            outcome(lambda: utils.generate_unique_id(NoMethods())),
            outcome(lambda: utils.generate_unique_id(NoPathFormat())),
            outcome(lambda: utils.generate_unique_id(Route())),
            outcome(lambda: utils.deep_dict_update({}, None)),
            outcome(lambda: openapi_utils.generate_operation_id(route=Route(), method="get")),
        ]

    assert run(fastrapi) == run(fastapi)


def test_status_is_only_an_attribute():
    def run(lib):
        return outcome(lambda: importlib.import_module(f"{lib.__name__}.status"))[0], lib.status.HTTP_200_OK

    assert run(fastrapi) == run(fastapi)


@pytest.mark.parametrize("name", ["_compat", "_compat.shared", "_compat.v2", "telemetry._api", "telemetry._asgi", "telemetry._runtime"])
def test_private_submodules_import(name):
    importlib.import_module(f"fastrapi.{name}")


def test_compat_names():
    assert public_names(importlib.import_module("fastapi._compat")) <= public_names(importlib.import_module("fastrapi._compat"))
    from fastrapi._compat import ModelField
    from fastrapi.utils import ModelField as utils_model_field

    assert ModelField is utils_model_field


def test_route_and_websocket_route_attributes():
    def run(lib):
        routing = importlib.import_module(f"{lib.__name__}.routing")

        def handler(websocket: lib.WebSocket):
            pass

        def endpoint():
            return 1

        route = routing.APIRoute("/a", endpoint)
        websocket_route = routing.APIWebSocketRoute("/w/{item}", handler)

        class CustomRoute(routing.APIRoute):
            pass

        router = lib.APIRouter(route_class=CustomRoute)
        router.add_api_route("/x", endpoint)

        @router.get("/y")
        def other():
            return 1

        return (
            callable(route.app),
            callable(websocket_route.app),
            websocket_route.name,
            websocket_route.dependencies,
            websocket_route.path_format,
            websocket_route.path_regex.pattern,
            sorted(websocket_route.param_convertors),
            [param.name for param in websocket_route.dependant.path_params],
            [type(route).__name__ for route in router.routes],
        )

    assert run(fastrapi) == run(fastapi)


def test_response_validation_error_type_in_telemetry():
    pytest.importorskip("opentelemetry")
    from fastapi.telemetry._api import _exception_type as expected

    from fastrapi.exceptions import ResponseValidationError
    from fastrapi.telemetry._api import _exception_type

    assert _exception_type(ResponseValidationError([])) == expected(fastapi.exceptions.ResponseValidationError([]))
    assert _exception_type(ValueError()) == expected(ValueError())


def test_telemetry_without_opentelemetry():
    script = """
import sys, warnings
sys.modules["opentelemetry"] = None
import fastrapi
from fastrapi.telemetry import TelemetryConfig, TelemetryData, get_telemetry_data
assert get_telemetry_data() is None
with warnings.catch_warnings(record=True) as caught:
    warnings.simplefilter("always")
    fastrapi.FastAPI(telemetry={"tracing": True})
    fastrapi.FastAPI()
assert [str(w.message).split(",")[0] for w in caught] == ["FastAPI(telemetry=...) needs OpenTelemetry"], caught
"""
    result = subprocess.run([sys.executable, "-c", script], capture_output=True, text=True, timeout=120)
    assert result.returncode == 0, result.stderr
