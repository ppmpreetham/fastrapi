"""Middleware, security and WebSocket parity fixes, batch 22: each test compares fastrapi with FastAPI 0.162."""

import asyncio
import datetime
import importlib
import json
import math

import fastapi
import pytest
from fastapi.testclient import TestClient
from starlette.websockets import WebSocketDisconnect

import fastrapi

LIBS = pytest.mark.parametrize("lib", [fastapi, fastrapi])


def middleware_module(lib, name):
    """The middleware module of the library; FastAPI has no `sessions`, so Starlette's is used."""
    package = "starlette" if lib is fastapi and name == "sessions" else lib.__name__
    return importlib.import_module(f"{package}.middleware.{name}")


def first_message(app, headers, server):
    """The `http.response.start` message for one GET of `/` with the given scope parts."""
    messages = []

    async def receive():
        return {"type": "http.request", "body": b"", "more_body": False}

    async def send(message):
        messages.append(message)

    scope = {
        "type": "http",
        "asgi": {"version": "3.0"},
        "http_version": "1.1",
        "method": "GET",
        "scheme": "http",
        "path": "/",
        "raw_path": b"/",
        "root_path": "",
        "query_string": b"",
        "headers": headers,
        "client": ("1.2.3.4", 5),
        "server": server,
    }
    asyncio.run(app(scope, receive, send))
    return messages[0]


@LIBS
def test_trusted_host_and_https_redirect_parse_the_host_header(lib):
    trusted = lib.FastAPI()
    trusted.add_middleware(
        middleware_module(lib, "trustedhost").TrustedHostMiddleware,
        allowed_hosts=["example.com", "*.foo.org"],
    )
    trusted.get("/")(lambda: 1)
    client = TestClient(trusted)
    statuses = [client.get("/", headers={"host": host}).status_code for host in ("example.com:abc", "a b.foo.org", "a.foo.org:9")]
    assert statuses == [400, 400, 200]

    secure = lib.FastAPI()
    secure.add_middleware(middleware_module(lib, "httpsredirect").HTTPSRedirectMiddleware)
    secure.get("/")(lambda: 1)
    locations = [
        dict(first_message(secure, headers, ("t", 8000))["headers"])[b"location"]
        for headers in ([(b"host", b"")], [(b"host", b"Ex.COM:80")], [(b"host", b"Ex.COM:8443")])
    ]
    assert locations == [b"https://t:8000/", b"https://ex.com/", b"https://Ex.COM:8443/"]


@LIBS
def test_http_basic_rejects_non_ascii_base64(lib):
    security = importlib.import_module(f"{lib.__name__}.security")
    app = lib.FastAPI()

    @app.get("/")
    def read(credentials=lib.Depends(security.HTTPBasic(auto_error=False))):
        return credentials and [credentials.username, credentials.password]

    client = TestClient(app)
    response = client.get("/", headers={"Authorization": "Basic dTpwé".encode("latin-1")})
    assert (response.status_code, response.headers["www-authenticate"]) == (401, "Basic")
    assert client.get("/", headers={"Authorization": "Basic dTpw"}).json() == ["u", "p"]


@LIBS
def test_websocket_scope_has_decoded_path_endpoint_router_and_state(lib):
    app = lib.FastAPI()
    seen = {}

    @app.websocket("/w/{name}")
    async def endpoint(websocket: lib.WebSocket, name: str):
        scope = websocket.scope
        seen.update(
            path=scope["path"],
            raw_path=scope["raw_path"],
            params=scope["path_params"],
            endpoint=scope["endpoint"] is endpoint,
            router=scope["router"] is app.router,
            state=scope["state"],
        )
        await websocket.accept()
        await websocket.close()

    with TestClient(app).websocket_connect("/w/a%20b") as session, pytest.raises(WebSocketDisconnect):
        session.receive_text()
    assert seen == {
        "path": "/w/a b",
        "raw_path": b"/w/a%20b",
        "params": {"name": "a b"},
        "endpoint": True,
        "router": True,
        "state": {},
    }


@LIBS
def test_websocket_send_json_types_and_disconnect_args(lib):
    app = lib.FastAPI()
    errors = []

    @app.websocket("/")
    async def endpoint(websocket: lib.WebSocket):
        await websocket.accept()
        for value in (datetime.date(2020, 1, 1), {1}, b"x"):
            try:
                await websocket.send_json(value)
            except TypeError as error:
                errors.append(str(error))
        await websocket.send_json({"a": math.nan, "é": [1.5]})
        await websocket.close()

    with TestClient(app).websocket_connect("/") as session:
        assert session.receive_text() == '{"a":NaN,"é":[1.5]}'
    assert errors == [
        "Object of type date is not JSON serializable",
        "Object of type set is not JSON serializable",
        "Object of type bytes is not JSON serializable",
    ]
    disconnect = lib.WebSocketDisconnect(1001, "x")
    assert (disconnect.args, repr(disconnect), lib.WebSocketDisconnect().reason) == (
        (1001, "x"),
        "WebSocketDisconnect(1001, 'x')",
        "",
    )


@LIBS
def test_websocket_receive_json_uses_json_loads(lib):
    app = lib.FastAPI()
    received = []

    @app.websocket("/")
    async def endpoint(websocket: lib.WebSocket):
        await websocket.accept()
        received.append(await websocket.receive_json())
        received.append(await websocket.receive_json(mode="binary"))
        try:
            await websocket.receive_json()
        except json.JSONDecodeError as error:
            received.append(error.msg)
        await websocket.close()

    with TestClient(app).websocket_connect("/") as session:
        session.send_text("[NaN, 1e400, 123456789012345678901234567890]")
        session.send_bytes(b'{"a": -Infinity}')
        session.send_text("{x")
        with pytest.raises(WebSocketDisconnect):
            session.receive_text()
    assert repr(received) == repr(
        [[math.nan, math.inf, 123456789012345678901234567890], {"a": -math.inf}, "Expecting property name enclosed in double quotes"]
    )


@LIBS
def test_session_payload_errors_and_gzip_file(lib, tmp_path):
    app = lib.FastAPI()
    app.add_middleware(middleware_module(lib, "sessions").SessionMiddleware, secret_key="k")

    @app.get("/set")
    def set_session(request: lib.Request):
        request.session["n"] = 1
        return 1

    @app.get("/date")
    def set_date(request: lib.Request):
        request.session["d"] = datetime.date(2020, 1, 1)
        return 1

    @app.get("/boom")
    def boom(request: lib.Request):
        request.session["n"] = 1
        raise RuntimeError("boom")

    client = TestClient(app, raise_server_exceptions=False)
    assert client.get("/set").headers["set-cookie"].startswith("session=eyJuIjogMX0=.")
    for path in ("/date", "/boom"):
        response = client.get(path)
        assert (response.status_code, "set-cookie" in response.headers) == (500, False)

    (tmp_path / "small.txt").write_bytes(b"hello\n")
    (tmp_path / "large.txt").write_bytes(b"x" * 2000)
    zipped = lib.FastAPI()
    zipped.add_middleware(middleware_module(lib, "gzip").GZipMiddleware, minimum_size=10)
    responses = importlib.import_module(f"{lib.__name__}.responses")
    zipped.get("/{name}")(lambda name: responses.FileResponse(tmp_path / name))
    small = TestClient(zipped).get("/small.txt", headers={"accept-encoding": "gzip"})
    assert (small.headers.get("content-encoding"), small.headers["content-length"]) == (None, "6")
    large = TestClient(zipped).get("/large.txt", headers={"accept-encoding": "gzip"})
    assert large.headers["content-encoding"] == "gzip"
    assert "content-length" in large.headers


@LIBS
def test_content_length_of_middleware_cors_and_static_responses(lib, tmp_path):
    app = lib.FastAPI()

    @app.middleware("http")
    async def passthrough(request, call_next):
        return await call_next(request)

    app.add_middleware(
        middleware_module(lib, "cors").CORSMiddleware,
        allow_origins=["https://a.com"],
        allow_methods=["GET"],
    )
    app.get("/json")(lambda: {"hello": "world"})

    @app.get("/boom")
    def boom():
        raise RuntimeError("boom")

    staticfiles = importlib.import_module(f"{lib.__name__}.staticfiles")
    app.mount("/static", staticfiles.StaticFiles(directory=tmp_path))
    client = TestClient(app, raise_server_exceptions=False)
    preflight = {"origin": "https://a.com", "access-control-request-method": "GET"}
    denied = {"origin": "https://b.com", "access-control-request-method": "PUT"}
    lengths = [
        client.get("/json").headers.get("content-length"),
        client.options("/json", headers=preflight).headers.get("content-length"),
        client.options("/json", headers=denied).headers.get("content-length"),
        client.get("/static/missing.txt").headers.get("content-length"),
        client.post("/static/missing.txt").headers.get("content-length"),
    ]
    assert lengths == ["17", "2", "30", "22", "31"]
    crashed = client.get("/boom", headers={"origin": "https://a.com"})
    assert (crashed.status_code, "access-control-allow-origin" in crashed.headers) == (500, False)
