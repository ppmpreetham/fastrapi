"""Regression tests for the review of the architecture refactor."""

import asyncio
import copy
import gc
import json
import weakref
from contextlib import asynccontextmanager

import fastapi
import pytest
from fastapi.testclient import TestClient

import fastrapi


def new_app(lib, **kwargs):
    return lib.FastAPI(**kwargs) if lib is fastapi else lib.FastrAPI(**kwargs)


def routes_read(lib):
    app = new_app(lib)
    app.routes
    return app


def copied(lib):
    return copy.copy(new_app(lib))


def copy_source(lib):
    app = new_app(lib)
    copy.copy(app)
    return app


def state_cycle(lib):
    app = new_app(lib)
    app.state.app = app
    return app


def mount_cycle(lib):
    app = new_app(lib)
    sub = new_app(lib)
    app.mount("/sub", sub)
    sub.state.parent = app
    return app


def middleware_cycle(lib):
    app = new_app(lib)

    @app.middleware("http")
    async def tag(request, call_next):
        app.title
        return await call_next(request)

    return app


def openapi_read(lib):
    app = new_app(lib)
    app.openapi()
    return app


@pytest.mark.parametrize(
    "make",
    [routes_read, copied, copy_source, state_cycle, mount_cycle, middleware_cycle, openapi_read],
)
def test_dropped_app_is_collected_like_fastapi(make):
    def alive(lib):
        refs = [weakref.ref(make(lib)) for _ in range(3)]
        gc.collect()
        gc.collect()
        return sum(ref() is not None for ref in refs)

    assert alive(fastrapi) == alive(fastapi) == 0


def test_mounted_app_openapi_can_change_the_parent_app():
    def run(lib):
        app = new_app(lib)
        sub = new_app(lib)
        errors = []

        def custom_openapi():
            try:
                app.title = "changed"
                app.state.seen = True
            except Exception as err:
                errors.append(repr(err))
            return type(sub).openapi(sub)

        sub.openapi = custom_openapi
        app.mount("/sub", sub)
        response = TestClient(app).get("/sub/openapi.json")
        return response.status_code, app.title, errors

    assert run(fastrapi) == run(fastapi) == (200, "changed", [])


def test_invalid_metrics_endpoint_raises_value_error():
    from fastrapi.prometheus import Instrumentator

    app = fastrapi.FastrAPI()
    with pytest.raises(ValueError, match="must start with '/'"):
        Instrumentator().expose(app, endpoint="metrics")
    Instrumentator().expose(app, endpoint="/metrics")


def test_router_flattening_does_not_hold_the_sub_router_borrow():
    sub = fastrapi.APIRouter()

    class CustomRoute(fastrapi.routing.APIRoute):
        pass

    class Route:
        @property
        def route(self):
            # python code that runs while the tree is flattened can change the router.
            sub.route_class = CustomRoute
            raise AttributeError("route")

    sub._low_priority_routes.append(Route())
    app = fastrapi.FastrAPI()
    app.include_router(sub)
    app.openapi()
    assert sub.route_class is CustomRoute


def test_second_lifespan_startup_keeps_the_new_state():
    @asynccontextmanager
    async def lifespan(app):
        yield {"resource": "ready"}

    app = fastrapi.FastrAPI(lifespan=lifespan)

    @app.get("/state")
    def state(request: fastrapi.Request):
        return {"resource": request.state.resource}

    async def get_state():
        sent = []

        async def receive():
            return {"type": "http.request", "body": b"", "more_body": False}

        async def send(message):
            sent.append(message)

        scope = {
            "type": "http",
            "asgi": {"version": "3.0"},
            "http_version": "1.1",
            "method": "GET",
            "path": "/state",
            "raw_path": b"/state",
            "query_string": b"",
            "root_path": "",
            "headers": [(b"host", b"test")],
            "client": ("127.0.0.1", 1),
        }
        await app(scope, receive, send)
        status = sent[0]["status"]
        body = b"".join(message.get("body", b"") for message in sent[1:])
        return status, json.loads(body)

    async def main():
        messages = asyncio.Queue()
        replies = asyncio.Queue()
        for kind in ("lifespan.startup", "lifespan.startup"):
            messages.put_nowait({"type": kind})

        async def send(message):
            replies.put_nowait(message["type"])

        task = asyncio.ensure_future(
            app({"type": "lifespan", "asgi": {"version": "3.0"}, "state": {}}, messages.get, send)
        )
        started = [await replies.get(), await replies.get()]
        result = await get_state()
        messages.put_nowait({"type": "lifespan.shutdown"})
        await task
        return started, result

    started, result = asyncio.run(main())
    assert started == ["lifespan.startup.complete", "lifespan.startup.complete"]
    assert result == (200, {"resource": "ready"})
