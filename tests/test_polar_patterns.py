"""Patterns of a large FastAPI app (polar) that fastrapi must run as FastAPI does."""
import contextvars
from typing import Annotated, Any

import fastapi
import pytest
from fastapi.testclient import TestClient
from pydantic import BaseModel, Field, model_validator

import fastrapi

VERSION = contextvars.ContextVar("api_version", default="old")


def new_only(_: Any) -> bool:
    return VERSION.get() == "old"


class Filters(BaseModel):
    query: str | None = None
    external_id: list[int] | None = None

    @model_validator(mode="before")
    @classmethod
    def drop_new_fields(cls, data: Any) -> Any:
        if isinstance(data, dict) and VERSION.get() == "old":
            data = {key: value for key, value in data.items() if key != "external_id"}
        return data


class Item(BaseModel):
    name: str
    product_id: str | None = Field(default=None, exclude_if=new_only)


class VersionMiddleware:
    def __init__(self, app, *, header: str) -> None:
        self.app = app
        self.header = header

    async def __call__(self, scope, receive, send) -> None:
        headers = dict(scope.get("headers") or [])
        token = VERSION.set(headers.get(self.header.encode(), b"old").decode())
        try:
            await self.app(scope, receive, send)
        finally:
            VERSION.reset(token)


class ForwardingMiddleware:
    """A raw ASGI middleware whose `__call__` takes `*args`, so only FastAPI's rule finds `app`."""

    def __init__(self, app, *, tag: str) -> None:
        self.app = app
        self.tag = tag

    async def __call__(self, *args: Any) -> None:
        await self.app(*args)


def build(lib):
    app = lib.FastAPI()
    app.add_middleware(VersionMiddleware, header="x-version")
    app.add_middleware(ForwardingMiddleware, tag="outer")

    @app.get("/filters")
    async def filters(filters: Annotated[Filters, lib.Query()]):
        return {"query": filters.query, "external_id": filters.external_id}

    @app.get("/item", response_model=Item)
    async def item():
        return {"name": "a", "product_id": "p"}

    @app.post("/form")
    async def form(request: lib.Request):
        before = request._form
        first = await request.form()
        second = await request.form()
        return {
            "before": before,
            "cached": request._form is first,
            "same": first is second,
            "field": first["field"],
        }

    return app


def get(lib, path, **kwargs):
    with TestClient(build(lib)) as client:
        response = client.request(kwargs.pop("method", "GET"), path, **kwargs)
    return response.status_code, response.json()


@pytest.mark.parametrize("version", ["old", "new"])
def test_query_model_validation_reads_contextvars_of_a_middleware(version):
    url = "/filters?query=x&external_id=1&external_id=2"
    headers = {"x-version": version}
    expected = {"query": "x", "external_id": None if version == "old" else [1, 2]}
    assert get(fastapi, url, headers=headers) == get(fastrapi, url, headers=headers) == (200, expected)


@pytest.mark.parametrize("version", ["old", "new"])
def test_response_serialization_reads_contextvars_of_a_middleware(version):
    headers = {"x-version": version}
    expected = {"name": "a"} if version == "old" else {"name": "a", "product_id": "p"}
    assert get(fastapi, "/item", headers=headers) == get(fastrapi, "/item", headers=headers) == (200, expected)


def test_form_is_cached_on_the_request():
    expected = (200, {"before": None, "cached": True, "same": True, "field": "v"})
    form = {"method": "POST", "data": {"field": "v"}}
    assert get(fastapi, "/form", **dict(form)) == get(fastrapi, "/form", **dict(form)) == expected
