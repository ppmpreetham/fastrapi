"""Request-path parity fixes, batch 20: each test compares fastrapi with FastAPI 0.162."""

import asyncio
import io

import fastapi
import pytest
from fastapi.testclient import TestClient
from pydantic import BaseModel

import fastrapi

JSON = {"content-type": "application/json"}


class Item(BaseModel):
    a: int = 0


@pytest.mark.parametrize("lib", [fastapi, fastrapi])
def test_trailing_data_after_json_body_is_rejected(lib):
    app = lib.FastAPI()

    @app.post("/item")
    def item(item: Item):
        return item

    @app.post("/items")
    def items(items: list[int]):
        return items

    @app.post("/number")
    def number(number: int = lib.Body()):
        return number

    client = TestClient(app)
    for path, body, pos in [("/item", b'{"a":1}{"a":2}', 7), ("/items", b"[1] x", 4), ("/number", b"1 2", 2)]:
        (error,) = client.post(path, content=body, headers=JSON).json()["detail"]
        assert (error["type"], error["loc"], error["ctx"]) == ("json_invalid", ["body", pos], {"error": "Extra data"})
    assert client.post("/items", content=b"[1, 2]\n", headers=JSON).json() == [1, 2]


@pytest.mark.parametrize("lib", [fastapi, fastrapi])
def test_non_utf8_json_body_is_a_bad_request(lib):
    app = lib.FastAPI()

    @app.post("/pair")
    def pair(a: int = lib.Body(), b: int = lib.Body()):
        return [a, b]

    @app.post("/item")
    def item(item: Item):
        return item

    client = TestClient(app)
    for path in ["/pair", "/item"]:
        response = client.post(path, content=b"\xff", headers=JSON)
        assert (response.status_code, response.json()) == (400, {"detail": "There was an error parsing the body"})


@pytest.mark.parametrize("lib", [fastapi, fastrapi])
def test_upload_file_methods_match_starlette(lib):
    async def run():
        upload = lib.UploadFile(io.BytesIO(b"abc"), filename="a")
        with pytest.raises(TypeError, match="a bytes-like object is required, not 'str'"):
            await upload.write("text")
        await upload.close()
        with pytest.raises(ValueError, match="I/O operation on closed file"):
            await upload.read()

    asyncio.run(run())
    with pytest.raises(TypeError):
        lib.UploadFile(io.BytesIO(b""), content_type="text/plain")

    app = lib.FastAPI()

    @app.post("/upload")
    async def upload(file: lib.UploadFile):
        await file.close()
        with pytest.raises(ValueError, match="I/O operation on closed file"):
            await file.read()
        return file.filename

    response = TestClient(app).post("/upload", files={"file": ("a.txt", b"xyz")})
    assert response.json() == "a.txt"


def multipart(*parts: tuple[bytes, bytes]) -> tuple[bytes, dict[str, str]]:
    body = b"".join(b"--xx\r\n" + head + b"\r\n\r\n" + value + b"\r\n" for head, value in parts)
    return body + b"--xx--\r\n", {"content-type": "multipart/form-data; boundary=xx"}


@pytest.mark.parametrize("lib", [fastapi, fastrapi])
def test_multipart_and_urlencoded_parsing_details(lib):
    app = lib.FastAPI()

    @app.post("/text")
    def text(a: str | None = lib.Form(None)):
        return a

    @app.post("/file")
    def file(file: lib.UploadFile = lib.File()):
        return file.filename

    @app.post("/files")
    def files(files: list[lib.UploadFile] | None = lib.File(None)):
        return files and [file.filename for file in files]

    client = TestClient(app)
    body, headers = multipart((b'Content-Disposition: form-data; name="a"', "v\xe9".encode("latin-1")))
    assert client.post("/text", content=body, headers=headers).json() == "v\xe9"
    assert client.post("/text", content=b"\r\n" + body, headers=headers).json() == "v\xe9"
    response = client.post("/text", content=b"junk\r\n" + body, headers=headers)
    assert (response.status_code, response.json()) == (400, {"detail": "Invalid multipart data."})
    urlencoded = {"content-type": "application/x-www-form-urlencoded"}
    assert client.post("/text", content=b"a=v\xe9", headers=urlencoded).json() == "v\xe9"
    assert client.post("/text", content=b"a=v%C3%A9", headers=urlencoded).json() == "v\xe9"

    body, headers = multipart((b'Content-Disposition: form-data; name="file"; filename="C:\\\\dir\\\\a.txt"', b"x"))
    assert client.post("/file", content=body, headers=headers).json() == "a.txt"
    body, headers = multipart((b'Content-Disposition: form-data; name="file"; filename=""', b""))
    assert client.post("/file", content=body, headers=headers).json()["detail"][0]["type"] == "missing"
    body, headers = multipart((b'Content-Disposition: form-data; name="files"; filename=""', b""))
    assert client.post("/files", content=body, headers=headers).json() is None


@pytest.mark.parametrize("lib", [fastapi, fastrapi])
def test_request_stream_is_consumed_once(lib):
    app = lib.FastAPI()

    async def outcome(awaitable):
        try:
            return repr(await awaitable)
        except RuntimeError as exc:
            return str(exc)

    async def chunks(request):
        return [chunk async for chunk in request.stream()]

    @app.post("/stream")
    async def stream(request: lib.Request):
        first = [repr(chunk) for chunk in await chunks(request)]
        return [first, await outcome(chunks(request)), await outcome(request.body())]

    @app.post("/read")
    async def read(request: lib.Request):
        body = await request.body()
        return [repr(body), [repr(chunk) for chunk in await chunks(request)], [repr(chunk) for chunk in await chunks(request)]]

    @app.get("/empty")
    async def empty(request: lib.Request):
        return [repr(chunk) for chunk in await chunks(request)]

    client = TestClient(app)
    consumed = "Stream consumed"
    assert client.post("/stream", content=b"abc").json() == [["b'abc'", "b''"], consumed, consumed]
    assert client.post("/read", content=b"abc").json() == ["b'abc'", ["b'abc'", "b''"], ["b'abc'", "b''"]]
    assert client.get("/empty").json() == ["b''"]


@pytest.mark.parametrize("lib", [fastapi, fastrapi])
def test_base_url_and_url_for_keep_root_path(lib):
    app = lib.FastAPI()

    @app.get("/where")
    def where(request: lib.Request):
        return [str(request.base_url), str(request.url_for("where"))]

    assert TestClient(app, root_path="/api").get("/where").json() == [
        "http://testserver/api/",
        "http://testserver/api/where",
    ]
    scope = {"type": "http", "path": "/x", "root_path": "/root", "headers": [(b"host", b"h.com")], "query_string": b""}
    assert str(lib.Request(scope).base_url) == "http://h.com/root/"


@pytest.mark.parametrize("lib", [fastapi, fastrapi])
def test_request_mapping_headers_are_a_list(lib):
    app = lib.FastAPI()

    @app.get("/headers")
    def headers(request: lib.Request):
        values = [request["headers"], request.get("headers"), dict(request.items())["headers"]]
        return [isinstance(value, list) for value in values] + [repr(request["headers"][:1])]

    assert TestClient(app).get("/headers").json() == [True, True, True, "[(b'host', b'testserver')]"]


@pytest.mark.parametrize("lib", [fastapi, fastrapi])
def test_request_class_surface(lib):
    assert not any(hasattr(lib.Request, name) for name in ["send", "form_sync"])

    async def receive():
        body = b'--xx\r\nContent-Disposition: form-data; name="a"\r\n\r\nvalue\r\n--xx--\r\n'
        return {"type": "http.request", "body": body}

    async def form():
        headers = [(b"content-type", b"multipart/form-data; boundary=xx")]
        request = lib.Request({"type": "http", "method": "POST", "headers": headers}, receive)
        with pytest.raises(Exception, match="Part exceeded maximum size of 0KB."):
            await request.form(max_part_size=-1)

    asyncio.run(form())
