"""FileResponse headers, ranges and ETag match Starlette's FileResponse."""
import os
import re

import fastapi
import pytest

import fastrapi


def build(lib, path, stat_result):
    app = lib.FastAPI()
    file_response = lib.responses.FileResponse

    @app.get("/plain")
    def plain():
        return file_response(path)

    @app.get("/headers")
    def headers():
        return file_response(path, headers={"x-h": "1", "content-type": "text/x-mine"})

    @app.get("/stat")
    def stat():
        return file_response(path, stat_result=stat_result)

    @app.get("/unicode")
    def unicode():
        return file_response(path, filename="naïve file.txt")

    @app.get("/inline")
    def inline():
        return file_response(path, filename="a b.txt", content_disposition_type="inline")

    return app


CASES = [
    ("/plain", {}),
    ("/headers", {}),
    ("/stat", {}),
    ("/unicode", {}),
    ("/inline", {}),
    ("/plain", {"range": "bytes=0-1"}),
    ("/plain", {"range": "bytes=0-5,3-8"}),
    ("/plain", {"range": "bytes=0-1,50-60"}),
    ("/plain", {"range": "bytes = 0-1"}),
    ("/plain", {"range": "garbage"}),
    ("/plain", {"range": "items=0-1"}),
    ("/plain", {"range": "bytes=5-2"}),
    ("/plain", {"range": "bytes="}),
    ("/plain", {"range": "bytes=200-300"}),
    ("/plain", {"range": "bytes=-5"}),
    ("/plain", {"range": "bytes=0-1," + ",".join(["2-3"] * 100)}),
    ("/plain", {"if-none-match": "*"}),
    ("/plain", {"if-modified-since": "Wed, 21 Oct 2099 07:28:00 GMT"}),
    ("/plain", {"range": "bytes=0-1", "if-range": "nope"}),
    ("/plain", {"range": "bytes=0-1", "if-range": "LAST_MODIFIED"}),
    ("/plain", {"range": "bytes=0-1", "if-range": "ETAG"}),
    ("/stat", {"range": "bytes=0-1"}),
]


def normalized(response):
    headers = {k: v for k, v in response.headers.items() if k not in ("date", "server")}
    body = response.content
    match = re.search(r"boundary=(\w+)", headers.get("content-type", ""))
    if match:
        headers["content-type"] = headers["content-type"].replace(match.group(1), "B")
        body = body.replace(match.group(1).encode(), b"B")
    return response.status_code, headers, body


def run(client):
    full = client.get("/plain").headers
    marks = {"LAST_MODIFIED": full["last-modified"], "ETAG": full["etag"]}
    results = []
    for url, headers in CASES:
        headers = {k: marks.get(v, v) for k, v in headers.items()}
        results.append(normalized(client.get(url, headers=headers)))
    return results


def test_file_response_matches_fastapi(tmp_path):
    from fastapi.testclient import TestClient

    from conftest import LiveServerTestClient

    path = tmp_path / "f.txt"
    path.write_bytes(bytes(range(97, 123)) * 4)
    os.utime(path, (1700000000.123456, 1700000000.123456))
    real = os.stat(path)
    fake = os.stat_result((real.st_mode, 0, 0, 0, 0, 0, 104, 1, 1000, 1000))
    expected = run(TestClient(build(fastapi, str(path), fake)))
    with LiveServerTestClient(build(fastrapi, str(path), fake)) as client:
        actual = run(client)
    for case, want, got in zip(CASES, expected, actual):
        assert got == want, case


def test_file_response_attributes_match_starlette():
    for lib in (fastapi, fastrapi):
        response = lib.responses.FileResponse(__file__)
        assert (response.chunk_size, response.max_ranges, response.stat_result) == (65536, 100, None)
        assert response.headers["accept-ranges"] == "bytes"
        with pytest.raises(TypeError):
            lib.responses.FileResponse(__file__, method="GET")


def test_file_response_stat_result_sets_headers_at_init():
    real = os.stat(__file__)
    fake = os.stat_result((real.st_mode, 0, 0, 0, 0, 0, 5, 1, 1000, 1000))
    expected = fastapi.responses.FileResponse(__file__, stat_result=fake).headers
    actual = fastrapi.responses.FileResponse(__file__, stat_result=fake).headers
    for name in ("content-length", "last-modified", "etag"):
        assert actual[name] == expected[name]
