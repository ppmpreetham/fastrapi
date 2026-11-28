"""FastAPI framework, high performance, easy to learn, fast to code, ready for production"""

from .fastrapi import APIRouter as APIRouter
from .fastrapi import BackgroundTasks as BackgroundTasks
from .fastrapi import Body as Body
from .fastrapi import Cookie as Cookie
from .fastrapi import Depends as Depends
from .fastrapi import FastAPI as FastAPI
from .fastrapi import File as File
from .fastrapi import Form as Form
from .fastrapi import Header as Header
from .fastrapi import HTTPException as HTTPException
from .fastrapi import Path as Path
from .fastrapi import Query as Query
from .fastrapi import Request as Request
from .fastrapi import Response as Response
from .fastrapi import Security as Security
from .fastrapi import UploadFile as UploadFile
from .fastrapi import WebSocket as WebSocket
from .fastrapi import WebSocketDisconnect as WebSocketDisconnect
from .fastrapi import WebSocketException as WebSocketException
from .fastrapi import __version__ as __version__
from .fastrapi import (
    applications,
    background,
    concurrency,
    datastructures,
    dependencies,
    encoders,
    exception_handlers,
    exceptions,
    logger,
    middleware,
    openapi,
    param_functions,
    params,
    requests,
    responses,
    routing,
    security,
    sse,
    status,
    types,
    utils,
    websockets,
)
from . import _compat, telemetry


def __getattr__(name, native=fastrapi):  # noqa: F821 - the submodule import binds `fastrapi`
    # names that FastAPI does not have, such as `FastrAPI` and `StaticFiles`, stay importable
    # without showing in `dir()`. the extension also adds some attributes on first use.
    try:
        if name.startswith("__"):
            raise AttributeError(name)
        return getattr(native, name)
    except AttributeError:
        raise AttributeError(f"module {__name__!r} has no attribute {name!r}") from None


del fastrapi  # noqa: F821
