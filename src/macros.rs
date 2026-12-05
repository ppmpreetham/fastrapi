//! Rust macros that the `fastrapi` crate uses to generate repeated Python methods.

/// Generates the standard HTTP method decorators (`get`, `post`, `put` and the others) for a Python router class.
/// This macro removes repeated code from the definitions of the HTTP method API.
#[macro_export]
macro_rules! generate_http_methods {
    (
        $struct_name:ident,
        class_name: $class_name:literal,
        $get_router:ident,
        route_arg: $route_arg:ident,
        websocket_arg: $websocket_arg:ident,
        get: { $(#[$get_doc:meta])* },
        post: { $(#[$post_doc:meta])* },
        put: { $(#[$put_doc:meta])* },
        delete: { $(#[$delete_doc:meta])* },
        patch: { $(#[$patch_doc:meta])* },
        options: { $(#[$options_doc:meta])* },
        head: { $(#[$head_doc:meta])* },
    ) => {
        #[pyo3::prelude::pymethods]
        impl $struct_name {
            $(#[$get_doc])*
            #[pyo3(signature = (path, *args, **kwargs), text_signature = "(self, path, *, response_model=None, status_code=None, tags=None, dependencies=None, summary=None, description=None, response_description='Successful Response', responses=None, deprecated=None, operation_id=None, response_model_include=None, response_model_exclude=None, response_model_by_alias=True, response_model_exclude_unset=False, response_model_exclude_defaults=False, response_model_exclude_none=False, include_in_schema=True, response_class=None, name=None, callbacks=None, openapi_extra=None, generate_unique_id_function=None, cache_resp=False, rate_limit=None)")]
            fn get(&self, py: pyo3::prelude::Python<'_>, path: String, args: &pyo3::Bound<'_, pyo3::types::PyTuple>, kwargs: Option<&pyo3::Bound<'_, pyo3::types::PyDict>>) -> pyo3::prelude::PyResult<pyo3::prelude::Py<pyo3::prelude::PyAny>> {
                $crate::ffi::decorators::ensure_decorator_arguments(concat!($class_name, ".get"), args, kwargs)?;
                self.$get_router(py).create_method_decorator_kw(py, ::fastrapi_core::method::HttpMethod::GET.into(), path, kwargs)
            }
            $(#[$post_doc])*
            #[pyo3(signature = (path, *args, **kwargs), text_signature = "(self, path, *, response_model=None, status_code=None, tags=None, dependencies=None, summary=None, description=None, response_description='Successful Response', responses=None, deprecated=None, operation_id=None, response_model_include=None, response_model_exclude=None, response_model_by_alias=True, response_model_exclude_unset=False, response_model_exclude_defaults=False, response_model_exclude_none=False, include_in_schema=True, response_class=None, name=None, callbacks=None, openapi_extra=None, generate_unique_id_function=None, cache_resp=False, rate_limit=None)")]
            fn post(&self, py: pyo3::prelude::Python<'_>, path: String, args: &pyo3::Bound<'_, pyo3::types::PyTuple>, kwargs: Option<&pyo3::Bound<'_, pyo3::types::PyDict>>) -> pyo3::prelude::PyResult<pyo3::prelude::Py<pyo3::prelude::PyAny>> {
                $crate::ffi::decorators::ensure_decorator_arguments(concat!($class_name, ".post"), args, kwargs)?;
                self.$get_router(py).create_method_decorator_kw(py, ::fastrapi_core::method::HttpMethod::POST.into(), path, kwargs)
            }
            $(#[$put_doc])*
            #[pyo3(signature = (path, *args, **kwargs), text_signature = "(self, path, *, response_model=None, status_code=None, tags=None, dependencies=None, summary=None, description=None, response_description='Successful Response', responses=None, deprecated=None, operation_id=None, response_model_include=None, response_model_exclude=None, response_model_by_alias=True, response_model_exclude_unset=False, response_model_exclude_defaults=False, response_model_exclude_none=False, include_in_schema=True, response_class=None, name=None, callbacks=None, openapi_extra=None, generate_unique_id_function=None, cache_resp=False, rate_limit=None)")]
            fn put(&self, py: pyo3::prelude::Python<'_>, path: String, args: &pyo3::Bound<'_, pyo3::types::PyTuple>, kwargs: Option<&pyo3::Bound<'_, pyo3::types::PyDict>>) -> pyo3::prelude::PyResult<pyo3::prelude::Py<pyo3::prelude::PyAny>> {
                $crate::ffi::decorators::ensure_decorator_arguments(concat!($class_name, ".put"), args, kwargs)?;
                self.$get_router(py).create_method_decorator_kw(py, ::fastrapi_core::method::HttpMethod::PUT.into(), path, kwargs)
            }
            $(#[$delete_doc])*
            #[pyo3(signature = (path, *args, **kwargs), text_signature = "(self, path, *, response_model=None, status_code=None, tags=None, dependencies=None, summary=None, description=None, response_description='Successful Response', responses=None, deprecated=None, operation_id=None, response_model_include=None, response_model_exclude=None, response_model_by_alias=True, response_model_exclude_unset=False, response_model_exclude_defaults=False, response_model_exclude_none=False, include_in_schema=True, response_class=None, name=None, callbacks=None, openapi_extra=None, generate_unique_id_function=None, cache_resp=False, rate_limit=None)")]
            fn delete(&self, py: pyo3::prelude::Python<'_>, path: String, args: &pyo3::Bound<'_, pyo3::types::PyTuple>, kwargs: Option<&pyo3::Bound<'_, pyo3::types::PyDict>>) -> pyo3::prelude::PyResult<pyo3::prelude::Py<pyo3::prelude::PyAny>> {
                $crate::ffi::decorators::ensure_decorator_arguments(concat!($class_name, ".delete"), args, kwargs)?;
                self.$get_router(py).create_method_decorator_kw(py, ::fastrapi_core::method::HttpMethod::DELETE.into(), path, kwargs)
            }
            $(#[$patch_doc])*
            #[pyo3(signature = (path, *args, **kwargs), text_signature = "(self, path, *, response_model=None, status_code=None, tags=None, dependencies=None, summary=None, description=None, response_description='Successful Response', responses=None, deprecated=None, operation_id=None, response_model_include=None, response_model_exclude=None, response_model_by_alias=True, response_model_exclude_unset=False, response_model_exclude_defaults=False, response_model_exclude_none=False, include_in_schema=True, response_class=None, name=None, callbacks=None, openapi_extra=None, generate_unique_id_function=None, cache_resp=False, rate_limit=None)")]
            fn patch(&self, py: pyo3::prelude::Python<'_>, path: String, args: &pyo3::Bound<'_, pyo3::types::PyTuple>, kwargs: Option<&pyo3::Bound<'_, pyo3::types::PyDict>>) -> pyo3::prelude::PyResult<pyo3::prelude::Py<pyo3::prelude::PyAny>> {
                $crate::ffi::decorators::ensure_decorator_arguments(concat!($class_name, ".patch"), args, kwargs)?;
                self.$get_router(py).create_method_decorator_kw(py, ::fastrapi_core::method::HttpMethod::PATCH.into(), path, kwargs)
            }
            $(#[$options_doc])*
            #[pyo3(signature = (path, *args, **kwargs), text_signature = "(self, path, *, response_model=None, status_code=None, tags=None, dependencies=None, summary=None, description=None, response_description='Successful Response', responses=None, deprecated=None, operation_id=None, response_model_include=None, response_model_exclude=None, response_model_by_alias=True, response_model_exclude_unset=False, response_model_exclude_defaults=False, response_model_exclude_none=False, include_in_schema=True, response_class=None, name=None, callbacks=None, openapi_extra=None, generate_unique_id_function=None, cache_resp=False, rate_limit=None)")]
            fn options(&self, py: pyo3::prelude::Python<'_>, path: String, args: &pyo3::Bound<'_, pyo3::types::PyTuple>, kwargs: Option<&pyo3::Bound<'_, pyo3::types::PyDict>>) -> pyo3::prelude::PyResult<pyo3::prelude::Py<pyo3::prelude::PyAny>> {
                $crate::ffi::decorators::ensure_decorator_arguments(concat!($class_name, ".options"), args, kwargs)?;
                self.$get_router(py).create_method_decorator_kw(py, ::fastrapi_core::method::HttpMethod::OPTIONS.into(), path, kwargs)
            }
            $(#[$head_doc])*
            #[pyo3(signature = (path, *args, **kwargs), text_signature = "(self, path, *, response_model=None, status_code=None, tags=None, dependencies=None, summary=None, description=None, response_description='Successful Response', responses=None, deprecated=None, operation_id=None, response_model_include=None, response_model_exclude=None, response_model_by_alias=True, response_model_exclude_unset=False, response_model_exclude_defaults=False, response_model_exclude_none=False, include_in_schema=True, response_class=None, name=None, callbacks=None, openapi_extra=None, generate_unique_id_function=None, cache_resp=False, rate_limit=None)")]
            fn head(&self, py: pyo3::prelude::Python<'_>, path: String, args: &pyo3::Bound<'_, pyo3::types::PyTuple>, kwargs: Option<&pyo3::Bound<'_, pyo3::types::PyDict>>) -> pyo3::prelude::PyResult<pyo3::prelude::Py<pyo3::prelude::PyAny>> {
                $crate::ffi::decorators::ensure_decorator_arguments(concat!($class_name, ".head"), args, kwargs)?;
                self.$get_router(py).create_method_decorator_kw(py, ::fastrapi_core::method::HttpMethod::HEAD.into(), path, kwargs)
            }
            #[pyo3(signature = (path, *args, **kwargs), text_signature = "(self, path, *, response_model=None, status_code=None, tags=None, dependencies=None, summary=None, description=None, response_description='Successful Response', responses=None, deprecated=None, operation_id=None, response_model_include=None, response_model_exclude=None, response_model_by_alias=True, response_model_exclude_unset=False, response_model_exclude_defaults=False, response_model_exclude_none=False, include_in_schema=True, response_class=None, name=None, callbacks=None, openapi_extra=None, generate_unique_id_function=None)")]
            fn trace(&self, py: pyo3::prelude::Python<'_>, path: String, args: &pyo3::Bound<'_, pyo3::types::PyTuple>, kwargs: Option<&pyo3::Bound<'_, pyo3::types::PyDict>>) -> pyo3::prelude::PyResult<pyo3::prelude::Py<pyo3::prelude::PyAny>> {
                $crate::ffi::decorators::ensure_decorator_arguments(concat!($class_name, ".trace"), args, kwargs)?;
                self.$get_router(py).create_method_decorator_kw(py, ::fastrapi_core::method::HttpMethod::TRACE.into(), path, kwargs)
            }
            #[pyo3(signature = (path, $route_arg, methods=None, name=None, include_in_schema=true))]
            fn add_route(&self, py: pyo3::prelude::Python<'_>, path: &str, $route_arg: &pyo3::Bound<'_, pyo3::prelude::PyAny>, methods: Option<Vec<String>>, name: Option<String>, include_in_schema: bool) -> pyo3::prelude::PyResult<()> {
                self.$get_router(py).add_starlette_route(py, path, $route_arg, methods, name, include_in_schema)
            }
            #[pyo3(signature = (path, methods=None, name=None, include_in_schema=true))]
            fn route<'py>(slf: &pyo3::Bound<'py, Self>, path: String, methods: Option<Vec<String>>, name: Option<String>, include_in_schema: bool) -> pyo3::prelude::PyResult<pyo3::Bound<'py, pyo3::prelude::PyAny>> {
                use pyo3::prelude::PyAnyMethods;
                let add_route = slf.getattr(pyo3::intern!(slf.py(), "add_route"))?;
                $crate::ffi::helpers::py_helpers(slf.py())?
                    .getattr(pyo3::intern!(slf.py(), "route_decorator"))?
                    .call1((add_route, path, methods, name, include_in_schema))
            }
            #[pyo3(signature = (path, $websocket_arg, name=None))]
            fn add_websocket_route(&self, py: pyo3::prelude::Python<'_>, path: String, $websocket_arg: &pyo3::Bound<'_, pyo3::prelude::PyAny>, name: Option<String>) -> pyo3::prelude::PyResult<()> {
                use pyo3::prelude::PyAnyMethods;
                self.$get_router(py).create_ws_decorator(py, path, name, None, ::fastrapi_routing::route::WebSocketRouteClass::Starlette)?.bind(py).call1(($websocket_arg,))?;
                Ok(())
            }
            #[pyo3(signature = (path, name=None))]
            fn websocket_route(&self, py: pyo3::prelude::Python<'_>, path: String, name: Option<String>) -> pyo3::prelude::PyResult<pyo3::prelude::Py<pyo3::prelude::PyAny>> {
                self.$get_router(py).create_ws_decorator(py, path, name, None, ::fastrapi_routing::route::WebSocketRouteClass::Starlette)
            }
            #[pyo3(signature = (path, endpoint, name=None, *args, dependencies=None), text_signature = "(self, path, endpoint, name=None, *, dependencies=None)")]
            fn add_api_websocket_route(&self, py: pyo3::prelude::Python<'_>, path: String, endpoint: &pyo3::Bound<'_, pyo3::prelude::PyAny>, name: Option<String>, args: &pyo3::Bound<'_, pyo3::types::PyTuple>, dependencies: Option<pyo3::prelude::Py<pyo3::prelude::PyAny>>) -> pyo3::prelude::PyResult<()> {
                use pyo3::prelude::PyAnyMethods;
                use pyo3::types::PyTupleMethods;
                ::fastrapi_pyutil::arguments::ensure_positional_count(concat!($class_name, ".add_api_websocket_route"), (3, 4), 4 + args.len(), usize::from(dependencies.is_some()))?;
                self.$get_router(py).create_ws_decorator(py, path, name, dependencies, ::fastrapi_routing::route::WebSocketRouteClass::Api)?.bind(py).call1((endpoint,))?;
                Ok(())
            }
        }
    }
}
