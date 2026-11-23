//! The HTTP method decorators of the `FastrAPI` application class.

use crate::engine::config::FastrAPI;
use crate::ffi::decorators::PyAPIRouter;
use crate::generate_http_methods;
use pyo3::prelude::*;

impl FastrAPI {
    #[inline]
    fn router_ref<'py>(&self, py: Python<'py>) -> PyRef<'py, PyAPIRouter> {
        self.router.bind(py).borrow()
    }
}
generate_http_methods!(
    FastrAPI,
    class_name: "FastAPI",
    router_ref,
    route_arg: route,
    websocket_arg: route,
    get: {
        /// Add a *path operation* using an HTTP GET operation.
        ///
        /// ## Example
        ///
        /// ```python
        /// from fastrapi import FastAPI
        ///
        /// app = FastAPI()
        ///
        /// @app.get("/items/")
        /// def read_items():
        ///     return [{"name": "Empanada"}, {"name": "Arepa"}]
        /// ```
    },
    post: {
        /// Add a *path operation* using an HTTP POST operation.
        ///
        /// ## Example
        ///
        /// ```python
        /// from fastrapi import FastAPI
        /// from pydantic import BaseModel
        ///
        /// class Item(BaseModel):
        ///     name: str
        ///     description: str | None = None
        ///
        /// app = FastAPI()
        ///
        /// @app.post("/items/")
        /// def create_item(item: Item):
        ///     return {"message": "Item created"}
        /// ```
    },
    put: {
        /// Add a *path operation* using an HTTP PUT operation.
        ///
        /// ## Example
        ///
        /// ```python
        /// from fastrapi import FastAPI
        /// from pydantic import BaseModel
        ///
        /// class Item(BaseModel):
        ///     name: str
        ///     description: str | None = None
        ///
        /// app = FastAPI()
        ///
        /// @app.put("/items/{item_id}")
        /// def replace_item(item_id: str, item: Item):
        ///     return {"message": "Item replaced", "id": item_id}
        /// ```
    },
    delete: {
        /// Add a *path operation* using an HTTP DELETE operation.
        ///
        /// ## Example
        ///
        /// ```python
        /// from fastrapi import FastAPI
        ///
        /// app = FastAPI()
        ///
        /// @app.delete("/items/{item_id}")
        /// def delete_item(item_id: str):
        ///     return {"message": "Item deleted"}
        /// ```
    },
    patch: {
        /// Add a *path operation* using an HTTP PATCH operation.
        ///
        /// ## Example
        ///
        /// ```python
        /// from fastrapi import FastAPI
        /// from pydantic import BaseModel
        ///
        /// class Item(BaseModel):
        ///     name: str
        ///     description: str | None = None
        ///
        /// app = FastAPI()
        ///
        /// @app.patch("/items/")
        /// def update_item(item: Item):
        ///     return {"message": "Item updated in place"}
        /// ```
    },
    options: {
        /// Add a *path operation* using an HTTP OPTIONS operation.
        ///
        /// ## Example
        ///
        /// ```python
        /// from fastrapi import FastAPI
        ///
        /// app = FastAPI()
        ///
        /// @app.options("/items/")
        /// def get_item_options():
        ///     return {"additions": ["Aji", "Guacamole"]}
        /// ```
    },
    head: {
        /// Add a *path operation* using an HTTP HEAD operation.
        ///
        /// ## Example
        ///
        /// ```python
        /// from fastrapi import FastAPI, Response
        ///
        /// app = FastAPI()
        ///
        /// @app.head("/items/", status_code=204)
        /// def get_items_headers(response: Response):
        ///     response.headers["X-Cat-Dog"] = "Alone in the world"
        /// ```
    },
);
