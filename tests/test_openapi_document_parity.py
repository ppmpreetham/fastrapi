"""OpenAPI document and docs page parity with FastAPI 0.162: the text of the document, the cache and the root path."""

import importlib
import json
import re
from typing import Annotated, Any, Optional

import fastapi
from fastapi.testclient import TestClient
from pydantic import BaseModel, Field, computed_field

import fastrapi
from conftest import LiveServerTestClient


def new_app(lib, **kwargs):
    return lib.FastAPI(**kwargs) if lib is fastapi else lib.FastrAPI(**kwargs)


def same_text(build):
    """The document of each library, as `json.dumps` writes it, so the key order counts."""
    assert json.dumps(build(fastrapi).openapi()) == json.dumps(build(fastapi).openapi())


class Sub(BaseModel):
    a: int


class Item(BaseModel):
    """An item.\fhidden"""

    name: str = Field(description="n", examples=["x"])
    price: float = Field(gt=0)
    data: bytes = b""


class Out(BaseModel):
    id: int
    item: Item | None = None


class WithComputed(BaseModel):
    a: int

    @computed_field
    @property
    def c(self) -> int:
        return 1


def _full_app(lib):
    security = importlib.import_module(f"{lib.__name__}.security")
    app = new_app(
        lib,
        title="T",
        version="2",
        description="desc",
        summary="sum",
        terms_of_service="http://t",
        license_info={"name": "MIT"},
        servers=[{"url": "http://x"}],
        openapi_tags=[{"name": "t", "description": "tt"}],
        openapi_external_docs={"url": "http://d"},
    )

    @app.post(
        "/items/{iid}",
        tags=["t"],
        deprecated=True,
        description="d",
        response_model=Out,
        status_code=201,
        responses={404: {"description": "nf"}, "4XX": {"model": Item}},
        openapi_extra={"x-a": 1},
    )
    def create(
        iid: int,
        item: Item,
        q: Annotated[str | None, lib.Query(max_length=3, alias="qq")] = None,
        h: Annotated[str, lib.Header()] = "h",
        c: Annotated[int | None, lib.Cookie()] = None,
        cred=lib.Depends(security.HTTPBearer()),
    ): ...

    @app.get("/items/{iid}")
    def read(iid: int) -> Out: ...

    @app.webhooks.post("hook")
    def hook(item: Item): ...

    return app


def test_document_text_and_served_text_match():
    same_text(_full_app)
    expected = TestClient(_full_app(fastapi)).get("/openapi.json").text
    with LiveServerTestClient(_full_app(fastrapi)) as client:
        assert client.get("/openapi.json").text == expected


def test_paths_keep_their_order_past_32_routes():
    def build(lib):
        app = new_app(lib)
        for index in range(40):
            app.get(f"/r{index}")(lambda: 1)
        return app

    same_text(build)


def test_openapi_cache_follows_the_routes():
    def run(lib):
        app = new_app(lib)
        app.openapi_schema = {"custom": 1}
        preset = app.openapi()
        app.openapi()["info"]["x-mut"] = 1

        @app.get("/late")
        def late(): ...

        regenerated = app.openapi()
        with TestClient(app) if lib is fastapi else LiveServerTestClient(app) as client:
            client.get("/openapi.json")
        return preset, list(regenerated["paths"]), "x-mut" in regenerated["info"], app.openapi_schema is app.openapi()

    assert run(fastrapi) == run(fastapi)


def test_body_form_and_file_marker_metadata():
    def build(lib):
        app = new_app(lib)

        @app.post("/single")
        def single(s: Sub = lib.Body(description="dd", examples=[{"a": 1}], title="TT")): ...

        @app.post("/embed")
        def embed(x: int = lib.Body(embed=True, gt=1, examples=[3]), q: Optional[Sub] = lib.Body(None, embed=True)): ...

        @app.post("/form")
        def form(
            g: int = lib.Form(ge=1),
            m: str = lib.Form(min_length=2),
            t: str = lib.Form(title="Tt"),
            d: str = lib.Form(description="de", examples=["x"]),
            f: bytes = lib.File(description="fd"),
            u: Optional[lib.UploadFile] = lib.File(None),
        ): ...

        return app

    same_text(build)


def test_computed_field_model_keeps_two_schemas_without_separation():
    def build(lib):
        app = new_app(lib, separate_input_output_schemas=False)

        @app.post("/w")
        def w(x: WithComputed) -> WithComputed: ...

        return app

    same_text(build)


def test_dict_return_merges_a_200_response_model():
    def build(lib):
        app = new_app(lib)

        @app.get("/x", responses={200: {"model": Item, "content": {"application/json": {}}}})
        def x() -> dict: ...

        @app.get("/y", responses={200: {"model": Item}})
        def y() -> dict: ...

        return app

    same_text(build)


def test_callback_parameters_are_listed_once():
    def build(lib):
        router = lib.APIRouter()

        @router.post("/cb")
        def cb(q: int): ...

        app = new_app(lib)

        @app.post("/x", callbacks=router.routes)
        def x(): ...

        return app

    same_text(build)


def test_bytes_and_any_schemas():
    def build(lib):
        app = new_app(lib)

        class QueryModel(BaseModel):
            n: int = Field(1, gt=1)

        @app.post("/f")
        def f(q: bytes = lib.Query(), up: lib.UploadFile | None = lib.File(None)): ...

        @app.post("/g", response_model=bytes)
        def g(item: Item, b: bytes = lib.Body(embed=True)): ...

        @app.get("/q")
        def q(m: Annotated[QueryModel, lib.Query()]): ...

        @app.get("/any")
        def any_value() -> Any: ...

        return app

    same_text(build)


def test_docs_pages_use_the_request_root_path():
    def run(lib):
        app = new_app(lib, swagger_ui_oauth2_redirect_url="/docs/oauth2-redirect")
        client = TestClient(app, root_path="/api")
        docs = client.get("/docs").text
        return (
            re.findall(r"url: '([^']*)'", docs),
            re.findall(r"oauth2RedirectUrl: [^\n]*", docs),
            re.findall(r'spec-url="([^"]*)"', client.get("/redoc").text),
            client.get("/openapi.json").json().get("servers"),
        )

    assert run(fastrapi) == run(fastapi)


def test_file_fields_take_their_schema_from_their_type():
    from typing import NamedTuple

    class NT(NamedTuple):
        a: int
        b: str

    def run(lib):
        app = new_app(lib)

        @app.post("/o")
        def o(o: NT):
            return o

        @app.post("/f")
        def f(
            a: lib.UploadFile,
            b: bytes = lib.File(),
            c: list[lib.UploadFile] = lib.File(description="d"),
            d: Optional[lib.UploadFile] = None,
            g: list[bytes] = lib.File(examples=["x"]),
        ):
            return 1

        return json.dumps(app.openapi(), sort_keys=True)

    assert run(fastrapi) == run(fastapi)
