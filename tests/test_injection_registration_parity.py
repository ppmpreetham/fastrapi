"""Parity with FastAPI 0.162 for registration errors, markers, injected types, router prefixes and security names."""

import dataclasses
import importlib
import inspect
from typing import Annotated

import fastapi
import fastapi.security
import pytest
from fastapi.testclient import TestClient
from pydantic import AliasChoices

import fastrapi
import fastrapi.security
from conftest import LiveServerTestClient
from fastrapi.testclient import TestClient as FastrapiTestClient


def new_app(lib, **kwargs):
    return lib.FastAPI(**kwargs) if lib is fastapi else lib.FastrAPI(**kwargs)


def outcome(call):
    try:
        return ("ok", call())
    except Exception as error:  # noqa: BLE001
        return (type(error).__name__, str(error))


def both(run):
    assert run(fastrapi) == run(fastapi)


def answers(build, paths):
    """The status and body of each request, for both libraries."""

    def collect(client):
        return [(response.status_code, response.text) for response in map(client.get, paths)]

    with LiveServerTestClient(build(fastrapi)) as client:
        got = collect(client)
    assert got == collect(TestClient(build(fastapi), raise_server_exceptions=False))


def test_registration_time_errors_and_defaults():
    def build(lib):
        app = new_app(lib)

        @app.get("/path-marker")
        def path_marker(x: Annotated[list[int], lib.Path()]):
            return x

        @app.get("/bare-depends")
        def bare_depends(a=lib.Depends()):
            return a

        @app.get("/ellipsis")
        def ellipsis(a: Annotated[int, lib.Query()] = ...):
            return a

        @app.get("/slots")
        def slots():
            return len

        return app

    answers(build, ["/path-marker", "/bare-depends", "/ellipsis", "/ellipsis?a=3", "/slots"])


def test_depends_and_security_are_frozen_dataclasses():
    def run(lib):
        depends = lib.Depends(len, use_cache=0)
        security = lib.Security(len, scopes=["x"])
        return (
            outcome(lambda: lib.Depends(len, True)),
            outcome(lambda: lib.Security(len, ["a"])),
            depends.use_cache,
            lib.Depends(use_cache=None).use_cache,
            outcome(lambda: setattr(depends, "use_cache", False)),
            dataclasses.is_dataclass(depends),
            [field.name for field in dataclasses.fields(security)],
            repr(dataclasses.replace(depends, use_cache=False)),
            dataclasses.asdict(security),
            repr(lib.Depends(scope="bad")),
        )

    both(run)


def test_bad_scope_only_changes_the_cache_key():
    def build(lib):
        app = new_app(lib)
        calls = []

        def dep():
            calls.append(1)
            return len(calls)

        @app.get("/")
        def endpoint(a=lib.Depends(dep), b=lib.Depends(dep, scope="bad")):
            return [a, b]

        return app

    answers(build, ["/"])


@pytest.mark.parametrize("marker", ["Query", "Path", "Header", "Cookie", "Body", "Form", "File"])
def test_marker_positional_argument_error(marker):
    both(lambda lib: outcome(lambda: getattr(lib, marker)(1, 2)))


def test_router_prefix_path_parameters_and_alias_choices():
    def build(lib):
        app = new_app(lib)
        router = lib.APIRouter()
        identifier = lib.Path(alias="unused", validation_alias=AliasChoices("item_id", "id"), ge=1)

        def get_identifier(value: Annotated[int, identifier]):
            return value

        def plain(item_id: int):
            return item_id

        @router.get("/")
        def read(value: Annotated[int, lib.Depends(get_identifier)]):
            return value

        @router.get("/plain")
        def read_plain(item_id: int, dep=lib.Depends(plain)):
            return [item_id, dep]

        app.include_router(router, prefix="/items/{item_id}")
        app.include_router(router, prefix="/legacy/{id}")
        return app

    answers(build, ["/items/1/", "/legacy/1/", "/items/x/", "/legacy/0/", "/items/3/plain", "/items/x/plain"])


def test_route_dependencies_include_the_router_dependencies():
    def run(lib):
        def one():
            return 1

        def two():
            return 2

        router = lib.APIRouter(dependencies=[lib.Depends(one)])

        @router.get("/x", dependencies=[lib.Depends(two)])
        def x():
            return 1

        return [[marker.dependency.__name__ for marker in route.dependencies] for route in router.routes]

    both(run)


def test_websocket_injected_types():
    def run(lib):
        app = new_app(lib)
        security = importlib.import_module(f"{lib.__name__}.security")
        connection = importlib.import_module(f"{lib.__name__}.requests").HTTPConnection
        kinds = {
            "connection": connection,
            "request": lib.Request,
            "response": lib.Response,
            "tasks": lib.BackgroundTasks,
            "scopes": security.SecurityScopes,
        }
        for path, annotation in kinds.items():

            async def endpoint(websocket: lib.WebSocket, value: annotation):
                await websocket.accept()
                await websocket.send_json([type(value).__name__, value is websocket])
                await websocket.close()

            app.add_api_websocket_route(f"/{path}", endpoint)
        client = (TestClient if lib is fastapi else FastrapiTestClient)(app)

        def receive(path):
            with client.websocket_connect(path) as websocket:
                return websocket.receive_json()

        # like FastAPI, a `Request` parameter registers but gets no value, so the call fails.
        return outcome(lambda: receive("/request"))[0] != "ok", [
            receive(f"/{path}") for path in ("connection", "response", "tasks", "scopes")
        ]

    both(run)


def test_http_exception_detail_and_status():
    class Plain:
        def __init__(self):
            self.a = 1

    details = [Plain(), {1}, float("nan"), b"x", (1, 2), {1: "a"}, "text"]

    def build(lib):
        app = new_app(lib)
        for index, detail in enumerate(details):

            def endpoint(detail=detail):
                raise lib.HTTPException(400, detail=detail)

            app.get(f"/{index}")(lambda: endpoint())
        return app

    answers(build, [f"/{index}" for index in range(len(details))])


def test_exception_handlers_module_names_and_annotations():
    def run(lib):
        module = importlib.import_module(f"{lib.__name__}.exception_handlers")
        handlers = ["http_exception_handler", "request_validation_exception_handler"]
        return (
            sorted(name for name in dir(module) if not name.startswith("__")),
            [{key: value.__name__ for key, value in getattr(module, name).__annotations__.items()} for name in handlers],
        )

    both(run)


def test_request_and_connection_parameters():
    def build(lib):
        app = new_app(lib)
        connection = importlib.import_module(f"{lib.__name__}.requests").HTTPConnection

        @app.get("/both")
        def both_params(a: lib.Request, b: connection):
            return [type(a).__name__ == type(b).__name__, a is b]

        @app.get("/connection")
        def connection_only(b: connection):
            return b.url.path

        @app.get("/tasks")
        def tasks(a: lib.BackgroundTasks, b: lib.BackgroundTasks):
            return 1

        return app

    answers(build, ["/both", "/connection", "/tasks"])


def test_security_signatures_and_module_names():
    def run(lib):
        security = importlib.import_module(f"{lib.__name__}.security")
        names = {
            sub: sorted(name for name in dir(importlib.import_module(f"{lib.__name__}.security.{sub}")) if not name.startswith("__"))
            for sub in ["api_key", "http", "oauth2", "open_id_connect_url"]
        }
        return (
            hasattr(security, "__all__"),
            outcome(lambda: security.OAuth2PasswordBearer()),
            outcome(lambda: security.OAuth2AuthorizationCodeBearer()),
            outcome(lambda: security.OpenIdConnect("u")),
            outcome(lambda: security.OpenIdConnect()),
            names,
        )

    actual, expected = run(fastrapi), run(fastapi)
    assert actual[:5] == expected[:5]
    for sub, names in expected[5].items():
        # fastrapi keeps its own base classes in these submodules too, and imports `Doc` on first use.
        module = importlib.import_module(f"fastrapi.security.{sub}")
        assert set(names) - {"Doc"} <= set(actual[5][sub]), sub
        assert module.Doc is importlib.import_module(f"fastapi.security.{sub}").Doc


def test_depends_signature_matches():
    def run(lib):
        return [
            [(param.name, param.kind, param.default) for param in inspect.signature(marker).parameters.values()]
            for marker in (lib.Depends, lib.Security)
        ]

    both(run)


def test_websocket_route_under_prefix_path_parameter():
    def run(lib):
        app = new_app(lib)
        router = lib.APIRouter()

        @router.websocket("/ws")
        async def endpoint(websocket: lib.WebSocket, item_id: int):
            await websocket.accept()
            await websocket.send_json(item_id)
            await websocket.close()

        app.include_router(router, prefix="/items/{item_id}")
        client = (TestClient if lib is fastapi else FastrapiTestClient)(app)
        with client.websocket_connect("/items/5/ws") as websocket:
            return websocket.receive_json()

    both(run)
