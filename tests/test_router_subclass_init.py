"""An APIRouter subclass that sets arguments in its own `__init__` works as in FastAPI."""
import inspect
from typing import Any

import fastapi
import pytest
from fastapi.testclient import TestClient

import fastrapi


def build(lib):
    class MarkedRoute(lib.routing.APIRoute):
        pass

    def unique_id(route) -> str:
        return "custom-" + route.name

    class CustomRouter(lib.APIRouter):
        def __init__(self, *args: Any, **kwargs: Any) -> None:
            kwargs["route_class"] = MarkedRoute
            kwargs["generate_unique_id_function"] = unique_id
            super().__init__(*args, **kwargs)

    router = CustomRouter(prefix="/items", tags=["items"])

    @router.get("/{item_id}")
    def read(item_id: int):
        return {"item_id": item_id}

    app = lib.FastAPI()
    app.include_router(router)
    return app, router, MarkedRoute


@pytest.mark.parametrize("lib", [fastapi, fastrapi], ids=["fastapi", "fastrapi"])
def test_subclass_init_sets_router_arguments(lib):
    app, router, marked = build(lib)
    assert router.prefix == "/items"
    assert router.tags == ["items"]
    assert router.route_class is marked
    assert all(isinstance(route, marked) for route in router.routes)
    with TestClient(app) as client:
        assert client.get("/items/3").json() == {"item_id": 3}
        operation = client.get("/openapi.json").json()["paths"]["/items/{item_id}"]["get"]
    assert operation["operationId"] == "custom-read"


def test_signature_still_lists_router_arguments():
    names = set(inspect.signature(fastrapi.APIRouter).parameters)
    assert {"prefix", "tags", "route_class", "generate_unique_id_function"} <= names
