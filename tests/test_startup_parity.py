"""Registration-time and OpenAPI-generation parity with FastAPI 0.162 (no per-request behaviour except the status code)."""

import importlib
import json
import re
import warnings
from typing import Annotated

import fastapi
import pytest
from fastapi.testclient import TestClient

import fastrapi
from conftest import LiveServerTestClient


def new_app(lib, **kwargs):
    return lib.FastAPI(**kwargs) if lib is fastapi else lib.FastrAPI(**kwargs)


def error_of(call):
    with pytest.raises(Exception) as caught:
        call()
    return type(caught.value), str(caught.value)


def both(run):
    assert run(fastrapi) == run(fastapi)


def test_telemetry_must_be_a_mapping():
    both(lambda lib: error_of(lambda: new_app(lib, telemetry=5)))


@pytest.mark.parametrize("method", ["get", "post", "put", "delete", "patch", "options", "head", "trace"])
def test_route_decorators_reject_unknown_keyword_arguments(method):
    def run(lib):
        return error_of(lambda: getattr(new_app(lib), method)("/x", foo=1)), error_of(
            lambda: getattr(lib.APIRouter(), method)("/x", foo=1)
        )

    both(run)


def test_jsonl_endpoint_keeps_status_code():
    def build(lib):
        app = new_app(lib)

        @app.get("/j", status_code=202)
        def j():
            yield {"a": 1}

        return app

    with LiveServerTestClient(build(fastrapi)) as actual:
        got = actual.get("/j")
    expected = TestClient(build(fastapi)).get("/j")
    assert got.status_code == expected.status_code == 202


def test_duplicate_operation_id_warns():
    def run(lib):
        app = new_app(lib)

        @app.get("/a", operation_id="d1")
        def d1(): ...

        @app.get("/b", operation_id="d1")
        def d2(): ...

        with warnings.catch_warnings(record=True) as caught:
            warnings.simplefilter("always")
            app.openapi()
        return [(w.category, str(w.message)) for w in caught]

    both(run)


def test_body_schema_lists_endpoint_fields_before_dependency_fields():
    def run(lib):
        app = new_app(lib)

        def dep(o: int = lib.Body(), b: int = lib.Body()):
            return o

        @app.post("/p")
        def p(d=lib.Depends(dep), c: int = lib.Body()): ...

        body = app.openapi()["components"]["schemas"]["Body_p_p_post"]
        return list(body["properties"]), body["required"]

    both(run)


def test_bare_dict_return_annotation_is_documented():
    def run(lib):
        app = new_app(lib)

        @app.get("/d")
        def d() -> dict: ...

        @app.get("/x", responses={200: {"description": "x", "content": {"text/plain": {}}}})
        def x() -> dict: ...

        return json.dumps(app.openapi()["paths"], sort_keys=True)

    both(run)


def test_callback_only_app_has_no_validation_components():
    def run(lib):
        router = lib.APIRouter()

        @router.post("/cb")
        def cb(q: int): ...

        app = new_app(lib)

        @app.post("/x", callbacks=router.routes)
        def x(): ...

        return app.openapi().get("components")

    both(run)


def test_url_path_for_includes_builtin_routes():
    def run(lib):
        app = new_app(lib)

        @app.get("/where")
        def where(request: lib.Request):
            return {"url": str(request.url_for("openapi"))}

        client = TestClient(app) if lib is fastapi else LiveServerTestClient(app)
        with client:
            return (
                app.url_path_for("swagger_ui_html"),
                app.url_path_for("openapi"),
                app.url_path_for("redoc_html"),
                client.get("/where").json()["url"].rsplit("/", 1)[-1],
            )

    both(run)


def test_url_path_for_runs_the_convertor():
    def run(lib):
        app = new_app(lib)

        @app.get("/n/{a:int}", name="n")
        def n(a: int):
            return a

        return app.url_path_for("n", a=3), error_of(lambda: app.url_path_for("n", a="abc"))

    both(run)


def test_on_event_warns_twice():
    def run(lib):
        app = new_app(lib)
        with warnings.catch_warnings(record=True) as caught:
            warnings.simplefilter("always")
            app.on_event("startup")
        return len([w for w in caught if issubclass(w.category, DeprecationWarning)])

    assert run(fastrapi) == run(fastapi) == 2


def test_app_has_no_add_event_handler():
    assert not hasattr(fastrapi.FastrAPI(), "add_event_handler") and not hasattr(fastapi.FastAPI(), "add_event_handler")


def test_oauth2_password_request_forms_signature():
    from fastapi.security import OAuth2PasswordRequestForm as Expected
    from fastapi.security import OAuth2PasswordRequestFormStrict as ExpectedStrict
    from fastrapi.security import OAuth2PasswordRequestForm as Actual
    from fastrapi.security import OAuth2PasswordRequestFormStrict as ActualStrict

    for actual, expected in ((Actual, Expected), (ActualStrict, ExpectedStrict)):
        form = actual(grant_type="password", username="a", password="b")
        reference = expected(grant_type="password", username="a", password="b")
        assert hasattr(form, "scope") is hasattr(reference, "scope") is False
        assert form.scopes == reference.scopes == []
        assert error_of(lambda: actual(grant_type="password", password="b"))[0] is TypeError
        assert error_of(lambda: expected(grant_type="password", password="b"))[0] is TypeError
    assert error_of(lambda: ActualStrict(username="a", password="b"))[0] is TypeError


def test_http_exception_init_signature():
    import inspect

    def run(lib):
        return [(n, p.default) for n, p in inspect.signature(lib.HTTPException.__init__).parameters.items()]

    both(run)


def test_encoder_helper_annotations():
    import inspect

    from fastapi import encoders as expected
    from fastrapi import encoders as actual

    for name in ("decimal_encoder", "isoformat", "generate_encoders_by_class_tuples"):
        assert str(inspect.signature(getattr(actual, name))) == str(inspect.signature(getattr(expected, name)))


def test_docs_helper_signature_defaults():
    import inspect

    from fastapi.openapi import docs as expected
    from fastrapi.openapi import docs as actual

    for name in ("get_swagger_ui_html", "get_redoc_html"):
        defaults = lambda module: [p.default for p in inspect.signature(getattr(module, name)).parameters.values()]
        assert defaults(actual) == defaults(expected)


def test_function_scope_dependency_under_request_scope_generator():
    def run(lib):
        def leaf():
            yield 1

        def parent(value=lib.Depends(leaf, scope="function")):
            yield value

        app = new_app(lib)

        def register():
            @app.get("/a")
            def endpoint(value=lib.Depends(parent)):
                return value

        error_type, message = error_of(register)
        return error_type.__name__, message

    both(run)


def test_slash_redirect_inside_mount_keeps_prefix():
    sub = fastrapi.FastrAPI()

    @sub.get("/i")
    def item():
        return "i"

    app = fastrapi.FastrAPI()
    app.mount("/m", sub)
    with LiveServerTestClient(app) as client:
        response = client.get("/m/i/", follow_redirects=False)
    assert response.status_code == 307
    assert response.headers["location"] == f"http://127.0.0.1:{client.port}/m/i"


class SecurityScopes:
    pass


def test_unsupported_parameter_types_raise_fastapi_error():
    def run(lib):
        app = new_app(lib)

        def user_class():
            @app.post("/a")
            def a(scopes: Annotated[SecurityScopes, lib.Body()]): ...

        def unresolved():
            @app.get("/b")
            def b(value: "Undefined"): ...

        return error_of(user_class)[0].__name__, error_of(unresolved)[0].__name__

    both(run)


def test_route_registration_assertions():
    def run(lib):
        app = new_app(lib)
        return [
            error_of(lambda: app.add_api_route("/a", lambda: 1, dependencies=[lambda: 1])),
            error_of(lambda: app.add_api_route("/b", "not callable")),
            error_of(lambda: app.include_router(5)),
            error_of(lambda: lib.APIRouter().include_router(5)),
        ]

    both(run)


def test_trusted_host_denies_a_websocket_handshake():
    def run(lib):
        app = new_app(lib)
        app.add_middleware(
            importlib.import_module(f"{lib.__name__ if lib is fastrapi else 'starlette'}.middleware.trustedhost").TrustedHostMiddleware,
            allowed_hosts=["good.com"],
        )

        @app.websocket("/ws")
        async def ws(socket: lib.WebSocket):
            await socket.accept()

        with pytest.raises(Exception) as caught:
            with TestClient(app, base_url="http://bad.com").websocket_connect("/ws"):
                pass
        return type(caught.value).__name__, caught.value.status_code, caught.value.content

    both(run)


def _dependency_marker_app(lib):
    app = new_app(lib)

    @app.get("/two")
    def two(a: Annotated[int, lib.Depends(lambda: 1), lib.Depends(lambda: 2)]):
        return a

    @app.get("/query")
    def query(a: Annotated[int, lib.Depends(lambda: 1), lib.Query()]):
        return a

    return app


def test_last_annotated_marker_wins():
    def run(lib):
        client = TestClient(_dependency_marker_app(lib))
        return client.get("/two").json(), client.get("/query").status_code, client.get("/query?a=7").json()

    both(run)


def test_openapi_is_cached_in_openapi_schema():
    for lib in (fastrapi, fastapi):
        app = new_app(lib)
        assert app.openapi() is app.openapi() is app.openapi_schema
        app.openapi_schema = {"custom": 1}
        assert app.openapi() == {"custom": 1}


def test_openapi_key_order():
    def run(lib):
        app = new_app(lib, servers=[{"url": "http://x"}], openapi_tags=[{"name": "t"}])

        @app.post("/a", tags=["t"], deprecated=True, description="d")
        def a(q: int = 1): ...

        schema = app.openapi()
        return list(schema), list(schema["paths"]["/a"]["post"])

    both(run)


def test_bytes_and_optional_upload_schemas():
    def run(lib):
        app = new_app(lib)

        @app.post("/f")
        def f(file: bytes = lib.Query(), up: Annotated[lib.UploadFile | None, lib.File()] = None): ...

        schema = app.openapi()
        return schema["paths"]["/f"]["post"]["parameters"], schema["components"]["schemas"]

    both(run)


def test_openapi_extra_deep_merges_a_body_schema():
    def run(lib):
        app = new_app(lib)

        @app.post("/a", tags=["a"], openapi_extra={"tags": ["t"], "requestBody": {"content": {"application/json": {"schema": {"type": "string"}}}}})
        def a(item: dict): ...

        operation = app.openapi()["paths"]["/a"]["post"]
        return operation["tags"], operation["requestBody"]

    both(run)


def test_password_form_dependency_documents_a_form_body():
    def run(lib):
        app = new_app(lib)
        security = importlib.import_module(f"{lib.__name__}.security")

        @app.post("/t")
        def t(form: Annotated[security.OAuth2PasswordRequestForm, lib.Depends()]): ...

        @app.post("/s")
        def s(form: Annotated[security.OAuth2PasswordRequestFormStrict, lib.Depends()]): ...

        return app.openapi()

    both(run)


def _client(lib, app):
    return TestClient(app) if lib is fastapi else LiveServerTestClient(app)


def test_app_mounted_at_root_serves_what_the_parent_does_not():
    def run(lib):
        sub = new_app(lib)

        @sub.get("/hello")
        def hello():
            return {"h": 1}

        app = new_app(lib)

        @app.get("/own")
        def own():
            return {"o": 1}

        app.mount("/", sub)
        with _client(lib, app) as client:
            return [(path, client.get(path).status_code) for path in ("/own", "/hello", "/nope", "/docs")]

    both(run)


def _spec_urls(client, *paths):
    return [re.findall(r"url: '([^']*)'", client.get(path).text) for path in paths]


def test_docs_page_of_a_mounted_app_uses_its_mount_path():
    def run(lib):
        app = new_app(lib)
        app.mount("/sub", new_app(lib))
        with _client(lib, app) as client:
            return _spec_urls(client, "/sub/docs", "/docs")

    both(run)


def test_docs_and_openapi_are_served_under_root_path():
    def run(lib):
        with warnings.catch_warnings():
            warnings.simplefilter("ignore")
            app = new_app(lib, root_path="/app")
        with _client(lib, app) as client:
            statuses = [client.get(path).status_code for path in ("/docs", "/app/docs", "/app/openapi.json")]
            return statuses, _spec_urls(client, "/docs")

    both(run)


_SECURITY_ARGUMENTS = {
    "HTTPBearer": {},
    "HTTPBasic": {"realm": "r"},
    "HTTPDigest": {},
    "APIKeyHeader": {"name": "k"},
    "APIKeyQuery": {"name": "k"},
    "APIKeyCookie": {"name": "k"},
    "OAuth2": {},
    "OAuth2PasswordBearer": {"tokenUrl": "t"},
    "OAuth2AuthorizationCodeBearer": {"authorizationUrl": "a", "tokenUrl": "t"},
    "OpenIdConnect": {"openIdConnectUrl": "u"},
}


@pytest.mark.parametrize("name", sorted(_SECURITY_ARGUMENTS))
def test_security_subclass_calls_super_init(name):
    def run(lib):
        base = getattr(importlib.import_module(f"{lib.__name__}.security"), name)

        class Custom(base):
            def __init__(self, flag):
                super().__init__(**_SECURITY_ARGUMENTS[name], auto_error=flag)

        class NoSuper(base):
            def __init__(self):
                pass

        scheme = Custom(False)
        app = new_app(lib)

        @app.get("/x")
        def x(value: Annotated[object, lib.Depends(scheme)]):
            return {"none": value is None}

        with _client(lib, app) as client:
            status = client.get("/x").status_code
        return (
            scheme.auto_error,
            scheme.scheme_name,
            scheme.model.model_dump(mode="json", by_alias=True),
            error_of(lambda: NoSuper().auto_error),
            status,
            app.openapi()["components"]["securitySchemes"],
        )

    both(run)


def test_oauth2_password_form_subclass_with_own_init_is_a_form_dependency():
    def run(lib):
        security = importlib.import_module(f"{lib.__name__}.security")

        class LoginForm(security.OAuth2PasswordRequestForm):
            def __init__(self, username: str = lib.Form(), extra: str = lib.Form("d")):
                super().__init__(username=username, password="p")
                self.extra = extra

        class PlainForm(security.OAuth2PasswordRequestForm):
            pass

        app = new_app(lib)

        @app.post("/login")
        def login(form: Annotated[LoginForm, lib.Depends()]):
            return {"u": form.username, "e": form.extra}

        @app.post("/plain")
        def plain(form: Annotated[PlainForm, lib.Depends()]):
            return {"u": form.username}

        with _client(lib, app) as client:
            plain_body = client.post("/plain", data={"username": "u", "password": "p"}).json()
            login_status = client.post("/login", data={"username": "u"}).status_code
        return app.openapi()["paths"], plain_body, login_status != 500

    both(run)


def test_router_attribute_defaults():
    def run(lib):
        app = new_app(lib)
        router = app.router
        return (
            router.dependency_overrides_provider is app,
            lib.APIRouter().dependency_overrides_provider,
            type(router.lifespan_context).__name__,
            router.default.__name__,
            type(router.generate_unique_id_function).__name__,
            router.generate_unique_id_function.value.__name__,
        )

    both(run)


def test_docs_paths_are_fixed_at_init():
    def run(lib):
        app = new_app(lib)
        app.openapi_url = "/other.json"
        app.docs_url = None
        with _client(lib, app) as client:
            return [client.get(path).status_code for path in ["/openapi.json", "/other.json", "/docs", "/redoc"]]

    both(run)


def test_mount_and_websocket_paths_register_like_starlette():
    def run(lib):
        app = new_app(lib)
        app.mount("/s", 5)
        app.mount("", new_app(lib))

        @app.websocket("ws")
        async def ws(websocket): ...

        app.add_api_websocket_route("w", ws)
        lib.APIRouter().websocket("r")(ws)
        return [route.path for route in app.routes if type(route).__name__ == "APIWebSocketRoute"]

    both(run)


def test_router_dependencies_are_copied_at_registration():
    def run(lib):
        calls = []
        app = new_app(lib, dependencies=[lib.Depends(lambda: calls.append("app"))])

        @app.get("/a")
        def a():
            return calls

        app.router.dependencies.append(lib.Depends(lambda: calls.append("late")))

        @app.get("/b")
        def b():
            return calls

        with _client(lib, app) as client:
            first = client.get("/a").json()
            calls.clear()
            return first, client.get("/b").json()

    both(run)


@pytest.mark.parametrize("marker", ["Query", "Header", "Cookie", "Body", "Form"])
def test_field_before_marker_in_annotated_is_kept(marker):
    from pydantic import Field

    def run(lib):
        app = new_app(lib)
        info = Field(alias="al", description="dd", title="TT", deprecated=True, json_schema_extra={"x-y": 1})

        @app.post("/p")
        def p(a: Annotated[int, info, getattr(lib, marker)()] = 0):
            return a

        return app.openapi()

    both(run)


def test_marker_attribute_placeholders():
    def run(lib):
        query = lib.params.Query()
        datastructures = importlib.import_module(f"{lib.__name__}.datastructures")
        return type(query.example).__name__, query.example is datastructures._Unset, query._attributes_set

    both(run)


def test_openapi_metadata_is_normalised_by_the_models():
    def run(lib):
        app = new_app(
            lib,
            terms_of_service="http://tos",
            contact={"url": "http://c.com", "name": "n"},
            license_info={"url": "http://l.com", "name": "MIT"},
            openapi_tags=[{"name": "x", "externalDocs": {"url": "http://docs"}}],
            openapi_external_docs={"url": "http://docs", "description": "d"},
        )
        return json.dumps(app.openapi())

    both(run)


@pytest.mark.parametrize("lib", [fastrapi, fastapi], ids=["fastrapi", "fastapi"])
def test_dependencies_that_are_not_iterable_raise_type_error(lib):
    def on_route():
        app = new_app(lib)
        app.get("/x", dependencies=5)(lambda: 1)

    def on_include():
        app = new_app(lib)
        router = lib.APIRouter()
        router.get("/x")(lambda: 1)
        app.include_router(router, dependencies=5)

    assert error_of(on_route)[0] is TypeError
    assert error_of(on_include)[0] is TypeError


@pytest.mark.parametrize("lib", [fastrapi, fastapi], ids=["fastrapi", "fastapi"])
def test_error_of_generate_unique_id_function_is_raised(lib):
    def boom(route):
        raise ValueError("boom")

    # FastAPI raises when the route is added, fastrapi when the document is built.
    def run():
        app = new_app(lib)
        app.get("/x", generate_unique_id_function=boom)(lambda: 1)
        app.openapi()

    assert error_of(run) == (ValueError, "boom")


def test_route_decorator_signature_lists_all_options():
    import inspect

    parameters = inspect.signature(fastrapi.FastrAPI().get).parameters
    # like FastAPI, `route_class_override` and `strict_content_type` are options of
    # `APIRouter.add_api_route` only.
    assert "response_model" in parameters
    assert "strict_content_type" not in parameters
    assert "route_class_override" not in parameters
