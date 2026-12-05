"""Startup and error-path parity fixes, batch 17: each test compares fastrapi with FastAPI 0.162."""

import fastapi
import pytest
from fastapi.testclient import TestClient
from starlette.middleware import Middleware
from starlette.responses import JSONResponse

import fastrapi


class Tag:
    def __init__(self, app, name):
        self.app, self.name = app, name

    async def __call__(self, scope, receive, send):
        async def tagged(message):
            if message["type"] == "http.response.start":
                message["headers"] = [*message["headers"], (b"x-tag", self.name.encode())]
            await send(message)

        await self.app(scope, receive, tagged)


def tags(app) -> list[str]:
    return TestClient(app).get("/").headers.get_list("x-tag")


@pytest.mark.parametrize("lib", [fastapi, fastrapi])
def test_user_middleware_is_read_when_the_stack_is_built(lib):
    def make():
        app = lib.FastAPI(middleware=[Middleware(Tag, name="declared")])
        app.get("/")(lambda: 1)
        app.add_middleware(Tag, name="added")
        return app

    assert tags(make()) == ["declared", "added"]
    app = make()
    app.user_middleware.clear()
    assert tags(app) == []
    app = make()
    app.user_middleware.append(Middleware(Tag, name="inner"))
    app.user_middleware.insert(0, Middleware(Tag, name="outer"))
    assert tags(app) == ["inner", "declared", "added", "outer"]
    app = make()
    app.user_middleware = [Middleware(Tag, name="set")]
    assert tags(app) == ["set"]
    app = make()
    app.user_middleware = (Middleware(Tag, name="tuple"),)
    assert type(app.user_middleware) is tuple


@pytest.mark.parametrize("lib", [fastapi, fastrapi])
@pytest.mark.parametrize("with_handler", [False, True])
def test_debug_traceback_page(lib, with_handler):
    app = lib.FastAPI(debug=True)

    @app.get("/error")
    def error():
        raise ValueError("boom")

    if with_handler:
        app.exception_handler(Exception)(lambda request, exc: JSONResponse({"handled": True}, status_code=500))
    client = TestClient(app, raise_server_exceptions=False)
    html = client.get("/error", headers={"accept": "text/html"})
    assert html.status_code == 500
    assert html.headers["content-type"] == "text/html; charset=utf-8"
    assert "ValueError" in html.text and "<html>" in html.text
    plain = client.get("/error")
    assert plain.headers["content-type"] == "text/plain; charset=utf-8"
    assert plain.text.startswith("Traceback")


@pytest.mark.parametrize("lib", [fastapi, fastrapi])
def test_debug_traceback_page_of_async_endpoint_and_middleware(lib):
    app = lib.FastAPI(debug=True)

    @app.middleware("http")
    async def fail(request, call_next):
        if request.url.path == "/middleware":
            raise ValueError("middleware")
        return await call_next(request)

    @app.get("/endpoint")
    async def endpoint():
        raise ValueError("endpoint")

    client = TestClient(app, raise_server_exceptions=False)
    for path in ("/endpoint", "/middleware"):
        response = client.get(path, headers={"accept": "text/html"})
        assert response.status_code == 500
        assert response.headers["content-type"] == "text/html; charset=utf-8"
        assert path.strip("/") in response.text


@pytest.mark.parametrize("lib", [fastapi, fastrapi])
def test_docs_routes_405_and_trailing_slash(lib):
    app = lib.FastAPI()
    client = TestClient(app)
    for path in ("/docs", "/redoc", "/openapi.json", "/docs/oauth2-redirect"):
        response = client.post(path)
        assert response.status_code == 405
        assert response.headers["content-type"] == "application/json"
        assert response.json() == {"detail": "Method Not Allowed"}
        assert sorted(response.headers["allow"].split(", ")) == ["GET", "HEAD"]
        redirect = client.get(f"{path}/", follow_redirects=False)
        assert redirect.status_code == 307
        assert redirect.headers["location"] == f"http://testserver{path}"

    app = lib.FastAPI()
    app.exception_handler(405)(lambda request, exc: JSONResponse({"custom": True}, status_code=405))
    response = TestClient(app).post("/docs")
    assert response.json() == {"custom": True}
    assert "allow" not in response.headers
