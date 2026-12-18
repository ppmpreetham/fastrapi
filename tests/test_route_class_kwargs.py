"""A custom `route_class` gets every route option as a keyword argument, as in FastAPI."""
import fastapi
import pytest
from fastapi.testclient import TestClient

import fastrapi


def build(lib):
    seen = {}

    class AuthRoute(lib.routing.APIRoute):
        def __init__(self, path, endpoint, **kwargs):
            seen.update(kwargs)
            kwargs["description"] = kwargs["description"] or "Requires a token."
            super().__init__(path, endpoint, **kwargs)

    class ExtraRoute(AuthRoute):
        def __init__(self, path, endpoint, **kwargs):
            super().__init__(path, endpoint, **kwargs)
            self.openapi_extra = {**(self.openapi_extra or {}), "x-added": True}

    router = lib.APIRouter(route_class=ExtraRoute, tags=["things"])

    @router.get("/things", summary="List things", openapi_extra={"x-own": 1})
    def list_things():
        return []

    @router.post("/things", status_code=201)
    def create_thing():
        """Make a thing."""
        return {}

    app = lib.FastAPI()
    app.include_router(router)
    return app, seen


@pytest.mark.parametrize("lib", [fastapi, fastrapi], ids=["fastapi", "fastrapi"])
def test_route_class_receives_every_option(lib):
    _, seen = build(lib)
    expected = {
        "response_model", "status_code", "tags", "dependencies", "summary",
        "description", "response_description", "responses", "deprecated", "methods",
        "operation_id", "response_model_include", "response_model_exclude",
        "response_model_by_alias", "response_model_exclude_unset",
        "response_model_exclude_defaults", "response_model_exclude_none",
        "include_in_schema", "response_class", "name", "dependency_overrides_provider",
        "callbacks", "openapi_extra", "generate_unique_id_function", "strict_content_type",
    }
    assert expected <= set(seen)


def operations(lib):
    app, _ = build(lib)
    with TestClient(app) as client:
        paths = client.get("/openapi.json").json()["paths"]["/things"]
    return {
        method: {key: op.get(key) for key in ("summary", "description", "x-own", "x-added", "tags")}
        for method, op in paths.items()
    }


def test_route_object_changes_reach_openapi():
    assert operations(fastrapi) == operations(fastapi)
