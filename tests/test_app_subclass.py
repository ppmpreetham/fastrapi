"""Subclasses of `FastAPI` behave as they do with FastAPI."""
import copy

import fastapi
import pytest
from fastapi.testclient import TestClient

import fastrapi

FRAMEWORKS = [fastapi, fastrapi]


def subclass_of(framework):
    class MyApp(framework.FastAPI):
        def __init__(self, database: str = "sqlite", **kwargs) -> None:
            super().__init__(title="My API", version="2.0.0", **kwargs)
            self.database = database

        def openapi(self):
            schema = super().openapi()
            schema["info"]["x-database"] = self.database
            return schema

    return MyApp


def served(framework, app):
    @app.get("/items/{item_id}")
    def read(item_id: int):
        return {"item_id": item_id, "database": app.database}

    client = TestClient(app)
    return (
        client.get("/items/3").json(),
        client.get("/openapi.json").json()["info"],
        client.get("/docs").status_code,
    )


def test_subclass_init_settings_and_openapi_override():
    results = []
    for framework in FRAMEWORKS:
        app = subclass_of(framework)(database="postgres", docs_url=None)
        assert isinstance(app, framework.FastAPI)
        assert (app.title, app.version, app.docs_url) == ("My API", "2.0.0", None)
        results.append(served(framework, app))
    assert results[0] == results[1]
    assert results[1] == (
        {"item_id": 3, "database": "postgres"},
        {"title": "My API", "version": "2.0.0", "x-database": "postgres"},
        404,
    )


def test_plain_subclass_and_copy():
    for framework in FRAMEWORKS:

        class Plain(framework.FastAPI):
            pass

        app = Plain(title="Plain")
        assert type(app) is Plain
        assert app.title == "Plain"
        copied = copy.copy(app)
        assert type(copied) is Plain
        assert copied.title == "Plain"


def test_unknown_argument_message_matches():
    messages = []
    for framework in FRAMEWORKS:
        with pytest.raises(TypeError) as error:
            framework.FastAPI(not_an_argument=1)
        messages.append(str(error.value))
    assert messages[0] == messages[1]

