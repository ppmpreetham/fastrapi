"""Security, SSE, encoder, route signature and OpenAPI parity with FastAPI 0.162 (batch 15)."""

import inspect
import typing
from typing import Annotated

import fastapi
import fastapi.encoders
import fastapi.security
import fastapi.security.http
import fastapi.sse
import fastapi.testclient
import pytest
from pydantic import AliasChoices, BaseModel, Field, Json
from pydantic.color import Color

import fastrapi
import fastrapi.encoders
import fastrapi.security
import fastrapi.security.http
import fastrapi.sse
import fastrapi.testclient

LIBS = [fastapi, fastrapi]


def outcome(call):
    try:
        return "ok", call()
    except Exception as exc:  # noqa: BLE001 - the test compares the error of both libraries
        return type(exc).__name__, str(exc).splitlines()[-1]


@pytest.mark.parametrize("auto_error", [True, False])
def test_http_base_dependency_reads_the_authorization_header(auto_error):
    def run(lib):
        app = lib.FastAPI()
        scheme = lib.security.http.HTTPBase(scheme="Other", auto_error=auto_error)

        @app.get("/")
        def read(credentials=lib.Security(scheme)):
            return credentials

        client = lib.testclient.TestClient(app)
        given = client.get("/", headers={"Authorization": "Other foobar"})
        missing = client.get("/")
        return given.status_code, given.json(), missing.status_code, missing.json()

    assert run(fastrapi) == run(fastapi)


@pytest.mark.parametrize(
    "fields",
    [
        {"id": "has\0null"},
        {"id": "a\nb"},
        {"event": "a\rb"},
        {"event": "a\r\nb"},
        {"raw_data": "raw"},
    ],
)
def test_server_sent_event_field_errors(fields):
    def run(lib):
        with pytest.raises(ValueError) as error:
            lib.sse.ServerSentEvent(data="json", **fields)
        return error.value

    assert f"Value error, {run(fastrapi)} [type=value_error" in str(run(fastapi))


@pytest.mark.filterwarnings("ignore::DeprecationWarning")
def test_jsonable_encoder_encodes_pydantic_color():
    assert fastrapi.encoders.jsonable_encoder({"color": Color("blue")}) == {"color": "blue"}
    assert fastrapi.encoders.Color is Color


def test_http_credentials_on_a_websocket():
    def run(lib):
        app = lib.FastAPI()

        @app.websocket("/")
        async def endpoint(websocket: lib.WebSocket, credentials=lib.Security(lib.security.HTTPBasic())):
            await websocket.accept()
            await websocket.send_json(lib.encoders.jsonable_encoder(credentials))
            await websocket.close()

        client = lib.testclient.TestClient(app)
        with client.websocket_connect("/", headers={"Authorization": "Basic am9objpzZWNyZXQ="}) as socket:
            received = socket.receive_json()
        credentials = lib.security.HTTPAuthorizationCredentials(scheme="a", credentials="b")
        return received, dict(credentials)

    assert run(fastrapi) == run(fastapi)


def test_route_method_signatures_share_defaults():
    trace = inspect.signature(fastrapi.APIRouter.trace).parameters
    assert trace["response_description"].default == "Successful Response"
    for method in ["get", "put", "post", "delete", "options", "head", "patch"]:
        for owner in (fastrapi.APIRouter, fastrapi.FastAPI):
            parameters = inspect.signature(getattr(owner, method)).parameters
            assert [(name, parameters[name].default) for name in trace] == [
                (name, param.default) for name, param in trace.items()
            ]


def test_openapi_raises_for_a_responses_key_that_is_not_a_status():
    def run(lib):
        app = lib.FastAPI()

        @app.get("/a", responses={"hello": {"description": "Not a status"}})
        def read():
            return None

        return outcome(app.openapi)

    assert run(fastrapi) == run(fastapi)


def test_return_annotation_union_with_a_response_raises():
    def run(lib):
        app = lib.FastAPI()

        def register():
            @app.get("/")
            def read() -> lib.Response | None:
                return None

        name, message = outcome(register)
        return name, "parameter response_model=None" in message

    assert run(fastrapi) == run(fastapi) == ("FastAPIError", True)


def test_password_form_is_encoded_like_a_plain_class():
    def run(lib):
        app = lib.FastAPI()

        @app.post("/login")
        def login(form: Annotated[lib.security.OAuth2PasswordRequestFormStrict, lib.Depends()]):
            return form

        client = lib.testclient.TestClient(app)
        data = {"username": "john", "password": "secret", "grant_type": "password", "scope": "a b"}
        return client.post("/login", data=data).json()

    assert run(fastrapi) == run(fastapi)


def test_query_annotation_with_a_depends_default_raises():
    def run(lib):
        app = lib.FastAPI()

        def dep():
            return 1

        def register():
            @app.get("/")
            def read(foo: Annotated[int, lib.Query(min_length=1)] = lib.Depends(dep)):
                return foo

        return outcome(register)

    assert run(fastrapi) == run(fastapi)


def body_schema(lib, register):
    app = lib.FastAPI()
    register(app)
    return app.openapi()["components"]["schemas"]


def test_body_field_default_factory_has_no_default():
    def register(lib):
        def add(app):
            @app.post("/body")
            def body(items: Annotated[list[int], lib.Body(default_factory=list)], size: Annotated[int, lib.Body()] = 1):
                return items

            @app.post("/form")
            def form(tags: Annotated[list[str], lib.Form(default_factory=list)]):
                return tags

        return add

    assert body_schema(fastrapi, register(fastrapi)) == body_schema(fastapi, register(fastapi))


def test_upload_file_field_keeps_its_description():
    def register(lib):
        def add(app):
            @app.post("/")
            def read(file: lib.UploadFile = lib.File(description="A file read as UploadFile")):
                return file.filename

        return add

    assert body_schema(fastrapi, register(fastrapi)) == body_schema(fastapi, register(fastapi))


class Choices(BaseModel):
    value: Annotated[int, Field(alias="ignored", validation_alias=AliasChoices("first", "second"))]
    items: Annotated[list[str], Field(validation_alias=AliasChoices("item", "tag"))] = ["default"]


def test_parameter_model_alias_choices_name_each_field_once():
    def run(lib):
        app = lib.FastAPI()

        @app.get("/")
        def read(data: Annotated[Choices, lib.Query()]):
            return data

        return [(param["name"], param["required"]) for param in app.openapi()["paths"]["/"]["get"]["parameters"]]

    assert run(fastrapi) == run(fastapi)


class Value(BaseModel):
    value: int


def test_json_model_is_a_supported_query_parameter():
    def run(lib):
        app = lib.FastAPI()

        @app.get("/")
        def read(data: Annotated[Json[Value], lib.Query()]):
            return data

        client = lib.testclient.TestClient(app)
        names = [param["name"] for param in app.openapi()["paths"]["/"]["get"]["parameters"]]
        return client.get("/", params={"data": '{"value": 2}'}).json(), names

    assert run(fastrapi) == run(fastapi)


class OptionalShared(BaseModel):
    shared: int = 1


class RequiredShared(BaseModel):
    shared: int


def test_duplicate_parameters_keep_the_required_one():
    def run(lib):
        app = lib.FastAPI()

        @app.get("/")
        def read(
            optional: Annotated[OptionalShared, lib.Query()],
            required: Annotated[RequiredShared, lib.Query()],
        ):
            return optional

        return app.openapi()["paths"]["/"]["get"]["parameters"]

    assert run(fastrapi) == run(fastapi)


def test_callbacks_with_the_same_name_keep_the_last():
    def run(lib):
        first, second, router = lib.APIRouter(), lib.APIRouter(), lib.APIRouter()

        @first.post("/one")
        def event():
            return None

        @second.post("/two")
        def event():  # noqa: F811 - the callbacks share the name on purpose
            return None

        @router.post("/a", callbacks=second.routes)
        def read():
            return None

        app = lib.FastAPI()
        app.include_router(router, callbacks=first.routes)
        return list(app.openapi()["paths"]["/a"]["post"]["callbacks"]["event"])

    assert run(fastrapi) == run(fastapi) == ["/two"]


def test_responses_key_that_is_not_a_string_is_merged_as_text():
    def run(lib):
        app = lib.FastAPI()

        @app.get("/a", responses={200: {1: "x", "description": "d"}})
        def read():
            return None

        return app.openapi()["paths"]["/a"]["get"]["responses"]["200"]

    assert run(fastrapi) == run(fastapi)


@pytest.mark.parametrize(
    "fields",
    [
        {"data": "j", "raw_data": "r", "event": "a\nb"},
        {"event": "a\nb", "id": "x\0"},
        {"id": "a\nb", "retry": -1},
    ],
)
def test_server_sent_event_checks_fields_in_order(fields):
    def run(lib):
        with pytest.raises(ValueError) as error:
            lib.sse.ServerSentEvent(**fields)
        return str(error.value)

    assert str(run(fastapi)).splitlines()[2].startswith(f"  Value error, {run(fastrapi)} [")


@pytest.mark.parametrize(
    ("path", "marker"),
    [("/", lambda lib: lib.Query(default=3)), ("/{foo}", lambda lib: lib.Path())],
)
def test_annotated_marker_checks_run_before_the_depends_default_check(path, marker):
    def run(lib):
        app = lib.FastAPI()

        def dep():
            return 1

        def register():
            @app.get(path)
            def read(foo: Annotated[int, marker(lib)] = lib.Depends(dep)):
                return foo

        return outcome(register)

    assert run(fastrapi) == run(fastapi)


def test_http_base_call_signature_and_websocket():
    hints = typing.get_type_hints(fastrapi.security.http.HTTPBase.__call__)
    expected = typing.get_type_hints(fastapi.security.http.HTTPBase.__call__)
    assert hints == {"request": expected["request"], "return": fastrapi.security.HTTPAuthorizationCredentials | None}

    def run(lib):
        app = lib.FastAPI()
        scheme = lib.security.http.HTTPBase(scheme="Other")

        @app.websocket("/")
        async def endpoint(websocket: lib.WebSocket, credentials=lib.Security(scheme)):
            await websocket.accept()
            await websocket.send_json(lib.encoders.jsonable_encoder(credentials))
            await websocket.close()

        with lib.testclient.TestClient(app).websocket_connect("/", headers={"Authorization": "Other foo"}) as socket:
            return socket.receive_json()

    assert run(fastrapi) == run(fastapi)


def test_encoders_by_type_keep_the_fastapi_order():
    def names(lib):
        return [encoder.__name__ for encoder in lib.encoders.ENCODERS_BY_TYPE][:3]

    assert names(fastrapi) == names(fastapi)


def test_credentials_repr_like_pydantic():
    for name, fields in [
        ("HTTPAuthorizationCredentials", {"scheme": "a", "credentials": "b'c"}),
        ("HTTPBasicCredentials", {"username": "a", "password": "b"}),
    ]:
        assert repr(getattr(fastrapi.security, name)(**fields)) == repr(getattr(fastapi.security, name)(**fields))
