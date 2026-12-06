"""Response and ASGI parity fixes, batch 21: each test compares fastrapi with FastAPI 0.162."""

import asyncio
import contextlib
from collections.abc import Iterable

import fastapi
import pytest
from fastapi.testclient import TestClient
from pydantic import BaseModel
from starlette.background import BackgroundTask

import fastrapi

LIBS = pytest.mark.parametrize("lib", [fastapi, fastrapi])


def asgi_messages(app, path="/", **scope):
    """The messages that the app sends for one plain HTTP request."""
    messages = []

    async def receive():
        return {"type": "http.request", "body": b"", "more_body": False}

    async def send(message):
        messages.append(message)

    raw = {
        "type": "http",
        "asgi": {"version": "3.0"},
        "http_version": "1.1",
        "method": "GET",
        "scheme": "http",
        "path": path,
        "raw_path": path.encode(),
        "root_path": "",
        "query_string": b"",
        "headers": [(b"host", b"testserver")],
        "client": ("1.2.3.4", 5),
        "server": ("testserver", 80),
    }
    asyncio.run(app({**raw, **scope}, receive, send))
    return messages


@LIBS
def test_file_response_range_error_skips_background(lib, tmp_path):
    path = tmp_path / "a.txt"
    path.write_text("hello world")
    ran = []
    app = lib.FastAPI()

    @app.get("/")
    def file():
        return lib.responses.FileResponse(path, background=BackgroundTask(ran.append, 1))

    client = TestClient(app)
    assert [client.get("/", headers={"range": r}).status_code for r in ("bytes=100-200", "pages=1")] == [416, 400]
    assert ran == []
    assert client.get("/", headers={"range": "bytes=0-2"}).text == "hel"
    assert ran == [1]


@LIBS
def test_no_body_status_keeps_json_type_without_length(lib):
    app = lib.FastAPI()

    @app.get("/none", status_code=204)
    def none():
        return None

    @app.get("/injected")
    def injected(response: lib.Response):
        response.status_code = 204
        return {"a": 1}

    for path in ["/none", "/injected"]:
        start, body = asgi_messages(app, path)
        assert (start["status"], start["headers"], body["body"]) == (
            204,
            [(b"content-type", b"application/json")],
            b"",
        )


@LIBS
def test_plain_response_is_one_body_message(lib):
    app = lib.FastAPI()

    @app.get("/")
    def plain():
        return lib.responses.PlainTextResponse("hi")

    assert asgi_messages(app)[1:] == [{"type": "http.response.body", "body": b"hi"}]


@LIBS
def test_orjson_and_ujson_responses_warn_that_they_are_deprecated(lib):
    for name in ("ORJSONResponse", "UJSONResponse"):
        with pytest.warns(lib.exceptions.FastAPIDeprecationWarning, match=f"{name} is deprecated"):
            # FastAPI's class needs its JSON library; fastrapi writes the same JSON without it.
            with contextlib.suppress(AssertionError):
                getattr(lib.responses, name)({"a": 1})


@LIBS
def test_streaming_response_body_iterator_and_chunk_errors(lib):
    response = lib.responses.StreamingResponse(iter([b"a"]))
    assert type(response.body_iterator).__name__ == "async_generator"
    app = lib.FastAPI()

    @app.get("/")
    def stream():
        return lib.responses.StreamingResponse(iter([bytearray(b"a")]))

    with pytest.raises(AttributeError, match="'bytearray' object has no attribute 'encode'"):
        TestClient(app).get("/")


@LIBS
def test_http_exception_status_outside_http_range(lib):
    app = lib.FastAPI()

    @app.get("/")
    def fail():
        raise lib.HTTPException(status_code=0, detail="boom", headers={"x-a": "1"})

    start, body = asgi_messages(app)
    assert (start["status"], start["headers"], body["body"]) == (0, [(b"x-a", b"1")], b"")


@LIBS
def test_https_scheme_of_the_asgi_scope_is_kept(lib):
    https_redirect = __import__(f"{lib.__name__}.middleware.httpsredirect", fromlist=["_"])
    app = lib.FastAPI()
    app.add_middleware(https_redirect.HTTPSRedirectMiddleware)

    @app.get("/info")
    def info(request: lib.Request):
        return [str(request.url), request.scope["scheme"]]

    client = TestClient(app, base_url="https://sec.example.com:8443", follow_redirects=False)
    assert client.get("/info").json() == ["https://sec.example.com:8443/info", "https"]
    redirected = TestClient(app, follow_redirects=False).get("/info?a=1")
    assert (redirected.status_code, redirected.headers["location"]) == (307, "https://testserver/info?a=1")
    start, _ = asgi_messages(app, "/info", headers=[])
    assert start["status"] == 307


@LIBS
def test_bare_scalar_return_annotation_validates_the_response(lib):
    app = lib.FastAPI()

    @app.get("/int")
    def number() -> int:
        return "5"

    @app.get("/str")
    def text() -> str:
        return 1

    client = TestClient(app)
    assert client.get("/int").json() == 5
    with pytest.raises(lib.exceptions.ResponseValidationError):
        client.get("/str")


class Item(BaseModel):
    name: str
    price: float


@LIBS
def test_invalid_streamed_json_line_raises_response_validation_error(lib):
    app = lib.FastAPI()

    @app.get("/items")
    def items() -> Iterable[Item]:
        yield {"name": "valid", "price": 1.0}
        yield {"name": "invalid", "price": "not-a-number"}

    with pytest.raises(lib.exceptions.ResponseValidationError):
        TestClient(app).get("/items")
