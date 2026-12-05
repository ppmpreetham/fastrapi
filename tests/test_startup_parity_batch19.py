"""Startup and ASGI-call parity fixes, batch 19: each test compares fastrapi with FastAPI 0.162."""

import asyncio
from typing import Annotated

import fastapi
import pytest
from fastapi.testclient import TestClient
from pydantic import BaseModel, ConfigDict, Field
from starlette.responses import PlainTextResponse
from starlette.routing import Route

import fastrapi


@pytest.mark.parametrize("lib", [fastapi, fastrapi])
def test_marked_low_priority_route_is_served(lib):
    router = lib.APIRouter()
    router._low_priority_routes.append(Route("/low", lambda request: PlainTextResponse("low")))
    router._mark_routes_changed()
    app = lib.FastAPI()
    app.include_router(router, prefix="/prefix")
    assert TestClient(app).get("/prefix/low").text == "low"


class Token(BaseModel):
    model_config = ConfigDict(extra="forbid")
    x_token: str = Field(alias="X-Token")


class Agent(BaseModel):
    user_agent: str = Field(alias="User-Agent")
    x: str


@pytest.mark.parametrize("lib", [fastapi, fastrapi])
def test_header_model_matches_uppercase_aliases(lib):
    app = lib.FastAPI()

    @app.get("/token")
    def token(headers: Annotated[Token, lib.Header()]):
        return headers.x_token

    @app.get("/agent")
    def agent(headers: Annotated[Agent, lib.Header()]):
        return headers.x

    client = TestClient(app)
    response = client.get("/token", headers={"X-Token": "t"})
    assert ["header", "x-token"] not in [error["loc"] for error in response.json()["detail"]]
    (error,) = client.get("/agent", headers={"User-Agent": "ua"}).json()["detail"]
    assert error["input"]["User-Agent"] == "ua"
    assert "user-agent" not in error["input"]


@pytest.mark.parametrize("lib", [fastapi, fastrapi])
def test_asgi_call_sets_root_path_and_app(lib):
    app = lib.FastAPI(root_path="/rp")
    app.get("/x")(lambda: 1)
    scope = {
        "type": "http",
        "method": "GET",
        "path": "/x",
        "raw_path": b"/x",
        "query_string": b"",
        "headers": [],
        "root_path": "",
        "scheme": "http",
        "server": ("testserver", 80),
        "client": ("testclient", 1),
        "http_version": "1.1",
        "asgi": {"version": "3.0"},
    }
    sent = []

    async def receive():
        return {"type": "http.request", "body": b"", "more_body": False}

    async def send(message):
        sent.append(message)

    asyncio.run(app(scope, receive, send))
    assert (scope["root_path"], scope["app"] is app, sent[0]["status"]) == ("/rp", True, 200)
