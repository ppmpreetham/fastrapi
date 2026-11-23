"""Body and Form fields declared in dependencies are read from the one request body, as in FastAPI 0.162."""

import importlib
from typing import Annotated

import fastapi
import pytest
from pydantic import BaseModel, ConfigDict

import fastrapi

LIBS = [fastapi, fastrapi]


class Item(BaseModel):
    data: str


def client_of(lib, app):
    return importlib.import_module(f"{lib.__name__}.testclient").TestClient(app)


def answers(build, *requests):
    """The status and JSON of each request, for the app that `build` makes with each library."""

    def run(lib):
        client = client_of(lib, build(lib))
        return [
            (response.status_code, response.json())
            for response in (client.post(path, **kwargs) for path, kwargs in requests)
        ]

    expected = run(fastapi)
    assert run(fastrapi) == expected
    return expected


def openapi_of(build):
    expected = build(fastapi).openapi()
    assert build(fastrapi).openapi() == expected
    return expected


def duplicates_app(lib):
    app = lib.FastAPI()

    def duplicate_dependency(item: Item):
        return item

    def dependency(item2: Item):
        return item2

    def sub_duplicate_dependency(item: Item, sub_item: Item = lib.Depends(duplicate_dependency)):
        return [item, sub_item]

    @app.post("/with-duplicates")
    async def with_duplicates(item: Item, item2: Item = lib.Depends(duplicate_dependency)):
        return [item, item2]

    @app.post("/no-duplicates")
    async def no_duplicates(item: Item, item2: Item = lib.Depends(dependency)):
        return [item, item2]

    @app.post("/with-duplicates-sub")
    async def with_duplicates_sub(item: Item, sub_items: list[Item] = lib.Depends(sub_duplicate_dependency)):
        return [item, sub_items]

    @app.post("/only-dependency")
    def only_dependency(item: Item = lib.Depends(duplicate_dependency)):
        return item

    return app


def test_duplicate_body_dependencies():
    results = answers(
        duplicates_app,
        ("/with-duplicates", {"json": {"data": "a"}}),
        ("/with-duplicates-sub", {"json": {"data": "a"}}),
        ("/no-duplicates", {"json": {"item": {"data": "a"}, "item2": {"data": "b"}}}),
        ("/no-duplicates", {"json": {"item": {"data": "a"}}}),
        ("/only-dependency", {"json": {"data": "a"}}),
        ("/only-dependency", {"json": {}}),
        ("/with-duplicates", {"json": {}}),
        ("/with-duplicates", {"content": b"{bad", "headers": {"content-type": "application/json"}}),
    )
    assert results[0] == (200, [{"data": "a"}, {"data": "a"}])
    assert results[3][0] == 422


def test_duplicate_body_dependencies_openapi():
    paths = openapi_of(duplicates_app)["paths"]
    body = paths["/with-duplicates"]["post"]["requestBody"]["content"]["application/json"]
    assert body["schema"] == {"$ref": "#/components/schemas/Item"}


def form_app(lib):
    app = lib.FastAPI()

    class Profile(BaseModel):
        name: str

    class Strict(BaseModel):
        model_config = ConfigDict(extra="forbid")
        name: str

    def profile_dependency(profile: Annotated[Profile, lib.Form()]):
        return profile

    def token_dependency(token: Annotated[str, lib.Form()], extra: Annotated[str, lib.Form()] = "d"):
        return [token, extra]

    @app.post("/model")
    def model(
        profile: Annotated[Profile, lib.Depends(profile_dependency)],
        token: Annotated[str, lib.Form()],
    ):
        return {"profile": profile, "token": token}

    @app.post("/fields")
    def fields(values: Annotated[list, lib.Depends(token_dependency)]):
        return values

    @app.post("/strict")
    def strict(
        data: Annotated[Strict, lib.Form()],
        values: Annotated[list, lib.Depends(token_dependency)],
    ):
        return {"data": data, "values": values}

    return app


def test_form_fields_in_dependencies():
    answers(
        form_app,
        ("/model", {"data": {"name": "Rick", "token": "t", "unknown": "x"}}),
        ("/model", {"data": {"token": "t"}}),
        ("/fields", {"data": {"token": "t"}}),
        ("/fields", {"data": {"token": "t", "extra": "e"}}),
        ("/fields", {"data": {}}),
        ("/strict", {"data": {"name": "Rick", "token": "t"}}),
    )


def test_form_fields_in_dependencies_openapi():
    openapi_of(form_app)


def password_app(lib):
    app = lib.FastAPI()
    security = importlib.import_module(f"{lib.__name__}.security")

    class Form(security.OAuth2PasswordRequestForm):
        def __init__(self, username: str = lib.Form(), extra: str = lib.Form("d")):
            self.username = username
            self.extra = extra

    @app.post("/subclass")
    def subclass(form: Form = lib.Depends()):
        return {"u": form.username, "e": form.extra}

    @app.post("/token")
    def token(form: Annotated[security.OAuth2PasswordRequestForm, lib.Depends()]):
        return {"u": form.username}

    @app.post("/strict")
    def strict(form: Annotated[security.OAuth2PasswordRequestFormStrict, lib.Depends()]):
        return {"u": form.username}

    return app


@pytest.mark.parametrize("data", [{"username": "a"}, {"username": "a", "extra": "x"}, {}])
def test_subclassed_password_form(data):
    answers(password_app, ("/subclass", {"data": data}))


def test_password_form_openapi():
    openapi_of(password_app)
