"""Response, security and helper-module surface parity with FastAPI 0.162 (batch 14)."""

import inspect
from typing import Annotated, Optional

import fastapi
import fastapi.dependencies.models
import fastapi.dependencies.utils
import fastapi.openapi.utils
import fastapi.security
import fastapi.sse
from pydantic import BaseModel

import fastrapi
import fastrapi.dependencies.models
import fastrapi.dependencies.utils
import fastrapi.openapi.utils
import fastrapi.security
import fastrapi.sse

SECURITY_CLASSES = [
    "APIKeyCookie",
    "APIKeyHeader",
    "APIKeyQuery",
    "HTTPAuthorizationCredentials",
    "HTTPBasic",
    "HTTPBasicCredentials",
    "HTTPBearer",
    "HTTPDigest",
    "OAuth2",
    "OAuth2AuthorizationCodeBearer",
    "OAuth2PasswordBearer",
    "OAuth2PasswordRequestForm",
    "OAuth2PasswordRequestFormStrict",
    "OpenIdConnect",
    "SecurityScopes",
]


class Filter(BaseModel):
    limit: int = 10
    tag_name: Optional[str] = None


def new_app(lib):
    return lib.FastAPI() if lib is fastapi else lib.FastrAPI()


def parameters(call):
    """The names, kinds and defaults of a signature, without the annotations FastAPI adds."""
    return [
        (param.name, param.kind, None if param.name == "flows" else param.default)
        for param in inspect.signature(call).parameters.values()
    ]


def test_set_cookie_stringifies_value_and_has_starlette_signature():
    def run(lib):
        response = lib.responses.Response()
        response.set_cookie("a", 5)
        response.set_cookie("b", None)
        return response.headers.getlist("set-cookie"), parameters(response.set_cookie), parameters(response.delete_cookie)

    assert run(fastrapi) == run(fastapi)


def test_server_sent_event_signature():
    assert parameters(fastrapi.sse.ServerSentEvent) == parameters(fastapi.sse.ServerSentEvent)


def test_security_classes_have_fastapi_modules_and_signatures():
    def run(lib):
        return [
            (
                getattr(lib.security, name).__module__.removeprefix(lib.__name__),
                None if name.endswith("Credentials") else parameters(getattr(lib.security, name)),
            )
            for name in SECURITY_CLASSES
        ]

    assert run(fastrapi) == run(fastapi)


def route_of(lib):
    app = new_app(lib)

    def token(x_token: Annotated[str, lib.Header()]):
        return x_token

    @app.get("/items/{item_id}")
    def read(
        item_id: int,
        filter: Annotated[Optional[Filter], lib.Query()] = None,
        q: Annotated[str, lib.Query(description="d", deprecated=True)] = "x",
        token=lib.Depends(token),
    ):
        return item_id

    return app, next(route for route in app.routes if getattr(route, "path", "") == "/items/{item_id}")


def test_dependant_module_and_flat_params_of_an_optional_query_model():
    def run(lib):
        _, route = route_of(lib)
        names = [field.name for field in lib.dependencies.utils.get_flat_params(route.dependant)]
        return lib.dependencies.models.Dependant.__module__.removeprefix(lib.__name__), names

    assert run(fastrapi) == run(fastapi)


def test_private_openapi_helpers():
    def run(lib):
        app, route = route_of(lib)
        utils = lib.openapi.utils
        compat = __import__(f"{lib.__name__}._compat", fromlist=["_compat"])
        fields = utils.get_fields_from_routes(app.routes)
        model_name_map = compat.get_model_name_map(compat.get_flat_models_from_fields(fields, known_models=set()))
        field_mapping, _ = compat.get_definitions(
            fields=fields, model_name_map=model_name_map, separate_input_output_schemas=True
        )
        data = utils._get_openapi_dependency_data(route.dependant)
        return (
            utils._get_openapi_operation_parameters(
                dependency_data=data, model_name_map=model_name_map, field_mapping=field_mapping
            ),
            utils._get_openapi_security_definitions(data.security_dependencies),
        )

    assert run(fastrapi) == run(fastapi)


def test_private_openapi_security_definitions_merge_scopes():
    def run(lib):
        app = new_app(lib)
        oauth = lib.security.OAuth2PasswordBearer(tokenUrl="/t", scopes={"a": "A", "b": "B"})

        def user(token=lib.Security(oauth, scopes=["a"])):
            return token

        @app.get("/me")
        def me(current=lib.Security(user, scopes=["b"])):
            return current

        route = next(route for route in app.routes if getattr(route, "path", "") == "/me")
        data = lib.openapi.utils._get_openapi_dependency_data(route.dependant)
        return lib.openapi.utils._get_openapi_security_definitions(data.security_dependencies)

    assert run(fastrapi) == run(fastapi)
