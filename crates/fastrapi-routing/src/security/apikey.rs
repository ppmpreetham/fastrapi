//! The API key security classes `APIKeyHeader`, `APIKeyQuery`, and `APIKeyCookie`.
//! Each class reads an API key from a header, a query parameter, or a cookie.

use pyo3::prelude::*;

use crate::macros::{define_api_key_security, security_settings};

define_api_key_security!(
    /// API key authentication using a header.
    ///
    /// This defines the name of the header that should be provided in the request with
    /// the API key and integrates that into the OpenAPI documentation. It extracts
    /// the key value sent in the header automatically and provides it as the dependency
    /// result. But it doesn't define how to send that key to the client.
    ///
    /// ## Usage
    ///
    /// Create an instance object and use that object as the dependency in `Depends()`.
    ///
    /// The dependency result will be a string containing the key value.
    ///
    /// ## Example
    ///
    /// ```python
    /// from fastrapi import Depends, FastAPI
    /// from fastrapi.security import APIKeyHeader
    ///
    /// app = FastAPI()
    ///
    /// header_scheme = APIKeyHeader(name="x-key")
    ///
    ///
    /// @app.get("/items/")
    /// async def read_items(key: str = Depends(header_scheme)):
    ///     return {"key": key}
    /// ```
    APIKeyHeader,
    "APIKeyHeader",
    header,
    Header
);
define_api_key_security!(
    /// API key authentication using a query parameter.
    ///
    /// This defines the name of the query parameter that should be provided in the request
    /// with the API key and integrates that into the OpenAPI documentation. It extracts
    /// the key value sent in the query parameter automatically and provides it as the
    /// dependency result. But it doesn't define how to send that API key to the client.
    ///
    /// ## Usage
    ///
    /// Create an instance object and use that object as the dependency in `Depends()`.
    ///
    /// The dependency result will be a string containing the key value.
    ///
    /// ## Example
    ///
    /// ```python
    /// from fastrapi import Depends, FastAPI
    /// from fastrapi.security import APIKeyQuery
    ///
    /// app = FastAPI()
    ///
    /// query_scheme = APIKeyQuery(name="api_key")
    ///
    ///
    /// @app.get("/items/")
    /// async def read_items(api_key: str = Depends(query_scheme)):
    ///     return {"api_key": api_key}
    /// ```
    APIKeyQuery,
    "APIKeyQuery",
    query,
    Query
);
define_api_key_security!(
    /// API key authentication using a cookie.
    ///
    /// This defines the name of the cookie that should be provided in the request with
    /// the API key and integrates that into the OpenAPI documentation. It extracts
    /// the key value sent in the cookie automatically and provides it as the dependency
    /// result. But it doesn't define how to set that cookie.
    ///
    /// ## Usage
    ///
    /// Create an instance object and use that object as the dependency in `Depends()`.
    ///
    /// The dependency result will be a string containing the key value.
    ///
    /// ## Example
    ///
    /// ```python
    /// from fastrapi import Depends, FastAPI
    /// from fastrapi.security import APIKeyCookie
    ///
    /// app = FastAPI()
    ///
    /// cookie_scheme = APIKeyCookie(name="session")
    ///
    ///
    /// @app.get("/items/")
    /// async def read_items(session: str = Depends(cookie_scheme)):
    ///     return {"session": session}
    /// ```
    APIKeyCookie,
    "APIKeyCookie",
    cookie,
    Cookie
);

security_settings!(APIKeyHeader, APIKeyQuery, APIKeyCookie ("(*, name, scheme_name=None, description=None, auto_error=True)") =>
    #[derive(Clone, Debug, PartialEq, Eq)]
    ApiKeySettings {
        name: String,
        scheme_name: Option<String>,
        description: Option<String>,
        auto_error: bool,
    }
);
