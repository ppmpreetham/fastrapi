"""Parity with FastAPI 0.162 for app copies, route method arguments, path convertors and mounts."""

import copy
import pathlib
import uuid

import fastapi
import pytest
from fastapi.staticfiles import StaticFiles as StarletteStaticFiles
from fastapi.testclient import TestClient

import fastrapi
from conftest import LiveServerTestClient
from fastrapi.staticfiles import StaticFiles


def new_app(lib, **kwargs):
    return lib.FastAPI(**kwargs) if lib is fastapi else lib.FastrAPI(**kwargs)


def error_of(call):
    with pytest.raises(Exception) as caught:
        call()
    return type(caught.value), str(caught.value)


def both(run):
    assert run(fastrapi) == run(fastapi)


def responses(build, requests):
    """The status, path of the location and body of each request, for both libraries."""

    def answers(client):
        result = []
        for path in requests:
            response = client.get(path, follow_redirects=False)
            location = response.headers.get("location", "")
            result.append((response.status_code, location.split("://", 1)[-1].partition("/")[2], response.text))
        return result

    with LiveServerTestClient(build(fastrapi)) as actual:
        got = answers(actual)
    assert got == answers(TestClient(build(fastapi)))


def test_copy_shares_the_router_and_state():
    def run(lib):
        app = new_app(lib, title="t")

        @app.get("/a")
        def a():
            return 1

        clone = copy.copy(app)
        clone.title = "changed"
        return (
            clone is app,
            clone.router is app.router,
            clone.state is app.state,
            clone.routes == app.routes,
            app.title,
            clone.title,
        )

    both(run)


@pytest.mark.parametrize(
    "call",
    [
        lambda app: app.get("/x", "y"),
        lambda app: app.post("/x", "y", tags=[]),
        lambda app: app.api_route("/x", ["GET"]),
        lambda app: app.websocket("/x", "n", "z", dependencies=[]),
        lambda app: app.add_api_route("/x", len, "z"),
        lambda app: app.add_api_websocket_route("/x", len, "n", "z"),
        lambda app: app.get("/x", route_class_override=None),
        lambda app: app.api_route("/x", route_class_override=None),
        lambda app: app.get("/x", strict_content_type=False),
        lambda app: app.api_route("/x", strict_content_type=False),
        lambda app: app.get("/x")("not callable"),
    ],
)
def test_route_method_argument_errors(call):
    def run(lib):
        app_error = error_of(lambda: call(new_app(lib)))
        router_error = error_of(lambda: call(lib.APIRouter()))
        return app_error[0], app_error[1].replace("FastAPI.", ""), router_error[0], router_error[1].replace("APIRouter.", "")

    both(run)


def test_only_router_add_api_route_takes_route_class_override():
    def run(lib):
        router = lib.APIRouter()
        router.add_api_route("/x", lambda: 1, route_class_override=None)
        app_error = error_of(lambda: new_app(lib).add_api_route("/x", len, route_class_override=None))
        return [sorted(route.methods) for route in router.routes], app_error[0], app_error[1].replace("FastAPI.", "")

    both(run)


def test_unused_dependencies_are_not_checked():
    def run(lib):
        lib.APIRouter(dependencies=[lambda: 1])
        new_app(lib).include_router(lib.APIRouter(), dependencies=[lambda: 1])
        app = new_app(lib, dependencies=[lambda: 1])
        return error_of(lambda: app.get("/x")(lambda: 1))

    both(run)


def test_api_route_is_one_route_with_all_its_methods():
    def run(lib):
        app = new_app(lib)

        @app.api_route("/m", methods=["get", "post"])
        def m():
            return 1

        app.add_api_route("/s", m, methods={"put", "delete"})
        return [(type(route).__name__, sorted(route.methods)) for route in app.routes if route.path in ("/m", "/s")]

    both(run)


def test_setup_adds_the_documentation_routes_again():
    def run(lib):
        app = new_app(lib)
        before = len(app.routes)
        app.setup()
        return before, len(app.routes)

    both(run)


def test_later_setup_routes_come_after_the_user_routes_of_that_time():
    def run(lib):
        app = new_app(lib)
        app.get("/a")(lambda: 1)
        app.setup()
        app.get("/b")(lambda: 1)
        app.setup()
        return [(type(route).__name__, route.path) for route in app.routes]

    both(run)


def unresolved_annotation_app(lib):
    app = new_app(lib)

    def read(q: "MissingType"):  # noqa: F821 - the name is missing on purpose
        return 1

    app.get("/x")(read)
    app.get("/ok")(lambda: 1)
    return app


def test_unresolved_annotation_fails_the_openapi_document():
    def run(lib):
        failure = error_of(unresolved_annotation_app(lib).openapi)
        return failure[0].__name__, "is not fully defined" in failure[1]

    both(run)
    requests = ["/openapi.json", "/ok", "/docs"]
    with LiveServerTestClient(unresolved_annotation_app(fastrapi)) as actual:
        got = [(actual.get(path).status_code, path) for path in requests]
    expected = TestClient(unresolved_annotation_app(fastapi), raise_server_exceptions=False)
    assert got == [(expected.get(path).status_code, path) for path in requests]


def test_servers_default_and_openapi_routes_version():
    def run(lib):
        app = new_app(lib)
        before = app._openapi_routes_version
        app.openapi()
        given = new_app(lib, servers=[{"url": "/x"}]).servers
        return app.servers, new_app(lib, servers=None).servers, given, before, app._openapi_routes_version is not None

    both(run)


def test_static_files_take_a_path_like_directory(tmp_path):
    (tmp_path / "a.txt").write_text("a")
    assert StaticFiles(directory=pathlib.Path(tmp_path)).directory == str(tmp_path)
    StarletteStaticFiles(directory=pathlib.Path(tmp_path))


def test_empty_path_remainder_and_typed_convertors():
    def build(lib):
        app = new_app(lib)

        @app.get("/p/{x:path}")
        def p(x: str):
            return {"x": x}

        @app.get("/u/{x:uuid}")
        def u(x: str):
            return {"x": x}

        @app.get("/i/{x:int}")
        def i(x: str):
            return {"x": x}

        @app.get("/n/{x:uuid}")
        def n(x):
            return {"type": type(x).__name__}

        @app.get("/k/{x:int}")
        def k(x: int):
            return {"x": x}

        return app

    responses(build, ["/p/", "/p", "/p/a/b", f"/u/{uuid.UUID(int=5)}", "/i/5", f"/n/{uuid.UUID(int=5)}", "/k/7"])


def test_mount_path_without_trailing_slash():
    def build(lib):
        app = new_app(lib)
        sub = new_app(lib)

        @sub.get("/")
        def root():
            return "root"

        @sub.get("/i")
        def item():
            return "i"

        app.mount("/m", sub)
        return app

    responses(build, ["/m", "/m?q=1", "/m/", "/m/i", "/m//i"])


def test_debug_is_fixed_when_the_server_starts():
    def build(lib):
        app = new_app(lib)

        @app.get("/ok")
        def ok():
            return 1

        @app.get("/boom")
        def boom():
            raise RuntimeError("boom")

        return app

    app = build(fastrapi)
    with LiveServerTestClient(app) as actual:
        actual.get("/ok")
        app.debug = True
        got = actual.get("/boom")
    app = build(fastapi)
    client = TestClient(app, raise_server_exceptions=False)
    client.get("/ok")
    app.debug = True
    expected = client.get("/boom")
    assert (got.status_code, got.text) == (expected.status_code, expected.text)
