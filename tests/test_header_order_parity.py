"""Response headers go out in Starlette's order when the endpoint supplies its own."""
import fastapi
import pytest
from fastapi.testclient import TestClient

import fastrapi

KEEP = ("x-a", "x-b", "content-type", "content-length", "last-modified", "etag")


def build(lib, path):
    app = lib.FastAPI()
    responses = lib.responses

    @app.get("/stream")
    def stream():
        return responses.StreamingResponse(
            iter([b"a"]), media_type="text/plain", headers={"x-a": "1", "x-b": "2"}
        )

    @app.get("/file")
    def file():
        return responses.FileResponse(path, headers={"x-a": "1", "content-length": "3"})

    return app


def order(lib, path, url):
    with TestClient(build(lib, path)) as client:
        names = [name.lower() for name, _ in client.get(url).headers.raw]
    return [name.decode() for name in names if name.decode() in KEEP]


@pytest.mark.parametrize("url", ["/stream", "/file"])
def test_supplied_headers_keep_starlettes_order(tmp_path, url):
    path = tmp_path / "f.txt"
    path.write_bytes(b"abc")
    assert order(fastrapi, path, url) == order(fastapi, path, url)
