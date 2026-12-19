"""WebSocket behaviour that runs the same code against FastAPI and fastrapi."""

import contextvars
import struct
import threading
from contextlib import asynccontextmanager
from typing import Annotated

import fastapi
import pytest
from pydantic import AliasChoices
from starlette.testclient import TestClient
from starlette.websockets import WebSocketDisconnect

import fastrapi
from test_websocket_parity import _app_with_port, _connect, _send
from test_websocket_smoke import _recv_frame

LIBS = [pytest.param(fastapi, id="fastapi"), pytest.param(fastrapi, id="fastrapi")]


@pytest.mark.parametrize("lib", LIBS)
def test_router_path_convertor(lib):
    router = lib.APIRouter()

    @router.websocket("/files/{rest:path}")
    async def files(websocket: lib.WebSocket, rest: str, q: str):
        await websocket.accept()
        await websocket.send_json([rest, q])
        await websocket.close()

    app = lib.FastAPI()
    app.include_router(router, prefix="/p")
    with TestClient(app).websocket_connect("/p/files/a/b/c.txt?q=x") as ws:
        assert ws.receive_json() == ["a/b/c.txt", "x"]


@pytest.mark.parametrize("lib", LIBS)
def test_scope_route_and_lifespan_state(lib):
    @asynccontextmanager
    async def lifespan(app):
        yield {"a": 1}

    app = lib.FastAPI(lifespan=lifespan)

    @app.websocket("/items/{item_id}")
    async def item(websocket: lib.WebSocket, item_id: str):
        await websocket.accept()
        await websocket.send_json([websocket.scope["route"].path, websocket.state.a])

    with TestClient(app) as client, client.websocket_connect("/items/1") as ws:
        assert ws.receive_json() == ["/items/{item_id}", 1]


@pytest.mark.parametrize("lib", LIBS)
def test_path_alias_choices(lib):
    def identifier(value: Annotated[int, lib.Path(validation_alias=AliasChoices("item_id", "id"))]):
        return value

    app = lib.FastAPI()

    @app.websocket("/ws/{id}")
    async def ws_route(websocket: lib.WebSocket, value: Annotated[int, lib.Depends(identifier)]):
        await websocket.accept()
        await websocket.send_json(value)

    with TestClient(app).websocket_connect("/ws/7") as ws:
        assert ws.receive_json() == 7


@pytest.mark.parametrize("lib", LIBS)
def test_dependency_and_handler_run_in_caller_context(lib):
    var = contextvars.ContextVar("var", default="unset")
    log = []

    async def dep():
        log.append(("setup", var.get()))
        yield 1

    app = lib.FastAPI()

    @app.websocket("/ws")
    async def ws_route(websocket: lib.WebSocket, value: Annotated[int, lib.Depends(dep, scope="function")]):
        log.append(("handler", var.get()))
        await websocket.accept()
        await websocket.send_json(value)

    var.set("caller")
    with TestClient(app).websocket_connect("/ws") as ws:
        assert ws.receive_json() == 1
    assert log == [("setup", "caller"), ("handler", "caller")]


def test_client_close_delivers_queued_messages():
    """the native server: the handler reads what the client sent, then gets the disconnect."""
    done = threading.Event()
    log = []
    app = fastrapi.FastrAPI()

    @app.websocket("/ws")
    async def ws_route(websocket: fastrapi.WebSocket):
        await websocket.accept()
        try:
            while True:
                log.append(await websocket.receive_text())
        except fastrapi.WebSocketDisconnect as exc:
            log.append(("disc", exc.code))
        except BaseException as exc:
            log.append(("other", type(exc).__name__))
            raise
        finally:
            log.append("finally")
            done.set()

    port = _app_with_port(app)
    status, _, _, sock = _connect(port, "/ws")
    assert status == 101
    _send(sock, "a")
    _send(sock, "b")
    _send(sock, struct.pack("!H", 1000), opcode=0x8)
    assert done.wait(5)
    sock.close()
    assert log == ["a", "b", ("disc", 1000), "finally"]


def test_request_scope_teardown_runs_before_close():
    """the native server: a request scope dependency is closed before the close frame is sent."""
    log = []

    async def dep():
        yield 1
        log.append("teardown")

    app = fastrapi.FastrAPI()

    @app.websocket("/ws")
    async def ws_route(websocket: fastrapi.WebSocket, value: Annotated[int, fastrapi.Depends(dep, scope="request")]):
        await websocket.accept()
        await websocket.send_json(value)

    port = _app_with_port(app)
    status, _, rest, sock = _connect(port, "/ws")
    assert status == 101
    assert not rest
    assert _recv_frame(sock) == (0x1, b"1")
    opcode, payload = _recv_frame(sock)
    sock.close()
    assert (opcode, struct.unpack("!H", payload[:2])[0]) == (0x8, 1000)
    assert log == ["teardown"]


def test_send_after_client_close_raises_disconnect():
    done = threading.Event()
    log = []
    app = fastrapi.FastrAPI()

    @app.websocket("/ws")
    async def ws_route(websocket: fastrapi.WebSocket):
        await websocket.accept()
        try:
            await websocket.receive_text()
        except fastrapi.WebSocketDisconnect:
            pass
        try:
            await websocket.send_text("late")
        except fastrapi.WebSocketDisconnect as exc:
            log.append(exc.code)
        finally:
            done.set()

    port = _app_with_port(app)
    status, _, _, sock = _connect(port, "/ws")
    assert status == 101
    _send(sock, struct.pack("!H", 1000), opcode=0x8)
    assert done.wait(5)
    sock.close()
    assert log == [1006]


@pytest.mark.parametrize("lib", LIBS)
def test_yield_dependency_exception_suppression_and_replacement(lib):
    events = []

    async def outer():
        events.append("outer_enter")
        try:
            yield "o"
            events.append("outer_ok")
        except BaseException as exc:
            events.append(f"outer_err:{type(exc).__name__}")
            raise

    async def inner_suppress():
        events.append("inner_enter")
        try:
            yield "i"
        except ValueError:
            events.append("inner_suppressed")

    async def inner_replace():
        events.append("replace_enter")
        try:
            yield "r"
        except ValueError:
            events.append("replace_ws_exc")
            raise lib.WebSocketException(code=4001, reason="custom")

    async def inner_passthrough():
        events.append("pass_enter")
        try:
            yield "p"
        finally:
            events.append("pass_finally")

    async def inner_runtime_replace():
        try:
            yield "rr"
        except ValueError as exc:
            raise RuntimeError("genuine replacement") from exc

    async def post_yield_raise():
        yield "p"
        raise lib.WebSocketException(code=4002, reason="teardown_fail")

    async def failing_dep():
        raise ValueError("dep_boom")

    app = lib.FastAPI()

    @app.websocket("/suppress")
    async def ws_suppress(
        websocket: lib.WebSocket,
        _o=lib.Depends(outer),
        _i=lib.Depends(inner_suppress),
    ):
        await websocket.accept()
        raise ValueError("boom")

    @app.websocket("/replace")
    async def ws_replace(
        websocket: lib.WebSocket,
        _o=lib.Depends(outer),
        _r=lib.Depends(inner_replace),
    ):
        await websocket.accept()
        raise ValueError("boom")

    @app.websocket("/pep479-stop-async")
    async def ws_pep479(
        websocket: lib.WebSocket,
        _o=lib.Depends(outer),
        _p=lib.Depends(inner_passthrough),
    ):
        await websocket.accept()
        raise StopAsyncIteration("sentinel")

    @app.websocket("/genuine-runtime-replace")
    async def ws_runtime_replace(
        websocket: lib.WebSocket,
        _o=lib.Depends(outer),
        _r=lib.Depends(inner_runtime_replace),
    ):
        await websocket.accept()
        raise ValueError("boom")

    @app.websocket("/post-yield")
    async def ws_post_yield(websocket: lib.WebSocket, _p=lib.Depends(post_yield_raise)):
        await websocket.accept()

    @app.websocket("/dep-fail-replace")
    async def ws_dep_fail(
        websocket: lib.WebSocket,
        _r=lib.Depends(inner_replace),
        _f=lib.Depends(failing_dep),
    ):
        await websocket.accept()

    client = TestClient(app)

    events.clear()
    with client.websocket_connect("/suppress"):
        pass
    assert events == ["outer_enter", "inner_enter", "inner_suppressed", "outer_ok"]

    events.clear()
    with client.websocket_connect("/replace") as ws, pytest.raises(WebSocketDisconnect) as exc_info:
        ws.receive_text()
    assert (exc_info.value.code, exc_info.value.reason) == (4001, "custom")
    assert events == ["outer_enter", "replace_enter", "replace_ws_exc", "outer_err:WebSocketException"]

    events.clear()
    try:
        with client.websocket_connect("/pep479-stop-async") as ws:
            ws.receive_text()
    except (StopAsyncIteration, WebSocketDisconnect):
        pass
    assert events == ["outer_enter", "pass_enter", "pass_finally", "outer_err:StopAsyncIteration"]

    events.clear()
    try:
        with client.websocket_connect("/genuine-runtime-replace") as ws:
            ws.receive_text()
    except (RuntimeError, WebSocketDisconnect):
        pass
    assert events == ["outer_enter", "outer_err:RuntimeError"]

    with client.websocket_connect("/post-yield") as ws, pytest.raises(WebSocketDisconnect) as exc_info:
        ws.receive_text()
    assert (exc_info.value.code, exc_info.value.reason) == (4002, "teardown_fail")

    events.clear()
    with pytest.raises(WebSocketDisconnect) as exc_info:
        with client.websocket_connect("/dep-fail-replace"):
            pass
    assert (exc_info.value.code, exc_info.value.reason) == (4001, "custom")
    assert events == ["replace_enter", "replace_ws_exc"]


@pytest.mark.parametrize("lib", LIBS)
def test_pre_accept_close_and_deny_wait_for_handler_before_teardown(lib):
    import asyncio

    events = []

    async def resource():
        events.append("enter")
        try:
            yield "res"
        finally:
            events.append("teardown")

    app = lib.FastAPI()

    @app.websocket("/pre-close")
    async def ws_pre_close(websocket: lib.WebSocket, _r=lib.Depends(resource)):
        events.append("before_close")
        await websocket.close(code=1008)
        await asyncio.sleep(0)
        events.append("after_close")

    @app.websocket("/pre-deny")
    async def ws_pre_deny(websocket: lib.WebSocket, _r=lib.Depends(resource)):
        events.append("before_deny")
        await websocket.send_denial_response(lib.Response("denied", status_code=403))
        await asyncio.sleep(0)
        events.append("after_deny")

    @app.websocket("/pre-close-receive")
    async def ws_pre_close_receive(websocket: lib.WebSocket, _r=lib.Depends(resource)):
        events.append("before_close")
        await websocket.close(code=1008)
        try:
            await websocket.receive()
        except lib.WebSocketDisconnect:
            pass
        events.append("after_receive")

    @app.websocket("/pre-deny-receive")
    async def ws_pre_deny_receive(websocket: lib.WebSocket, _r=lib.Depends(resource)):
        events.append("before_deny")
        await websocket.send_denial_response(lib.Response("denied", status_code=403))
        try:
            await websocket.receive()
        except lib.WebSocketDisconnect:
            pass
        events.append("after_receive")

    client = TestClient(app)

    events.clear()
    with pytest.raises(WebSocketDisconnect) as exc_info:
        with client.websocket_connect("/pre-close"):
            pass
    assert exc_info.value.code == 1008
    assert events == ["enter", "before_close", "after_close", "teardown"]

    events.clear()
    with pytest.raises(Exception) as exc_info:
        with client.websocket_connect("/pre-deny"):
            pass
    assert getattr(exc_info.value, "status_code", None) == 403
    assert events == ["enter", "before_deny", "after_deny", "teardown"]

    events.clear()
    with pytest.raises(WebSocketDisconnect) as exc_info:
        with client.websocket_connect("/pre-close-receive"):
            pass
    assert exc_info.value.code == 1008
    assert events == ["enter", "before_close", "after_receive", "teardown"]

    events.clear()
    with pytest.raises(Exception) as exc_info:
        with client.websocket_connect("/pre-deny-receive"):
            pass
    assert getattr(exc_info.value, "status_code", None) == 403
    assert events == ["enter", "before_deny", "after_receive", "teardown"]
