"""Class surface and registration parity with FastAPI 0.162: route classes, plain Starlette
routes, the middleware stack, `StaticFiles` and the signatures that `inspect` shows."""

import importlib
import inspect

import fastapi
import pytest
from starlette.exceptions import HTTPException
from starlette.middleware.errors import ServerErrorMiddleware
from starlette.responses import PlainTextResponse
from starlette.routing import BaseRoute, Route, WebSocketRoute
from starlette.testclient import TestClient

import fastrapi


def new_app(lib, **kwargs):
    return lib.FastAPI(**kwargs) if lib is fastapi else lib.FastrAPI(**kwargs)


def both(run):
    assert run(fastrapi) == run(fastapi)


async def home(request):
    return PlainTextResponse("hi " + request.url.path)


def route_kinds(app):
    return [(type(route).__name__, getattr(route, "path", None)) for route in app.routes]


def test_api_route_classes_are_starlette_routes():
    def run(lib):
        app = new_app(lib)

        @app.get("/x")
        def x():
            return 1

        @app.websocket("/w")
        async def w(websocket: lib.WebSocket):
            await websocket.close()

        route = next(route for route in app.routes if getattr(route, "path", "") == "/x")
        socket = next(route for route in app.routes if getattr(route, "path", "") == "/w")
        return (
            isinstance(route, Route),
            isinstance(route, BaseRoute),
            isinstance(socket, WebSocketRoute),
            issubclass(lib.routing.APIRoute, Route),
            issubclass(lib.routing.APIWebSocketRoute, WebSocketRoute),
        )

    both(run)


def test_add_route_and_websocket_route_keep_starlette_classes():
    def run(lib):
        app = new_app(lib)
        app.add_route("/ar", home)

        @app.websocket_route("/ws")
        async def ws(websocket):
            await websocket.close()

        added = [route for route in app.routes if getattr(route, "path", "") in {"/ar", "/ws"}]
        kinds = [(type(route).__module__, type(route).__name__) for route in added]
        with TestClient(app) as client:
            response = client.get("/ar")
        return kinds, sorted(added[0].methods), response.status_code, response.text, list(app.openapi()["paths"])

    both(run)


def test_routes_argument_keeps_plain_starlette_routes_first():
    def run(lib):
        app = new_app(lib, routes=[Route("/h", home)])
        with TestClient(app) as client:
            response = client.get("/h")
        return route_kinds(app), response.status_code, response.text, list(app.openapi()["paths"])

    both(run)


def test_build_middleware_stack_is_a_server_error_middleware():
    def run(lib):
        app = new_app(lib, debug=True)

        async def handler(request, exc):
            return PlainTextResponse("boom", status_code=500)

        app.add_exception_handler(Exception, handler)
        before = app.middleware_stack
        stack = app.build_middleware_stack()
        with TestClient(app) as client:
            client.get("/missing")
        return before, type(stack), stack.handler is handler, stack.debug, type(app.middleware_stack)

    both(run)


def test_static_files_constructor_and_subclass_overrides(tmp_path):
    (tmp_path / "index.html").write_text("INDEX")
    (tmp_path / "a.txt").write_text("A")

    def run(lib):
        static_files = importlib.import_module(lib.__name__ + ".staticfiles").StaticFiles

        class SPA(static_files):
            async def get_response(self, path, scope):
                try:
                    return await super().get_response(path, scope)
                except HTTPException as error:
                    if error.status_code != 404:
                        raise
                    return await super().get_response("index.html", scope)

        class Tagged(static_files):
            def file_response(self, *args, **kwargs):
                response = super().file_response(*args, **kwargs)
                response.headers["x-tag"] = "1"
                return response

        app = new_app(lib)
        app.mount("/spa", SPA(directory=tmp_path))
        app.mount("/tag", Tagged(directory=tmp_path))
        app.mount("/plain", static_files(directory=tmp_path))
        with TestClient(app) as client:
            served = [
                (response.status_code, response.text, response.headers.get("x-tag"))
                for response in (
                    client.get("/spa/a.txt"),
                    client.get("/spa/nothing"),
                    client.get("/tag/a.txt"),
                    client.get("/plain/a.txt"),
                    client.get("/plain/nothing"),
                )
            ]
        with pytest.raises(TypeError):
            static_files(str(tmp_path))
        return served, static_files().directory

    both(run)


def test_docs_helpers_have_fastapi_signatures():
    for name in ("get_swagger_ui_html", "get_redoc_html", "get_swagger_ui_oauth2_redirect_html"):
        expected = inspect.signature(getattr(fastapi.openapi.docs, name))
        got = inspect.signature(getattr(fastrapi.openapi.docs, name))
        assert str(got) == str(expected)


@pytest.mark.parametrize(
    "name", ["add_api_route", "api_route", "trace", "websocket", "add_api_websocket_route"]
)
@pytest.mark.parametrize("owner", ["FastAPI", "APIRouter"])
def test_route_method_signatures_list_fastapi_parameters(owner, name):
    def names(lib):
        return list(inspect.signature(getattr(getattr(lib, owner), name)).parameters)

    both(names)


@pytest.mark.parametrize("cls", ["APIRoute", "APIWebSocketRoute"])
def test_route_class_signatures_list_fastapi_parameters(cls):
    def names(lib):
        signature = inspect.signature(getattr(lib.routing, cls))
        return [(parameter.name, parameter.kind) for parameter in signature.parameters.values()]

    both(names)


def test_lazy_module_names_show_in_dir():
    both(lambda lib: [name for name in dir(importlib.import_module(lib.__name__ + ".middleware.wsgi")) if not name.startswith("__")])


def test_openapi_utils_helpers_require_fastapi_arguments():
    def run(lib):
        utils = importlib.import_module(lib.__name__ + ".openapi.utils")
        return [
            [
                (parameter.name, parameter.default is inspect.Parameter.empty)
                for parameter in inspect.signature(getattr(utils, name)).parameters.values()
            ]
            for name in ("get_openapi_path", "get_openapi_operation_request_body")
        ]

    both(run)
