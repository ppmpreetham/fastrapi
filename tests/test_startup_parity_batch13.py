"""Registration, mount and OpenAPI parity with FastAPI 0.162 (batch 13)."""

import warnings
from collections.abc import Iterable
from itertools import permutations

import fastapi
import pytest
from fastapi.testclient import TestClient
from pydantic import BaseModel
from starlette.applications import Starlette
from starlette.responses import JSONResponse as StarletteJSONResponse
from starlette.responses import PlainTextResponse
from starlette.routing import Route
from starlette.websockets import WebSocketDisconnect

import fastrapi


class Item(BaseModel):
    y: int
    z: int = 3


class Event(BaseModel):
    name: str


def new_app(lib, **kwargs):
    return lib.FastAPI(**kwargs) if lib is fastapi else lib.FastrAPI(**kwargs)


def both(run):
    assert run(fastrapi) == run(fastapi)


def test_typed_convertor_reaches_dependency_and_websocket_parameters():
    def run(lib):
        app = new_app(lib)

        def text(x: str):
            return x

        @app.get("/d/{x:int}")
        def from_dependency(value=lib.Depends(text)):
            return value

        @app.websocket("/w/{x:int}")
        async def socket(websocket: lib.WebSocket, x: str):
            await websocket.accept()
            await websocket.send_text(x)

        client = TestClient(app)
        response = client.get("/d/007")
        with pytest.raises(WebSocketDisconnect) as closed, client.websocket_connect("/w/007") as ws:
            ws.receive_text()
        return response.status_code, response.json(), closed.value.code

    both(run)


def test_dependency_override_gets_the_typed_path_convertor():
    def run(lib):
        app = new_app(lib)

        def text(x: str):
            return x

        @app.get("/o/{x:int}")
        def overridden(value=lib.Depends(text)):
            return value

        def override(x: str):
            return "over:" + x

        app.dependency_overrides[text] = override
        response = TestClient(app).get("/o/007")
        return response.status_code, response.json()

    both(run)


def test_api_route_methods_share_one_operation_id():
    def run(lib):
        app = new_app(lib)

        @app.api_route("/multi", methods=["GET", "POST", "PUT"])
        def multi():
            return 1

        with warnings.catch_warnings(record=True) as caught:
            warnings.simplefilter("always")
            operations = app.openapi()["paths"]["/multi"]
        ids = {method: operation["operationId"] for method, operation in operations.items()}
        return ids, len([w for w in caught if "Duplicate Operation ID" in str(w.message)])

    both(run)


def test_operation_id_uses_the_declared_method_order():
    def run(lib):
        app = new_app(lib)
        for index, methods in enumerate(permutations(["PUT", "POST", "GET", "DELETE"])):
            app.add_api_route(f"/m{index}", lambda: 1, methods=list(methods), name="m")
        with warnings.catch_warnings():
            warnings.simplefilter("ignore")
            paths = app.openapi()["paths"]
        return [next(iter(operations.values()))["operationId"] for operations in paths.values()]

    both(run)


def test_webhooks_keep_the_default_unique_id():
    def run(lib):
        calls = []

        def unique_id(route):
            calls.append(route.name)
            return f"app-{route.name}"

        app = new_app(lib, generate_unique_id_function=unique_id)

        @app.api_route("/multi", methods=["GET", "POST"])
        def multi():
            return 1

        @app.webhooks.post("hook")
        def hook(event: Event):
            return 1

        document = app.openapi()
        operation = document["webhooks"]["hook"]["post"]
        return operation["operationId"], sorted(document["components"]["schemas"]), calls

    both(run)


def test_mount_path_without_slash_is_not_found_without_redirects():
    def run(lib):
        app = new_app(lib, redirect_slashes=False)
        app.mount("/m", Starlette(routes=[Route("/", lambda request: PlainTextResponse("root"))]))

        @app.exception_handler(404)
        async def not_found(request, exc):
            return lib.responses.JSONResponse({"missing": request.url.path}, status_code=404)

        client = TestClient(app)
        bare = client.get("/m?q=1", follow_redirects=False)
        slash = client.get("/m/")
        return bare.status_code, bare.json(), slash.text

    both(run)


def test_host_accepts_any_asgi_app():
    def run(lib):
        def page(request):
            return PlainTextResponse(str(request.path_params))

        app = new_app(lib)
        app.host("{sub}.example.com", Starlette(routes=[Route("/p", page)]), name="sub")
        response = TestClient(app).get("/p", headers={"host": "api.example.com"})
        url = app.url_path_for("sub:page", sub="x")
        return response.status_code, response.text, str(url), url.host

    both(run)


def test_host_url_path_for_its_name_and_raises_route_errors():
    def run(lib):
        def page(request):
            return PlainTextResponse("")

        app = new_app(lib)
        app.host("example.com", Starlette(routes=[Route("/y/{q:int}", page, name="y")]), name="raw")
        with pytest.raises(AssertionError):
            app.url_path_for("raw:y", q=-1)
        url = app.url_path_for("raw", path="/abs")
        return str(url), url.host

    both(run)


def test_plain_endpoint_iterable_annotation_is_the_response_model():
    def run(lib):
        app = new_app(lib)

        @app.get("/items")
        def items() -> Iterable[Item]:
            return [{"y": 5, "secret": 1}]

        @app.get("/bad")
        async def bad() -> Iterable[Item]:
            return [{"y": "x"}]

        client = TestClient(app, raise_server_exceptions=False)
        schema = app.openapi()["paths"]["/items"]["get"]["responses"]["200"]["content"]
        return client.get("/items").json(), client.get("/bad").status_code, schema

    both(run)


def test_include_router_callbacks_add_their_models():
    def run(lib):
        app = new_app(lib)
        events = lib.APIRouter()

        @events.get("{$url}")
        def event(body: Event):
            pass

        router = lib.APIRouter()

        @router.post("/x")
        def x():
            return 1

        app.include_router(router, callbacks=events.routes)
        document = app.openapi()
        assert app.routes
        return document, len(router.routes[0].callbacks)

    both(run)


def test_starlette_json_response_class_documents_the_model():
    def run(lib):
        app = new_app(lib)

        @app.get("/item", response_class=StarletteJSONResponse)
        def item() -> Item:
            return Item(y=1)

        @app.get("/plain", response_class=StarletteJSONResponse)
        def plain():
            return 1

        return app.openapi()

    both(run)
