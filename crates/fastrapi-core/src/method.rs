//! The HTTP methods that FastrAPI routes support.
//! `HttpMethod` gives each method a small index, so the router can keep one table for each method.

use axum::http::{HeaderValue, Method};
use smallvec::SmallVec;
use std::sync::LazyLock;
use strum::{AsRefStr, Display, EnumCount, EnumIter, EnumString, IntoEnumIterator};

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, AsRefStr, Display, EnumString, EnumCount, EnumIter,
)]
#[repr(u8)]
pub enum HttpMethod {
    GET = 0,
    POST = 1,
    PUT = 2,
    DELETE = 3,
    PATCH = 4,
    OPTIONS = 5,
    HEAD = 6,
    TRACE = 7,
}

impl TryFrom<&Method> for HttpMethod {
    type Error = ();

    fn try_from(method: &Method) -> Result<Self, Self::Error> {
        Ok(match *method {
            Method::GET => Self::GET,
            Method::POST => Self::POST,
            Method::PUT => Self::PUT,
            Method::DELETE => Self::DELETE,
            Method::PATCH => Self::PATCH,
            Method::OPTIONS => Self::OPTIONS,
            Method::HEAD => Self::HEAD,
            Method::TRACE => Self::TRACE,
            _ => return Err(()),
        })
    }
}

pub const HTTP_METHOD_COUNT: usize = HttpMethod::COUNT;

impl HttpMethod {
    #[must_use]
    pub const fn bit(self) -> u8 {
        1 << self as u8
    }
}

/// The methods whose [`HttpMethod::bit`] is set in `flags`, in the order of the enum.
pub fn methods_in(flags: u8) -> impl Iterator<Item = HttpMethod> {
    HttpMethod::iter().filter(move |method| flags & method.bit() != 0)
}

/// The methods of one route declaration, in the order they are declared and without repeats.
/// FastAPI makes a Python `set` from them, and the order of that set comes from this order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeclaredMethods(SmallVec<[HttpMethod; HTTP_METHOD_COUNT]>);

impl DeclaredMethods {
    pub fn iter(&self) -> impl Iterator<Item = HttpMethod> + '_ {
        self.0.iter().copied()
    }

    /// The methods as [`HttpMethod::bit`] flags.
    #[must_use]
    pub fn bits(&self) -> u8 {
        self.iter().fold(0, |flags, method| flags | method.bit())
    }

    /// Adds `method` after the other methods, if it is not there.
    pub fn add(&mut self, method: HttpMethod) {
        if !self.0.contains(&method) {
            self.0.push(method);
        }
    }
}

impl From<HttpMethod> for DeclaredMethods {
    fn from(method: HttpMethod) -> Self {
        Self(SmallVec::from_elem(method, 1))
    }
}

impl FromIterator<HttpMethod> for DeclaredMethods {
    fn from_iter<I: IntoIterator<Item = HttpMethod>>(methods: I) -> Self {
        methods
            .into_iter()
            .fold(Self(SmallVec::new()), |mut declared, method| {
                declared.add(method);
                declared
            })
    }
}

static ALLOW_HEADERS: LazyLock<Box<[HeaderValue]>> = LazyLock::new(|| {
    (0..=u8::MAX)
        .map(|mask| {
            let joined = methods_in(mask)
                .map(|method| method.to_string())
                .collect::<Vec<_>>()
                .join(", ");
            HeaderValue::from_str(&joined).unwrap_or_else(|_| HeaderValue::from_static(""))
        })
        .collect()
});

#[must_use]
pub fn allow_header(mask: u8) -> HeaderValue {
    ALLOW_HEADERS[usize::from(mask)].clone()
}
