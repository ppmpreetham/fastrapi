import inspect
import os
import tempfile

import fastapi
import pytest
from fastapi.testclient import TestClient

import fastrapi


def new_app(lib, **kwargs):
    return lib.FastAPI(**kwargs) if lib is fastapi else lib.FastrAPI(**kwargs)


def submodule(lib, name):
    return __import__(f"{lib.__name__}.{name}", fromlist=["_"])


def client(app):
    return TestClient(app, raise_server_exceptions=False, follow_redirects=False)


def both(run):
    assert run(fastrapi) == run(fastapi)


def test_gzip_matches_fastapi():
    def run(lib):
        gzip = submodule(lib, "middleware.gzip").GZipMiddleware
        app = new_app(lib)
        app.add_middleware(gzip, minimum_size=10)

        @app.get("/large")
        def large():
            return {"data": "x" * 500}

        @app.get("/small")
        def small():
            return {}

        @app.get("/image")
        def image():
            return lib.responses.Response(b"x" * 500, media_type="image/png")

        c = client(app)
        return list(inspect.signature(gzip).parameters), [
            (r.status_code, r.headers.get("content-encoding"), r.headers.get("vary"), r.content)
            for r in (
                c.get("/large", headers={"accept-encoding": "gzip"}),
                c.get("/large", headers={"accept-encoding": "identity"}),
                c.get("/small", headers={"accept-encoding": "gzip"}),
                c.get("/image", headers={"accept-encoding": "gzip"}),
            )
        ]

    both(run)


@pytest.mark.parametrize(
    ("origin", "method", "headers"),
    [
        ("https://a.com", "GET", "x-h"),
        ("https://b.com", "GET", "x-h"),
        ("https://a.com", "DELETE", "x-h"),
        ("https://a.com", "GET", "x-other"),
    ],
)
def test_cors_preflight_matches_fastapi(origin, method, headers):
    def run(lib):
        app = new_app(lib)
        app.add_middleware(
            submodule(lib, "middleware.cors").CORSMiddleware,
            allow_origins=["https://a.com"],
            allow_methods=["GET"],
            allow_headers=["x-h"],
        )

        @app.get("/c")
        def c():
            return {}

        r = client(app).options(
            "/c",
            headers={"origin": origin, "access-control-request-method": method, "access-control-request-headers": headers},
        )
        cors = {k: v for k, v in r.headers.items() if k.startswith("access-control") or k in ("vary", "allow")}
        return r.status_code, r.text, cors

    both(run)


@pytest.mark.parametrize("origins", [["https://a.com"], ["*"]])
def test_cors_simple_matches_fastapi(origins):
    def run(lib):
        app = new_app(lib)
        app.add_middleware(submodule(lib, "middleware.cors").CORSMiddleware, allow_origins=origins, expose_headers=["x-e"])

        @app.get("/c")
        def c():
            return {}

        c = client(app)
        return [
            {k: v for k, v in r.headers.items() if k.startswith("access-control") or k == "vary"}
            for r in (c.get("/c", headers={"origin": "https://a.com"}), c.get("/c"))
        ]

    both(run)


def test_middleware_order_matches_fastapi():
    def run(lib):
        app = new_app(lib)
        order = []

        @app.middleware("http")
        async def first(request, call_next):
            order.append("first")
            return await call_next(request)

        @app.middleware("http")
        async def second(request, call_next):
            order.append("second")
            return await call_next(request)

        @app.get("/")
        def root():
            return {}

        client(app).get("/")
        return order

    both(run)


def test_unhandled_errors_match_fastapi():
    def run(lib):
        app = new_app(lib)

        @app.middleware("http")
        async def broken(request, call_next):
            if request.url.path == "/mw":
                raise ValueError("mw")
            return await call_next(request)

        @app.get("/boom")
        def boom():
            raise ValueError("boom")

        c = client(app)
        responses = [(r.status_code, r.text, r.headers.get("content-type")) for r in (c.get("/mw"), c.get("/boom"))]
        with pytest.raises(ValueError, match="boom"):
            TestClient(app).get("/boom")
        return responses

    both(run)


def test_debug_traceback_matches_fastapi():
    def run(lib):
        app = new_app(lib, debug=True)

        @app.get("/boom")
        def boom():
            raise ValueError("boom")

        r = client(app).get("/boom")
        return r.status_code, r.headers.get("content-type"), "ValueError: boom" in r.text

    both(run)


def test_static_files_match_fastapi():
    directory = tempfile.mkdtemp()
    os.makedirs(os.path.join(directory, "sub"))
    with open(os.path.join(directory, "sub", "index.html"), "w") as f:
        f.write("<p>x</p>")
    with open(os.path.join(directory, "a.txt"), "w") as f:
        f.write("a")

    def run(lib):
        app = new_app(lib)
        app.mount("/st", submodule(lib, "staticfiles").StaticFiles(directory=directory, html=True), name="st")
        c = client(app)
        return [
            (r.status_code, r.headers.get("content-type"), r.headers.get("location"))
            for r in (c.get("/st/sub/"), c.get("/st/a.txt"), c.get("/st/sub"))
        ]

    both(run)


def test_request_client_matches_fastapi():
    def run(lib):
        app = new_app(lib)

        @app.get("/c")
        def c(request: lib.Request):
            host, port = request.client
            return {"host": host, "port": port, "named": request.client.host}

        return client(app).get("/c").json()

    both(run)


def test_routes_argument_matches_fastapi():
    def run(lib):
        def handler():
            return {"ok": 1}

        app = new_app(lib, routes=[submodule(lib, "routing").APIRoute("/r", handler)])
        return client(app).get("/r").json(), sorted(getattr(route, "path", "") for route in app.routes)

    both(run)


def test_invalid_cors_config_raises():
    # like Starlette, the middleware is made when the stack is built, so the error is raised then.
    app = fastrapi.FastrAPI()
    app.add_middleware(fastrapi.middleware.cors.CORSMiddleware, allow_origin_regex="(")
    with pytest.raises(ValueError):
        TestClient(app).get("/")


def test_error_in_context_middleware_gives_starlette_server_error():
    app = fastrapi.FastrAPI()

    @app.middleware("http")
    def failing(ctx):
        raise RuntimeError("boom")

    @app.get("/")
    def root():
        return 1

    response = TestClient(app, raise_server_exceptions=False).get("/")
    # the same response as Starlette's ServerErrorMiddleware.
    assert (response.status_code, response.text) == (500, "Internal Server Error")
    assert response.headers["content-type"] == "text/plain; charset=utf-8"


def test_builtin_middleware_is_matched_by_class_identity():
    class CORSMiddleware:
        def __init__(self, app, tag):
            self.app = app
            self.tag = tag

        async def __call__(self, scope, receive, send):
            async def tagged(message):
                if message["type"] == "http.response.start":
                    message["headers"] = [*message.get("headers", []), (b"x-tag", self.tag.encode())]
                await send(message)

            await self.app(scope, receive, tagged)

    def run(lib):
        trusted = submodule(lib, "middleware.trustedhost").TrustedHostMiddleware
        app = new_app(lib)
        app.add_middleware(CORSMiddleware, tag="user")
        app.add_middleware(trusted, allowed_hosts=["testserver"])
        app.add_middleware(trusted, allowed_hosts=["other"])

        @app.get("/x")
        def x():
            return 1

        response = client(app).get("/x")
        allowed = new_app(lib)
        allowed.add_middleware(trusted, allowed_hosts=["other", "testserver"])
        allowed.add_middleware(CORSMiddleware, tag="user")
        allowed.get("/x")(x)
        tagged = client(allowed).get("/x")
        return response.status_code, response.text, tagged.status_code, tagged.headers.get("x-tag")

    both(run)


def test_middleware_stack_does_not_import_optional_starlette_modules():
    # Starlette's SessionMiddleware module imports itsdangerous, an optional dependency, so
    # building a stack without sessions must not import it (FastAPI does not either).
    import subprocess
    import sys

    code = """
import asyncio, sys
from fastrapi import FastrAPI
app = FastrAPI()

@app.middleware("http")
async def passthrough(request, call_next):
    return await call_next(request)

@app.get("/")
def root():
    return 1

sent = []
async def receive():
    return {"type": "http.request", "body": b"", "more_body": False}
async def send(message):
    sent.append(message)
scope = {"type": "http", "method": "GET", "path": "/", "raw_path": b"/", "query_string": b"",
         "headers": [], "root_path": "", "scheme": "http", "server": ("t", 80), "client": ("c", 1)}
asyncio.run(app(scope, receive, send))
assert sent[0]["status"] == 200, sent[0]
assert "starlette.middleware.sessions" not in sys.modules
"""
    result = subprocess.run([sys.executable, "-c", code], capture_output=True, text=True)
    assert result.returncode == 0, result.stderr
