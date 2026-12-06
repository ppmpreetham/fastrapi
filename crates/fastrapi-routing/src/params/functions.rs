//! FastAPI's `Depends()` and `Security()` functions, which return the dependency markers.
//! Like FastAPI's `param_functions`, they are functions, not the marker classes.

use super::depends::{PyDepends, PySecurity, default_use_cache};
use pyo3::prelude::*;

/// Declare a FastAPI dependency.
///
/// It takes a single "dependable" callable (like a function).
///
/// Don't call it directly, FastAPI will call it for you.
///
/// Read more about it in the
/// [FastAPI docs for Dependencies](https://fastapi.tiangolo.com/tutorial/dependencies/).
///
/// **Example**
///
/// ```python
/// from typing import Annotated
///
/// from fastrapi import Depends, FastAPI
///
/// app = FastAPI()
///
///
/// async def common_parameters(q: str | None = None, skip: int = 0, limit: int = 100):
///     return {"q": q, "skip": skip, "limit": limit}
///
///
/// @app.get("/items/")
/// async def read_items(commons: Annotated[dict, Depends(common_parameters)]):
///     return commons
/// ```
#[pyfunction(name = "Depends")]
#[pyo3(
    signature = (dependency=None, *, use_cache=default_use_cache(), scope=None),
    text_signature = "(dependency=None, *, use_cache=True, scope=None)"
)]
pub fn depends_marker(
    py: Python<'_>,
    dependency: Option<Py<PyAny>>,
    use_cache: Py<PyAny>,
    scope: Option<Py<PyAny>>,
) -> PyResult<Py<PyDepends>> {
    Py::new(py, PyDepends::new(dependency, use_cache, scope))
}

/// Declare a FastAPI Security dependency.
///
/// The only difference with a regular dependency is that it can declare OAuth2
/// scopes that will be integrated with OpenAPI and the automatic UI docs (by default
/// at `/docs`).
///
/// It takes a single "dependable" callable (like a function).
///
/// Don't call it directly, FastAPI will call it for you.
///
/// Read more about it in the
/// [FastAPI docs for Security](https://fastapi.tiangolo.com/tutorial/security/) and
/// in the
/// [FastAPI docs for OAuth2 scopes](https://fastapi.tiangolo.com/advanced/security/oauth2-scopes/).
///
/// **Example**
///
/// ```python
/// from typing import Annotated
///
/// from fastrapi import Security, FastAPI
///
/// from .db import User
/// from .security import get_current_active_user
///
/// app = FastAPI()
///
/// @app.get("/users/me/items/")
/// async def read_own_items(
///     current_user: Annotated[User, Security(get_current_active_user, scopes=["items"])]
/// ):
///     return [{"item_id": "Foo", "owner": current_user.username}]
/// ```
#[pyfunction(name = "Security")]
#[pyo3(
    signature = (dependency=None, *, scopes=None, use_cache=default_use_cache()),
    text_signature = "(dependency=None, *, scopes=None, use_cache=True)"
)]
pub fn security_marker(
    py: Python<'_>,
    dependency: Option<Py<PyAny>>,
    scopes: Option<Py<PyAny>>,
    use_cache: Py<PyAny>,
) -> PyResult<Py<PySecurity>> {
    Py::new(
        py,
        PySecurity::initializer(dependency, scopes, use_cache, None),
    )
}
