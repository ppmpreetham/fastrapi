"""Startup and error-path parity fixes, batch 16: each test compares fastrapi with FastAPI 0.162."""

import asyncio
import inspect
from contextlib import AsyncExitStack
from typing import Annotated

import fastapi
import fastapi.dependencies.utils
import fastapi.middleware
import fastapi.staticfiles
import fastapi.telemetry._api
import pytest
from fastapi.testclient import TestClient
from starlette.requests import Request as StarletteRequest

import fastrapi
import fastrapi.dependencies.utils
import fastrapi.middleware
import fastrapi.staticfiles
import fastrapi.telemetry._api
import fastrapi.telemetry._runtime


def positional_error(call) -> str:
    with pytest.raises(TypeError) as info:
        call()
    return str(info.value)


def test_fastapi_positional_call_names_init():
    for lib in (fastapi, fastrapi):
        assert positional_error(lambda: lib.FastAPI(1, debug=True)) == (
            "FastAPI.__init__() takes 1 positional argument but 2 positional arguments "
            "(and 1 keyword-only argument) were given"
        )
    assert inspect.signature(fastrapi.FastAPI).parameters["title"].default == "FastAPI"


def test_static_files_positional_call_and_attributes(tmp_path):
    for module in (fastapi.staticfiles, fastrapi.staticfiles):
        assert positional_error(lambda: module.StaticFiles(1)) == (
            "StaticFiles.__init__() takes 1 positional argument but 2 were given"
        )
    expected, actual = (vars(module.StaticFiles(directory=str(tmp_path))) for module in (fastapi.staticfiles, fastrapi.staticfiles))
    assert actual == expected
    assert {"directories", "check_dir", "html"}.isdisjoint(dir(fastrapi.staticfiles.StaticFiles))


def test_telemetry_helper_names():
    assert inspect.iscoroutinefunction(fastrapi.telemetry._runtime.lifespan)
    for name in ("_run_sync_endpoint", "_route_selected"):
        assert str(inspect.signature(getattr(fastrapi.telemetry._api, name))) == str(
            inspect.signature(getattr(fastapi.telemetry._api, name))
        )


def test_request_app_repr_and_url_for():
    request = fastrapi.Request({"type": "http", "method": "GET", "path": "/x", "headers": []})
    with pytest.raises(KeyError):
        request.app
    assert repr(request).startswith("<fastrapi.")
    assert " object at 0x" in repr(request)
    assert inspect.signature(fastrapi.Request.url_for).parameters["name"].kind is inspect.Parameter.POSITIONAL_ONLY


@pytest.mark.parametrize("lib", [fastapi, fastrapi])
def test_form_validation_error_body_is_form_data(lib):
    app = lib.FastAPI()

    @app.exception_handler(lib.exceptions.RequestValidationError)
    async def handler(request, exc):
        return lib.responses.JSONResponse({"type": type(exc.body).__name__, "repr": repr(exc.body)})

    @app.post("/")
    def endpoint(a: Annotated[int, lib.Form()]):
        return a

    client = TestClient(app)
    assert client.post("/").json() == {"type": "FormData", "repr": "FormData([])"}
    assert client.post("/", data={"a": "x"}).json()["repr"] == "FormData([('a', 'x')])"
    ordered = {"z": "1", "a": "x", "b": ["1", "2"], "c": "3"}
    expected = "FormData([('z', '1'), ('a', 'x'), ('b', '1'), ('b', '2'), ('c', '3')])"
    assert client.post("/", data=ordered).json()["repr"] == expected
    multipart = client.post("/", data=ordered, files={"f": ("f.txt", b"hi")}).json()["repr"]
    assert multipart.startswith(expected[:-2] + ", ('f', UploadFile(")


@pytest.mark.parametrize("lib", [fastapi, fastrapi])
def test_static_files_subclass_and_attributes_set_before_start(lib, tmp_path):
    first, second = tmp_path / "first", tmp_path / "second"
    for directory, text in ((first, "first"), (second, "second")):
        directory.mkdir()
        (directory / "f.txt").write_text(text)

    class Static(lib.staticfiles.StaticFiles):
        def __init__(self, path):
            super().__init__(directory=path)

    static = Static(str(first))
    assert static.directory == str(first)
    plain = lib.staticfiles.StaticFiles(directory=str(first))
    app = lib.FastAPI()
    app.mount("/sub", static)
    app.mount("/plain", plain)
    # the attributes that change before the app starts are used, as Starlette reads them.
    plain.all_directories = [str(second)]
    client = TestClient(app)
    assert client.get("/sub/f.txt").text == "first"
    assert client.get("/plain/f.txt").text == "second"


@pytest.mark.parametrize("lib", [fastapi, fastrapi])
def test_app_middleware_is_the_decorator_and_strict_content_type_default(lib):
    app = lib.FastAPI(middleware=[])
    assert callable(app.middleware("http"))
    assert inspect.signature(lib.FastAPI).parameters["strict_content_type"].default is True


@pytest.mark.parametrize("lib", [fastapi, fastrapi])
def test_solve_dependencies_no_cache_keeps_cached_value(lib):
    calls = []

    def counted():
        calls.append(1)
        return len(calls)

    def endpoint(a=lib.Depends(counted), b=lib.Depends(counted, use_cache=False), c=lib.Depends(counted)):
        pass

    async def solve():
        dependant = lib.dependencies.utils.get_dependant(path="/", call=endpoint)
        request = StarletteRequest({"type": "http", "method": "GET", "path": "/", "headers": [], "query_string": b""})
        async with AsyncExitStack() as stack:
            request.scope["fastapi_inner_astack"] = request.scope["fastapi_function_astack"] = stack
            return await lib.dependencies.utils.solve_dependencies(
                request=request, dependant=dependant, async_exit_stack=stack, embed_body_fields=False
            )

    assert asyncio.run(solve()).values == {"a": 1, "b": 2, "c": 1}


@pytest.mark.parametrize("lib", [fastapi, fastrapi])
def test_solve_dependencies_override_caches_by_original_dependency(lib):
    calls = []

    def real():
        return "real"

    def override():
        calls.append(1)
        return "override"

    def endpoint(a=lib.Depends(real), b=lib.Depends(override)):
        pass

    class Provider:
        dependency_overrides = {real: override}

    async def solve():
        dependant = lib.dependencies.utils.get_dependant(path="/", call=endpoint)
        request = StarletteRequest({"type": "http", "method": "GET", "path": "/", "headers": [], "query_string": b""})
        async with AsyncExitStack() as stack:
            request.scope["fastapi_inner_astack"] = request.scope["fastapi_function_astack"] = stack
            return await lib.dependencies.utils.solve_dependencies(
                request=request,
                dependant=dependant,
                dependency_overrides_provider=Provider(),
                async_exit_stack=stack,
                embed_body_fields=False,
            )

    solved = asyncio.run(solve())
    assert solved.values == {"a": "override", "b": "override"}
    assert len(calls) == 2


def test_middleware_module_exports():
    names = {name for name in dir(fastrapi.middleware) if not name.startswith("_")}
    assert {name for name in dir(fastapi.middleware) if not name.startswith("_")} <= names
    assert not {name for name in names if name.endswith("Middleware")} - {"Middleware"}
    from fastrapi.middleware import CORSMiddleware
    from fastrapi.middleware.cors import CORSMiddleware as CORSFromSubmodule

    assert CORSMiddleware is CORSFromSubmodule
