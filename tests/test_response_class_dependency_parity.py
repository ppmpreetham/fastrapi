"""Parity with FastAPI 0.162 for custom response classes, plain values on built-in response
classes, and sync dependencies of async endpoints on the native server."""

import asyncio
import datetime
import json
import threading
import time
from concurrent.futures import ThreadPoolExecutor

import fastapi
from fastapi.testclient import TestClient

import fastrapi
from conftest import LiveServerTestClient


def new_app(lib):
    return lib.FastAPI() if lib is fastapi else lib.FastrAPI()


def build_responses(lib):
    responses = lib.responses
    app = new_app(lib)

    class Upper(responses.PlainTextResponse):
        def render(self, content):
            return content.upper().encode()

    class Custom(responses.PlainTextResponse):
        media_type = "text/x-custom"

    class Latin(responses.HTMLResponse):
        charset = "latin-1"

    class Thing(responses.Response):
        media_type = "application/x-thing"

        def render(self, content):
            return ("<" + json.dumps(content) + ">").encode()

    app.get("/upper", response_class=Upper)(lambda: "abc")
    app.get("/media", response_class=Custom)(lambda: "hi")
    app.get("/latin", response_class=Latin)(lambda: "é")
    app.get("/thing", response_class=Thing, status_code=201)(lambda: {"x": 1})
    app.get("/thing-date", response_class=Thing)(lambda: datetime.date(2020, 1, 2))
    app.get("/instance")(lambda: Thing({"y": 2}))
    app.get("/instance-upper")(lambda: Upper("abc"))
    app.get("/text-dict", response_class=responses.PlainTextResponse)(lambda: {"a": 1})
    app.get("/text-list", response_class=responses.PlainTextResponse)(lambda: [1])
    app.get("/text-int", response_class=responses.PlainTextResponse)(lambda: 5)
    app.get("/text-none", response_class=responses.PlainTextResponse)(lambda: None)
    app.get("/text-date", response_class=responses.PlainTextResponse)(lambda: datetime.date(2020, 1, 2))
    app.get("/text-model", response_class=responses.PlainTextResponse, response_model=int)(lambda: "3")
    app.get("/html-none", response_class=responses.HTMLResponse)(lambda: None)
    app.get("/html-bytes", response_class=responses.HTMLResponse)(lambda: b"by")
    app.get("/html-dict", response_class=responses.HTMLResponse)(lambda: {"a": 1})
    app.get("/stream-iter", response_class=responses.StreamingResponse)(lambda: iter(["a", "b"]))
    app.get("/stream-list", response_class=responses.StreamingResponse)(lambda: ["a", "b"])
    return app


RESPONSE_PATHS = [
    "/upper",
    "/media",
    "/latin",
    "/thing",
    "/thing-date",
    "/instance",
    "/instance-upper",
    "/text-dict",
    "/text-list",
    "/text-int",
    "/text-none",
    "/text-date",
    "/text-model",
    "/html-none",
    "/html-bytes",
    "/html-dict",
    "/stream-iter",
    "/stream-list",
]


def summary(response):
    return response.status_code, response.headers.get("content-type"), response.content


def test_response_classes_match_fastapi():
    expected = TestClient(build_responses(fastapi), raise_server_exceptions=False)
    with LiveServerTestClient(build_responses(fastrapi)) as actual:
        for path in RESPONSE_PATHS:
            assert summary(actual.get(path)) == summary(expected.get(path)), path


def build_dependencies(lib):
    app = new_app(lib)

    def where():
        try:
            asyncio.get_running_loop()
            running = True
        except RuntimeError:
            running = False
        return {"main": threading.current_thread() is threading.main_thread(), "loop": running}

    def slow():
        time.sleep(0.3)
        return 1

    @app.get("/where")
    async def where_route(value=lib.Depends(where)):
        return value

    @app.get("/slow")
    async def slow_route(value=lib.Depends(slow)):
        return value

    return app


def test_sync_dependency_of_async_endpoint_runs_off_the_loop():
    expected = TestClient(build_dependencies(fastapi)).get("/where").json()
    with LiveServerTestClient(build_dependencies(fastrapi)) as client:
        assert client.get("/where").json() == expected == {"main": False, "loop": False}


def test_blocking_sync_dependencies_of_async_endpoints_overlap():
    requests = 2
    with LiveServerTestClient(build_dependencies(fastrapi)) as client:
        client.get("/where")
        with ThreadPoolExecutor(requests) as pool:
            started = time.perf_counter()
            values = list(pool.map(lambda _: client.get("/slow").json(), range(requests)))
            elapsed = time.perf_counter() - started
    assert values == [1] * requests
    assert elapsed < 0.55
