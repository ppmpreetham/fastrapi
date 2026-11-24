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
