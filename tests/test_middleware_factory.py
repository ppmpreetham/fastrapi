"""`add_middleware` with a function factory, as FastAPI does it."""
import fastapi
from fastapi.testclient import TestClient

import fastrapi

FRAMEWORKS = [fastapi, fastrapi]


def test_add_middleware_function_factory_is_asgi():
    results = []
    for framework in FRAMEWORKS:

        def factory(app, header: str = "x-tag"):
            async def middleware(scope, receive, send):
                async def tagged(message):
                    if message["type"] == "http.response.start":
                        message["headers"] = [*message["headers"], (header.encode(), b"on")]
                    await send(message)

                await app(scope, receive, tagged)

            return middleware

        app = framework.FastAPI()

        @app.get("/")
        def root():
            return {"ok": 1}

        app.add_middleware(factory, header="x-factory")
        response = TestClient(app).get("/")
        results.append((response.status_code, response.json(), response.headers.get("x-factory")))
    assert results[0] == results[1] == (200, {"ok": 1}, "on")
