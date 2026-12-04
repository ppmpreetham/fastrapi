//! This module contains the declarative macros of the crate.
//! The macros make the settings, the getters, and the API key classes of the security schemes.

/// Defines the settings struct of one or more security classes and the Python parts that read it.
///
/// Each class must be a frozen pyclass that wraps `Settings<$settings>`. The macro adds a
/// `__new__` that accepts and ignores all arguments, so a Python subclass can give its own
/// arguments and call `super().__init__(...)` later. `$signature` is the class signature that
/// `inspect.signature` shows, the FastAPI one. It also adds one Python getter for each
/// setting and a `settings` function that the Rust code uses to read them.
macro_rules! security_settings {
    ($($class:ident),+ ($signature:literal) => $(#[$meta:meta])* $settings:ident $fields:tt) => {
        $crate::macros::security_settings!(@struct $(#[$meta])* $settings $fields);
        $($crate::macros::security_settings!(@accessors $class, $signature, $settings $fields);)+
    };
    (@struct $(#[$meta:meta])* $settings:ident { $($field:ident: $ty:ty),+ $(,)? }) => {
        $(#[$meta])*
        pub struct $settings {
            $(pub $field: $ty,)+
        }
    };
    (@accessors $class:ident, $signature:literal, $settings:ident { $($field:ident: $ty:ty),+ $(,)? }) => {
        impl $class {
            /// Returns the settings, or an `AttributeError` for `attribute` when `__init__` did not run.
            fn settings<'a>(
                slf: &'a pyo3::Bound<'_, Self>,
                attribute: &str,
            ) -> pyo3::PyResult<&'a $settings> {
                slf.get().0.read(slf.as_any(), attribute)
            }
        }

        #[pyo3::pymethods]
        impl $class {
            #[new]
            #[pyo3(signature = (*_args, **_kwargs), text_signature = $signature)]
            fn new(
                _args: &pyo3::Bound<'_, pyo3::types::PyTuple>,
                _kwargs: Option<&pyo3::Bound<'_, pyo3::types::PyDict>>,
            ) -> Self {
                Self($crate::security::Settings::default())
            }

            $(
                #[getter]
                fn $field<'a>(slf: &'a pyo3::Bound<'_, Self>) -> pyo3::PyResult<&'a $ty> {
                    Ok(&Self::settings(slf, stringify!($field))?.$field)
                }
            )+
        }
    };
}

/// Finds the security class of `$obj` and returns the `SchemeSpec` that `$body` makes from its settings.
/// An object whose `__init__` did not run has no settings, so the macro skips it.
macro_rules! try_scheme {
    ($obj:expr, $ty:ty => $s:ident, $body:expr) => {
        if let Ok(item) = $obj.cast::<$ty>()
            && let Some($s) = item.get().0.get()
        {
            return Some($body);
        }
    };
}

/// Defines an API key security class that reads the key from the `$variant` request source.
/// The class keeps its settings in `ApiKeySettings`, which `security_settings!` defines.
macro_rules! define_api_key_security {
    ($(#[$meta:meta])* $struct_name:ident, $py_name:literal, $source:ident, $variant:ident) => {
        $(#[$meta])*
        #[pyo3::prelude::pyclass(
            frozen,
            subclass,
            name = $py_name,
            module = "fastrapi.security.api_key",
            from_py_object,
            eq
        )]
        #[derive(Clone, Debug, PartialEq, Eq)]
        pub struct $struct_name(pub(crate) $crate::security::Settings<ApiKeySettings>);

        #[pyo3::prelude::pymethods]
        impl $struct_name {
            #[pyo3(signature = (*, name, scheme_name=None, description=None, auto_error=true))]
            fn __init__(
                slf: &pyo3::Bound<'_, Self>,
                name: String,
                scheme_name: Option<String>,
                description: Option<String>,
                auto_error: bool,
            ) -> pyo3::PyResult<()> {
                let settings = ApiKeySettings {
                    name,
                    scheme_name: Some($crate::security::callable::scheme_name(
                        &slf.get_type(),
                        scheme_name,
                    )?),
                    description,
                    auto_error,
                };
                slf.get().0.init(slf.as_any(), settings)
            }

            #[pyo3(name = "_resolve")]
            fn resolve(
                slf: &pyo3::Bound<'_, Self>,
                request: &pyo3::Bound<'_, pyo3::types::PyAny>,
            ) -> pyo3::PyResult<Option<String>> {
                let settings = Self::settings(slf, "auto_error")?;
                let key = $crate::security::callable::source_value(
                    request,
                    &fastrapi_core::params::ParameterSource::$variant,
                    &settings.name,
                );
                $crate::security::callable::check_api_key(slf.as_any(), settings.auto_error, key)
            }

            fn check_api_key(
                slf: &pyo3::Bound<'_, Self>,
                api_key: Option<String>,
            ) -> pyo3::PyResult<Option<String>> {
                let auto_error = Self::settings(slf, "auto_error")?.auto_error;
                $crate::security::callable::check_api_key(slf.as_any(), auto_error, api_key)
            }

            fn make_not_authenticated_error<'py>(
                &self,
                py: pyo3::Python<'py>,
            ) -> pyo3::PyResult<pyo3::Bound<'py, pyo3::types::PyAny>> {
                $crate::security::callable::challenge_error(py, "APIKey")
            }

            #[getter]
            fn model<'py>(
                slf: &pyo3::Bound<'py, Self>,
            ) -> pyo3::PyResult<pyo3::Bound<'py, pyo3::types::PyAny>> {
                let settings = Self::settings(slf, "model")?;
                $crate::security::models::api_key_model(
                    slf.py(),
                    stringify!($source),
                    &settings.name,
                    settings.description.as_deref(),
                )
            }
        }
    };
}

/// Adds `make_authenticate_headers` and `make_not_authenticated_error` to HTTP security classes.
/// Each class gives its `WWW-Authenticate` challenge with a `challenge(slf)` function.
macro_rules! http_challenge {
    ($($ty:ty),+) => {$(
        #[pyo3::pymethods]
        impl $ty {
            fn make_authenticate_headers<'py>(
                slf: &pyo3::Bound<'py, Self>,
            ) -> pyo3::PyResult<pyo3::Bound<'py, pyo3::types::PyDict>> {
                $crate::security::callable::authenticate_headers(slf.py(), &Self::challenge(slf)?)
            }

            fn make_not_authenticated_error<'py>(
                slf: &pyo3::Bound<'py, Self>,
            ) -> pyo3::PyResult<pyo3::Bound<'py, pyo3::types::PyAny>> {
                $crate::security::callable::not_authenticated(
                    slf.call_method0(pyo3::intern!(slf.py(), "make_authenticate_headers"))?,
                )
            }
        }
    )+};
}

/// Adds the pydantic-like methods of FastAPI's credential models to a credential class with two string fields:
/// `model_dump`, `model_dump_json`, `model_validate`, `model_copy`, and `__iter__`.
macro_rules! credentials_model {
    ($ty:ident, $first:ident, $second:ident) => {
        impl $ty {
            const fn fields(&self) -> [(&'static str, &str); 2] {
                [
                    (stringify!($first), self.$first.as_str()),
                    (stringify!($second), self.$second.as_str()),
                ]
            }
        }

        #[pyo3::pymethods]
        impl $ty {
            #[pyo3(signature = (*, include=None, exclude=None, **_options))]
            fn model_dump<'py>(
                &self,
                py: pyo3::Python<'py>,
                include: Option<&pyo3::Bound<'py, pyo3::PyAny>>,
                exclude: Option<&pyo3::Bound<'py, pyo3::PyAny>>,
                _options: Option<&pyo3::Bound<'py, pyo3::types::PyDict>>,
            ) -> pyo3::PyResult<pyo3::Bound<'py, pyo3::types::PyDict>> {
                $crate::security::credentials::credentials_dump(py, self.fields(), include, exclude)
            }

            #[pyo3(signature = (**_options))]
            fn model_dump_json(
                &self,
                _options: Option<&pyo3::Bound<'_, pyo3::types::PyDict>>,
            ) -> String {
                $crate::security::credentials::credentials_json(self.fields())
            }

            #[classmethod]
            fn model_validate<'py>(
                cls: &pyo3::Bound<'py, pyo3::types::PyType>,
                value: &pyo3::Bound<'py, pyo3::PyAny>,
            ) -> pyo3::PyResult<pyo3::Bound<'py, pyo3::PyAny>> {
                if value.is_instance(cls)? {
                    return Ok(value.clone());
                }
                cls.call((), Some(value.cast::<pyo3::types::PyDict>()?))
            }

            fn model_copy(&self) -> Self {
                self.clone()
            }

            fn __repr__(&self, py: pyo3::Python<'_>) -> pyo3::PyResult<String> {
                $crate::security::credentials::credentials_repr(py, stringify!($ty), self.fields())
            }

            /// gives the `(name, value)` pairs like a pydantic model, so `dict()` and `jsonable_encoder` work.
            fn __iter__<'py>(
                &self,
                py: pyo3::Python<'py>,
            ) -> pyo3::PyResult<pyo3::Bound<'py, pyo3::types::PyIterator>> {
                pyo3::types::PyTuple::new(py, self.fields())?.try_iter()
            }
        }
    };
}

pub(crate) use {
    credentials_model, define_api_key_security, http_challenge, security_settings, try_scheme,
};
