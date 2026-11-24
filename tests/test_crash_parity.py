"""Apps that FastAPI serves and that used to panic or crash fastrapi: root mounts,
duplicate routes and cyclic or deep data."""

import subprocess
from pathlib import Path
import sys
import textwrap

import fastapi
import pytest
from fastapi.staticfiles import StaticFiles as FastAPIStaticFiles
from fastapi.testclient import TestClient
from starlette.applications import Starlette
from starlette.responses import PlainTextResponse
from starlette.routing import Route

import fastrapi
from conftest import LiveServerTestClient
from fastrapi.staticfiles import StaticFiles as FastrAPIStaticFiles


def new_app(lib, **kwargs):
    return lib.FastAPI(**kwargs) if lib is fastapi else lib.FastrAPI(**kwargs)


def responses(build, requests):
    """The (status, body) of each request, for fastapi and for fastrapi."""
    results = []
    for lib in (fastapi, fastrapi):
        app = build(lib)
        client = TestClient(app) if lib is fastapi else LiveServerTestClient(app)
        with client:
            results.append(
                [
                    (response.status_code, response.text)
                    for response in (
                        client.request(method, path, follow_redirects=False)
                        for method, path in requests
                    )
                ]
            )
    return results


def assert_same(build, requests):
    expected, actual = responses(build, requests)
    assert actual == expected


def with_routes(lib):
    app = new_app(lib)

    @app.get("/api/x")
    def x():
        return {"x": 1}

    @app.post("/api/x")
    def x_post():
        return {"post": 1}

    @app.get("/p/{i}")
    def p(i: int):
        return {"i": i}

    return app


ROOT_REQUESTS = [
    ("GET", "/api/x"),
    ("POST", "/api/x"),
    ("GET", "/p/3"),
    ("GET", "/hello"),
    ("GET", "/"),
    ("GET", "/a.txt"),
    ("GET", "/hi"),
    ("GET", "/nope"),
    ("GET", "/api/x/"),
]


def test_root_mount_of_a_sub_app():
    def build(lib):
        app = with_routes(lib)
        sub = new_app(lib)

        @sub.get("/hello")
        def hello():
            return {"sub": 1}

        app.mount("/", sub)
        return app

    assert_same(build, ROOT_REQUESTS)


def test_root_mount_of_static_files_spa(tmp_path):
    (tmp_path / "index.html").write_text("<h1>spa</h1>")
    (tmp_path / "a.txt").write_text("hello")

    def build(lib):
        app = with_routes(lib)
        static_files = FastAPIStaticFiles if lib is fastapi else FastrAPIStaticFiles
        app.mount("/", static_files(directory=str(tmp_path), html=True))
        return app

    expected, actual = responses(build, ROOT_REQUESTS)
    # the 404 body of a static mount is a known difference (text vs JSON), the status is not.
    assert [status for status, _ in actual] == [status for status, _ in expected]
    assert [body for status, body in actual if status == 200] == [
        body for status, body in expected if status == 200
    ]


def test_root_mount_of_a_starlette_app_with_no_routes():
    def build(lib):
        app = new_app(lib)

        async def hi(request):
            return PlainTextResponse("star " + request.url.path)

        app.mount("/", Starlette(routes=[Route("/hi", hi)]))
        return app

    assert_same(build, [("GET", "/hi"), ("GET", "/nope"), ("GET", "/")])


def test_user_routes_on_the_docs_paths():
    def build(lib):
        app = new_app(lib)

        @app.get("/docs")
        def docs():
            return "mine"

        @app.get("/openapi.json")
        def spec():
            return "myspec"

        @app.post("/docs")
        def docs_post():
            return "posted"

        @app.get("/docs/oauth2-redirect")
        def redirect():
            return "mine"

        return app

    expected, actual = responses(
        build,
        [("GET", "/docs"), ("GET", "/openapi.json"), ("POST", "/docs"), ("PUT", "/docs")],
    )
    assert [status for status, _ in actual] == [status for status, _ in expected]
    assert "swagger" in actual[0][1].lower()
    assert actual[1][1].startswith('{"openapi"')
    assert actual[2] == expected[2] == (200, '"posted"')


@pytest.mark.parametrize(
    "kwargs",
    [{"docs_url": "/d", "redoc_url": "/d"}, {"docs_url": "/o", "openapi_url": "/o"}],
)
def test_docs_settings_on_one_path(kwargs):
    path = kwargs["docs_url"]
    expected, actual = responses(lambda lib: new_app(lib, **kwargs), [("GET", path)])
    assert actual[0][0] == expected[0][0] == 200
    assert actual[0][1][:40] == expected[0][1][:40]


def test_duplicate_routes_keep_the_first():
    def build(lib):
        app = new_app(lib)

        @app.get("/x")
        def first():
            return "first"

        @app.get("/x")
        def second():
            return "second"

        @app.get("/i/{x}")
        def first_param(x: str):
            return "first" + x

        @app.get("/i/{x}")
        def second_param(x: str):
            return "second" + x

        return app

    assert_same(build, [("GET", "/x"), ("GET", "/i/1")])
    assert len(build(fastrapi).routes) == len(build(fastapi).routes)


def test_included_routers_match_in_include_order():
    def build(lib):
        app = new_app(lib)
        first, second = lib.APIRouter(), lib.APIRouter()

        @first.get("/x")
        def from_first():
            return "first"

        @second.get("/x")
        def from_second():
            return "second"

        @first.get("/y/{i}")
        def from_first_param(i: str):
            return "first"

        @second.get("/y/{i}")
        def from_second_param(i: str):
            return "second"

        app.include_router(first)

        @app.get("/z")
        def app_route():
            return "app"

        @app.get("/x")
        def app_x():
            return "app"

        app.include_router(second)
        return app

    assert_same(build, [("GET", "/x"), ("GET", "/y/1"), ("GET", "/z")])


def test_http_route_and_websocket_route_on_one_path():
    def build(lib):
        app = new_app(lib)

        @app.get("/w")
        def http_w():
            return "http"

        @app.websocket("/w")
        async def ws_w(websocket: lib.WebSocket):
            await websocket.accept()
            await websocket.close()

        @app.websocket("/only")
        async def ws_only(websocket: lib.WebSocket):
            await websocket.accept()
            await websocket.close()

        return app

    assert_same(build, [("GET", "/w"), ("GET", "/only")])


CYCLIC = textwrap.dedent(
    """
    import sys
    from fastrapi.encoders import jsonable_encoder

    class Node:
        def __init__(self):
            self.me = self

    looped = []
    looped.append(looped)
    nested = {}
    nested["self"] = nested
    for value in (looped, nested, Node()):
        try:
            jsonable_encoder(value)
        except RecursionError:
            print("RecursionError")
    deep = []
    for _ in range(500):
        deep = [deep]
    print(type(jsonable_encoder(deep)).__name__)
    """
)


def test_jsonable_encoder_raises_recursion_error_on_cyclic_data():
    run = subprocess.run(
        [sys.executable, "-c", CYCLIC], capture_output=True, text=True, timeout=120
    )
    assert run.returncode == 0, run.stderr
    assert run.stdout.split() == ["RecursionError"] * 3 + ["list"]


CYCLIC_RESPONSE = textwrap.dedent(
    """
    import sys
    sys.path.insert(0, sys.argv[1])
    import fastrapi
    from conftest import LiveServerTestClient

    app = fastrapi.FastrAPI()

    @app.get("/cyclic")
    def cyclic():
        looped = []
        looped.append(looped)
        return looped

    @app.get("/deep")
    async def deep():
        value = {}
        for _ in range(500):
            value = {"a": value}
        return value

    with LiveServerTestClient(app) as client:
        print("status", client.get("/cyclic").status_code)
        print("status", client.get("/deep").status_code)
    """
)


def test_cyclic_return_value_gives_500():
    tests_dir = str(Path(__file__).parent)
    run = subprocess.run(
        [sys.executable, "-c", CYCLIC_RESPONSE, tests_dir],
        capture_output=True,
        text=True,
        timeout=120,
    )
    assert run.returncode == 0, run.stderr[-2000:]
    statuses = [line.split()[1] for line in run.stdout.splitlines() if line.startswith("status ")]
    assert statuses == ["500", "200"]
