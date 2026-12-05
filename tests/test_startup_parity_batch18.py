"""Startup and error-path parity fixes, batch 18: each test compares fastrapi with FastAPI 0.162."""

import fastapi
import pytest
from fastapi.testclient import TestClient
from starlette.responses import JSONResponse

import fastrapi


@pytest.mark.parametrize("lib", [fastapi, fastrapi])
@pytest.mark.parametrize("key", [Exception, 500])
def test_middleware_error_reaches_the_server_error_handler(lib, key):
    app = lib.FastAPI()
    app.get("/")(lambda: 1)

    @app.middleware("http")
    async def broken(request, call_next):
        raise ValueError("boom")

    @app.exception_handler(key)
    async def handler(request, exc):
        return JSONResponse({"path": request.url.path, "error": str(exc)}, status_code=500)

    response = TestClient(app, raise_server_exceptions=False).get("/")
    assert (response.status_code, response.json()) == (500, {"path": "/", "error": "boom"})
    with pytest.raises(ValueError, match="boom"):
        TestClient(app).get("/")


@pytest.mark.parametrize("lib", [fastapi, fastrapi])
def test_none_returns(lib):
    app = lib.FastAPI(sync_to_threadpool=False) if lib is fastrapi else lib.FastAPI()
    app.get("/none")(lambda: None)

    @app.get("/redirect", response_class=lib.responses.RedirectResponse)
    def redirect():
        return None

    client = TestClient(app)
    response = client.get("/none")
    assert (response.status_code, response.text) == (200, "null")
    response = client.get("/redirect", follow_redirects=False)
    assert (response.status_code, response.headers["location"]) == (307, "None")


@pytest.mark.parametrize("lib", [fastapi, fastrapi])
def test_native_telemetry_attribute(lib):
    app = lib.FastAPI()
    native = app._native_telemetry
    assert type(native).__name__ == "NativeTelemetry"
    assert native is app._native_telemetry
    assert native.config is app._telemetry


@pytest.mark.parametrize("lib", [fastapi, fastrapi])
def test_request_from_scope_reads_its_headers(lib):
    scope = {
        "type": "http",
        "method": "GET",
        "path": "/",
        "query_string": b"",
        "headers": [(b"x-token", b"1"), (b"cookie", b"a=b")],
    }
    request = lib.Request(scope)
    assert request.headers["x-token"] == "1"
    assert request.cookies == {"a": "b"}


@pytest.mark.parametrize("lib", [fastapi, fastrapi])
@pytest.mark.parametrize("is_async", [True, False])
def test_server_error_handler_gets_the_middleware_request(lib, is_async):
    app = lib.FastAPI()
    app.get("/")(lambda: 1)

    def broken(request, call_next):
        request.state.seen = "yes"
        raise ValueError("boom")

    async def broken_async(request, call_next):
        broken(request, call_next)

    app.middleware("http")(broken_async if is_async else broken)

    @app.exception_handler(Exception)
    def handler(request, exc):
        body = {"state": request.state.seen, "client": request.client.host}
        return JSONResponse(body, status_code=500)

    response = TestClient(app, raise_server_exceptions=False).get("/")
    assert (response.status_code, response.json()) == (
        500,
        {"state": "yes", "client": "testclient"},
    )


@pytest.mark.parametrize("lib", [fastapi, fastrapi])
def test_redirect_route_quotes_the_returned_url(lib):
    app = lib.FastAPI()

    @app.get("/space", response_class=lib.responses.RedirectResponse)
    def space():
        return "/a b?x=ü"

    @app.get("/number", response_class=lib.responses.RedirectResponse)
    def number():
        return 5

    client = TestClient(app)
    response = client.get("/space", follow_redirects=False)
    assert (response.status_code, response.headers["location"]) == (307, "/a%20b?x=%C3%BC")
    response = client.get("/number", follow_redirects=False)
    assert (response.status_code, response.headers["location"]) == (307, "5")


@pytest.mark.parametrize("lib", [fastapi, fastrapi])
def test_request_from_scope_parses_cookies_like_starlette(lib):
    scope = {
        "type": "http",
        "method": "GET",
        "path": "/",
        "query_string": b"",
        "headers": [(b"cookie", b'a=1; b="x y"; c;; bad name=2')],
    }
    assert lib.Request(scope).cookies == {"a": "1", "b": "x y", "": "c", "bad name": "2"}
    with pytest.raises(KeyError):
        lib.Request({"type": "http"}).headers


@pytest.mark.parametrize("lib", [fastapi, fastrapi])
def test_request_cookies_are_unquoted(lib):
    app = lib.FastAPI()

    @app.get("/")
    def read(request: lib.Request):
        return request.cookies

    response = TestClient(app).get("/", headers={"cookie": 'a="x y"; c'})
    assert response.json() == {"a": "x y", "": "c"}
