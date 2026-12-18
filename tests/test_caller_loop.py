"""Under an ASGI server, the app runs on the loop that calls it, as in FastAPI."""
import asyncio
from contextlib import asynccontextmanager

import fastapi
import httpx
import pytest

import fastrapi


def build(lib, caller_loops):
    @asynccontextmanager
    async def lifespan(app):
        caller_loops["lifespan"] = asyncio.get_running_loop()
        # made on the loop of the caller, like a database pool made at startup
        caller_loops["pool"] = asyncio.get_running_loop().create_future()
        caller_loops["pool"].set_result("pool")
        yield

    app = lib.FastAPI(lifespan=lifespan)

    @app.middleware("http")
    async def loop_middleware(request, call_next):
        caller_loops["middleware"] = asyncio.get_running_loop()
        await caller_loops["pool"]
        return await call_next(request)

    async def loop_dependency():
        caller_loops["dependency"] = asyncio.get_running_loop()
        yield
        caller_loops["teardown"] = asyncio.get_running_loop()

    @app.get("/loop", dependencies=[lib.Depends(loop_dependency)])
    async def read_loop():
        caller_loops["endpoint"] = asyncio.get_running_loop()
        await asyncio.sleep(0)
        return {"resource": await caller_loops["pool"]}

    return app


async def lifespan_messages(app):
    """Starts the lifespan of `app` as an ASGI server does; the returned task finishes it."""
    inbox, outbox = asyncio.Queue(), asyncio.Queue()
    await inbox.put({"type": "lifespan.startup"})
    task = asyncio.create_task(app({"type": "lifespan", "asgi": {"version": "3.0"}}, inbox.get, outbox.put))
    assert (await outbox.get())["type"] == "lifespan.startup.complete"
    return task, inbox, outbox


async def call(lib):
    caller_loops = {}
    app = build(lib, caller_loops)
    task, inbox, outbox = await lifespan_messages(app)
    transport = httpx.ASGITransport(app=app)
    async with httpx.AsyncClient(transport=transport, base_url="http://test") as client:
        body = (await client.get("/loop")).json()
    await inbox.put({"type": "lifespan.shutdown"})
    assert (await outbox.get())["type"] == "lifespan.shutdown.complete"
    await task
    loop = asyncio.get_running_loop()
    seen = {name: value for name, value in caller_loops.items() if name != "pool"}
    return body, {name: value is loop for name, value in seen.items()}


@pytest.mark.parametrize("lib", [fastapi, fastrapi], ids=["fastapi", "fastrapi"])
def test_app_runs_on_the_loop_of_the_caller(lib):
    body, on_caller = asyncio.run(call(lib))
    assert body == {"resource": "pool"}
    assert on_caller == {
        "lifespan": True,
        "middleware": True,
        "dependency": True,
        "endpoint": True,
        "teardown": True,
    }
