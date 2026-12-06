//! Functions for route paths.
//! They find path parameter names, remove type convertors, join two paths, remove the root path prefix
//! and read the host of a `Host` header.

use regex::{Captures, Regex};
use std::net::Ipv6Addr;
use std::sync::LazyLock;

static PATH_PARAM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{([^}]+)\}").expect("literal regex is valid"));

fn param_name(placeholder: &str) -> &str {
    placeholder
        .split_once(':')
        .map_or(placeholder, |(name, _)| name)
}

pub fn extract_path_param_names(path: &str) -> Vec<String> {
    PATH_PARAM
        .captures_iter(path)
        .map(|caps| param_name(&caps[1]).to_owned())
        .collect()
}

/// The convertor of each path parameter in order, `str` when none is written (`{id:int}` gives `int`).
pub fn extract_path_convertors(path: &str) -> Vec<String> {
    PATH_PARAM
        .captures_iter(path)
        .map(|caps| {
            caps[1]
                .split_once(':')
                .map_or("str", |(_, kind)| kind)
                .to_owned()
        })
        .collect()
}

pub fn strip_path_convertors(path: &str) -> String {
    PATH_PARAM
        .replace_all(path, |caps: &Captures| {
            format!("{{{}}}", param_name(&caps[1]))
        })
        .into_owned()
}

#[must_use]
pub fn join_path(a: &str, b: &str) -> String {
    if a.is_empty() {
        return b.to_owned();
    }
    if b.is_empty() {
        return a.to_owned();
    }
    let a_ends = a.ends_with('/');
    let b_starts = b.starts_with('/');

    let capacity = match (a_ends, b_starts) {
        (true, true) => a.len() + b.len() - 1,
        (false, false) => a.len() + b.len() + 1,
        _ => a.len() + b.len(),
    };

    let mut path = String::with_capacity(capacity);
    path.push_str(a);

    match (a_ends, b_starts) {
        (true, true) => {
            path.pop();
            path.push_str(b);
        }
        (false, false) => {
            path.push('/');
            path.push_str(b);
        }
        _ => {
            path.push_str(b);
        }
    }
    path
}

#[must_use]
pub fn host_without_port(host: &str) -> &str {
    if host.starts_with('[') {
        return host.find(']').map_or(host, |end| &host[..=end]);
    }
    host.split_once(':').map_or(host, |(name, _)| name)
}

/// The host and the optional port digits of a `Host` header, as Starlette's `parse_host_header`
/// gives them: a name or a bracketed ip literal, then `:digits`. An invalid header gives `None`.
#[must_use]
pub fn parse_host_header(value: &str) -> Option<(&str, Option<&str>)> {
    let host_end = if let Some(literal) = value.strip_prefix('[') {
        let end = literal.find(']')?;
        is_ip_literal(&literal[..end]).then_some(end + 2)?
    } else {
        let end = value.find(':').unwrap_or(value.len());
        (end > 0 && value[..end].bytes().all(is_host_name_byte)).then_some(end)?
    };
    let (host, port) = value.split_at(host_end);
    match port.strip_prefix(':') {
        None if port.is_empty() => Some((host, None)),
        Some(digits) if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) => {
            Some((host, Some(digits)))
        }
        _ => None,
    }
}

/// Whether Starlette's url takes its netloc from this `Host` header: it parses, and its port
/// is at most 65535. Otherwise the url falls back to the scope's `server`.
#[must_use]
pub fn is_url_host(value: &str) -> bool {
    parse_host_header(value)
        .is_some_and(|(_, port)| port.is_none_or(|digits| port_number(digits).is_some()))
}

/// The number of `Host` port digits, `None` above 65535. Leading zeros are allowed.
fn port_number(digits: &str) -> Option<u16> {
    match digits.trim_start_matches('0') {
        "" => Some(0),
        digits => digits.parse().ok(),
    }
}

/// An IPv6 address or an `IPvFuture` literal (`v1.x`) between the brackets of a host.
fn is_ip_literal(literal: &str) -> bool {
    match literal.strip_prefix('v') {
        Some(future) => future.split_once('.').is_some_and(|(version, rest)| {
            !version.is_empty()
                && !rest.is_empty()
                && version.bytes().all(|b| b.is_ascii_hexdigit())
                && rest
                    .bytes()
                    .all(|b| b == b':' || (b != b'%' && is_host_name_byte(b)))
        }),
        None => literal.contains(':') && literal.parse::<Ipv6Addr>().is_ok(),
    }
}

/// A byte that Starlette allows in a host name: letters, digits and `._~%!$&'()*+,;=-`.
fn is_host_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"._~%!$&'()*+,;=-".contains(&byte)
}

#[must_use]
pub fn strip_root_path<'a>(root: &str, original_path: &'a str) -> Option<&'a str> {
    if root.is_empty() {
        Some(original_path)
    } else if original_path == root {
        Some("/")
    } else if let Some(stripped) = original_path.strip_prefix(root) {
        stripped.starts_with('/').then_some(stripped)
    } else {
        None
    }
}
