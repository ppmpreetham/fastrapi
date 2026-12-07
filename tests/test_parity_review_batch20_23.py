"""Review fixes of batches 20 to 23: each test compares fastrapi with FastAPI 0.162."""

import asyncio
import base64
import time
from typing import Annotated

import fastapi
import pytest
from fastapi.testclient import TestClient
from starlette.middleware.sessions import SessionMiddleware

import fastrapi

LIBS = pytest.mark.parametrize("lib", [fastapi, fastrapi])


def submodule(lib, name):
    return __import__(f"{lib.__name__}.{name}", fromlist=["_"])


def test_session_cookie_is_written_like_json_dumps():
    def payload(lib):
        app = lib.FastAPI()

        @app.get("/")
        def write(request: lib.Request):
            request.session.update({"k": "é\U0001f600/\x7f", "n": [1, 2.5, 1e16, None, True]})

        middleware = SessionMiddleware if lib is fastapi else submodule(lib, "middleware.sessions").SessionMiddleware
        app.add_middleware(middleware, secret_key="x")
        cookie = TestClient(app).get("/").cookies["session"]
        return base64.b64decode(cookie.split(".")[0] + "==")

    assert payload(fastrapi) == payload(fastapi)


def test_gzip_compresses_a_small_call_next_response_and_skips_an_empty_one():
    def responses(lib):
        app = lib.FastAPI()

        @app.middleware("http")
        async def length(request, call_next):
            response = await call_next(request)
            response.headers["x-cl"] = response.headers.get("content-length", "none")
            return response

        @app.get("/small")
        def small():
            return {"a": 1}

        @app.get("/empty", status_code=204)
        def empty():
            return None

        app.add_middleware(submodule(lib, "middleware.gzip").GZipMiddleware, minimum_size=100)
        client = TestClient(app)
        return [
            {k: v for k, v in r.headers.items() if k in ("x-cl", "content-encoding", "vary")}
            for r in (client.get(path, headers={"accept-encoding": "gzip"}) for path in ("/small", "/empty"))
        ]

    assert responses(fastrapi) == responses(fastapi)


@LIBS
def test_stream_is_consumed_only_once_iterated(lib):
    app = lib.FastAPI()

    @app.post("/unread")
    async def unread(request: lib.Request):
        request.stream()
        return (await request.body()).decode()

    @app.post("/read")
    async def read(request: lib.Request):
        chunks = [chunk async for chunk in request.stream()]
        with pytest.raises(RuntimeError, match="Stream consumed"):
            await request.body()
        return b"".join(chunks).decode()

    client = TestClient(app)
    assert [client.post(path, content=b"abc").json() for path in ("/unread", "/read")] == ["abc", "abc"]


@LIBS
def test_multipart_skips_a_preamble_after_a_line_break(lib):
    app = lib.FastAPI()

    @app.post("/")
    def form(a: str = lib.Form()):
        return a

    body = b'\r\njunk--B\r\nContent-Disposition: form-data; name="a"\r\n\r\n1\r\n--B--\r\n'
    headers = {"content-type": "multipart/form-data; boundary=B"}
    assert TestClient(app).post("/", content=body, headers=headers).json() == "1"


def test_urlencoded_field_size_counts_raw_bytes():
    def parsed(lib):
        app = lib.FastAPI()

        @app.post("/")
        async def form(request: lib.Request):
            return dict(await request.form(max_part_size=4))

        headers = {"content-type": "application/x-www-form-urlencoded"}
        return TestClient(app).post("/", content=b"a=\xe9\xe9\xe9", headers=headers).json()

    assert parsed(fastrapi) == parsed(fastapi) == {"a": "ééé"}


def test_asgi_scope_root_paths_and_server_list():
    def scopes(lib):
        app = lib.FastAPI()
        sub = lib.FastAPI()

        def keys(request):
            scope = request.scope
            return {key: scope.get(key) for key in ("app_root_path", "root_path")} | {"base": str(request.base_url)}

        @app.get("/top")
        def top(request: lib.Request):
            return keys(request)

        @sub.get("/sub")
        def inner(request: lib.Request):
            return keys(request)

        app.mount("/m", sub)
        client = TestClient(app, root_path="/rp", base_url="https://example.org:8443")
        return [client.get(path, headers={"host": "bad host"}).json() for path in ("/rp/top", "/rp/m/sub")]

    assert scopes(fastrapi) == scopes(fastapi)


@LIBS
def test_websocket_scope_client(lib):
    app = lib.FastAPI()

    @app.websocket("/")
    async def socket(websocket: lib.WebSocket):
        await websocket.accept()
        await websocket.send_json(list(websocket.scope["client"]))
        await websocket.close()

    with TestClient(app).websocket_connect("/") as websocket:
        assert websocket.receive_json() == ["testclient", 50000]


@LIBS
def test_https_redirect_passes_a_scheme_other_than_http(lib):
    app = lib.FastAPI()

    @app.get("/")
    def root():
        return 1

    app.add_middleware(submodule(lib, "middleware.httpsredirect").HTTPSRedirectMiddleware)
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
        "scheme": "foo",
        "path": "/",
        "raw_path": b"/",
        "root_path": "",
        "query_string": b"",
        "headers": [(b"host", b"testserver")],
        "client": ("1.2.3.4", 5),
        "server": ("testserver", 80),
    }
    asyncio.run(app(scope, receive, send))
    assert messages[0]["status"] == 200


@LIBS
def test_websocket_dependency_cleanup_ends_before_the_client_leaves(lib):
    closed = []

    async def session():
        yield
        closed.append("session")

    def named(_: Annotated[None, lib.Depends(session)]):
        yield
        time.sleep(0.05)
        closed.append("named")

    app = lib.FastAPI()

    @app.websocket("/")
    async def socket(websocket: lib.WebSocket, _: Annotated[None, lib.Depends(named)]):
        await websocket.accept()
        await websocket.send_json(1)

    with TestClient(app).websocket_connect("/") as websocket:
        assert websocket.receive_json() == 1
    assert closed == ["named", "session"]
