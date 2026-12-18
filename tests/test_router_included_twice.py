"""A router included under two parents is listed once per inclusion, as in FastAPI."""
import fastapi
import pytest

import fastrapi


def routes(lib):
    child = lib.APIRouter(prefix="/downloads")

    @child.get("/")
    def list_downloads():
        return []

    portal = lib.APIRouter(prefix="/portal")
    portal.include_router(child)
    users = lib.APIRouter(prefix="/users")
    users.include_router(child, deprecated=True, include_in_schema=False)
    app = lib.FastAPI()
    first = len(app.router.routes)
    app.include_router(portal)
    app.include_router(users)
    contexts = lib.routing.iter_route_contexts(app.router.routes[first:])
    return [(c.path, c.deprecated, c.include_in_schema) for c in contexts]


def test_each_inclusion_has_its_own_route():
    assert routes(fastrapi) == routes(fastapi) == [
        ("/portal/downloads/", None, True),
        ("/users/downloads/", True, False),
    ]
