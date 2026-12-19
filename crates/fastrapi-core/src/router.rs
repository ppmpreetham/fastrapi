//! The route table that finds the handler for a request.
//! Static routes use a hash map, and routes with path parameters use a `matchit` router.
//! Each table is built one time and is not changed after that.

use crate::method::{HTTP_METHOD_COUNT, HttpMethod};
use ahash::AHashMap;
use matchit::Router;
use std::array::from_fn;
use std::borrow::Cow;
use std::collections::hash_map::Entry;
use std::mem::take;
use strum::IntoEnumIterator;

#[derive(Clone, Copy, Debug)]
pub struct RoutePattern(pub &'static str);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathConvertor {
    Str,
    Int,
    Float,
    Uuid,
    Path,
}

fn all_digits(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit())
}

impl PathConvertor {
    fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "str" => Self::Str,
            "int" => Self::Int,
            "float" => Self::Float,
            "uuid" => Self::Uuid,
            "path" => Self::Path,
            _ => return None,
        })
    }

    fn matches(self, value: &str) -> bool {
        match self {
            Self::Str | Self::Path => true,
            Self::Int => all_digits(value),
            Self::Float => value.split_once('.').map_or_else(
                || all_digits(value),
                |(int, frac)| all_digits(int) && all_digits(frac),
            ),
            Self::Uuid => {
                let mut groups = value.split('-');
                let shape: [Option<usize>; 6] = from_fn(|_| groups.next().map(str::len));
                matches!(
                    shape,
                    [Some(8), Some(4), Some(4), Some(4), Some(12), None]
                        | [Some(32), None, None, None, None, None]
                ) && value.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
            }
        }
    }
}

pub struct RouteTarget<H: 'static> {
    pub handler: &'static H,
    pub pattern: Box<str>,
    pub convertors: Box<[(String, PathConvertor)]>,
    pub host: Option<Box<str>>,
    /// The methods of the route this target belongs to, as [`HttpMethod::bit`] flags.
    /// They make the `Allow` header of a 405, like Starlette's `Route.handle`.
    pub allow: u8,
    /// For the extra target of a route that ends with `{name:path}`, which matches the path
    /// without that parameter, the index of the parameter: its value is empty.
    pub empty_tail: Option<usize>,
    /// The position of the route in registration order, as Starlette tries routes in order.
    order: usize,
    /// A later route registered for the same method and path, tried when this one's host or
    /// convertors do not match, as Starlette tries routes in registration order.
    next: Option<Box<Self>>,
}

impl<H: 'static> std::fmt::Debug for RouteTarget<H> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RouteTarget")
            .field("pattern", &self.pattern)
            .field("convertors", &self.convertors)
            .field("host", &self.host)
            .field("allow", &self.allow)
            .field("empty_tail", &self.empty_tail)
            .field("next", &self.next)
            .finish_non_exhaustive()
    }
}

impl<H: 'static> RouteTarget<H> {
    /// Adds `target` after the last route in this chain, so the first registered route wins.
    fn push(&mut self, target: Self) {
        let mut slot = &mut self.next;
        while let Some(next) = slot {
            slot = &mut next.next;
        }
        *slot = Some(Box::new(target));
    }

    fn chain(&self) -> impl Iterator<Item = &Self> {
        std::iter::successors(Some(self), |target| target.next.as_deref())
    }
}

pub enum RouteMatch<'r, 'p, H: 'static> {
    Static(&'r RouteTarget<H>),
    Params(&'r RouteTarget<H>, matchit::Params<'r, 'p>),
}

impl<'r, H: 'static> RouteMatch<'r, '_, H> {
    #[must_use]
    pub const fn target(&self) -> &'r RouteTarget<H> {
        match self {
            Self::Static(target) | Self::Params(target, _) => target,
        }
    }
}

struct LayerDraft<H: 'static> {
    probe: Router<()>,
    patterns: Vec<String>,
    entries: Vec<(String, RouteTarget<H>)>,
    min_order: usize,
}

/// One `matchit::Router` layer whose distinct patterns are pairwise disjoint, so every path
/// matches at most one pattern inside the layer. Layers are ordered by `min_order` ascending.
struct ParamLayer<H: 'static> {
    router: matchit::Router<RouteTarget<H>>,
    min_order: usize,
}

#[expect(
    clippy::struct_field_names,
    reason = "Fields categorize routes by type: static_routes, param_routes"
)]
pub struct FrozenRouter<H: 'static> {
    static_routes: [AHashMap<Box<str>, RouteTarget<H>>; HTTP_METHOD_COUNT],
    param_routes: [Box<[ParamLayer<H>]>; HTTP_METHOD_COUNT],
    has_host_routes: bool,
}

impl<H: 'static> std::fmt::Debug for FrozenRouter<H> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let static_routes: usize = self.static_routes.iter().map(|routes| routes.len()).sum();
        f.debug_struct("FrozenRouter")
            .field("static_routes", &static_routes)
            .field("has_host_routes", &self.has_host_routes)
            .finish_non_exhaustive()
    }
}

impl<H: 'static> FrozenRouter<H> {
    #[inline]
    #[must_use]
    pub const fn has_host_routes(&self) -> bool {
        self.has_host_routes
    }

    #[inline(always)]
    pub fn resolve<'r, 'p>(
        &'r self,
        method: HttpMethod,
        path: &'p str,
        host: Option<&str>,
    ) -> Option<RouteMatch<'r, 'p, H>> {
        let idx = method as usize;
        let host_allowed = |target: &RouteTarget<H>| {
            target
                .host
                .as_deref()
                .is_none_or(|pattern| host.is_some_and(|h| h == pattern))
        };
        let mut best = self.static_routes[idx]
            .get(path)
            .and_then(|target| target.chain().find(|target| host_allowed(target)))
            .map(RouteMatch::Static);
        for layer in &self.param_routes[idx] {
            if best
                .as_ref()
                .is_some_and(|matched| matched.target().order < layer.min_order)
            {
                break;
            }
            if let Ok(matched) = layer.router.at(path)
                && let Some(target) = matched.value.chain().find(|target| {
                    convertors_match(&target.convertors, &matched.params) && host_allowed(target)
                })
                && best
                    .as_ref()
                    .is_none_or(|current| target.order < current.target().order)
            {
                best = Some(RouteMatch::Params(target, matched.params));
            }
        }
        best
    }

    /// The methods of the first registered route that matches `path`, or 0 when none does.
    /// Like Starlette's partial match, only that route's methods go in the `Allow` header.
    #[must_use]
    pub fn allowed_methods(&self, path: &str, host: Option<&str>) -> u8 {
        HttpMethod::iter()
            .filter_map(|method| self.resolve(method, path, host))
            .map(|route_match| route_match.target())
            .min_by_key(|target| target.order)
            .map_or(0, |target| target.allow)
    }
}

pub struct FrozenRouterBuilder<H: 'static> {
    static_routes: [AHashMap<Box<str>, RouteTarget<H>>; HTTP_METHOD_COUNT],
    param_entries: [Vec<(String, RouteTarget<H>)>; HTTP_METHOD_COUNT],
    has_host_routes: bool,
    route_count: usize,
}

impl<H: 'static> FrozenRouterBuilder<H> {
    #[must_use]
    pub fn new() -> Self {
        Self {
            static_routes: from_fn(|_| AHashMap::new()),
            param_entries: from_fn(|_| Vec::new()),
            has_host_routes: false,
            route_count: 0,
        }
    }

    /// Adds a route for `method`. `allow` holds the bits of every method of the
    /// route, so a 405 on its path lists them.
    pub fn add_route(
        &mut self,
        method: HttpMethod,
        path: &str,
        handler: &'static H,
        host: Option<&str>,
        allow: u8,
    ) {
        let (normalized, has_params, convertors) = normalize_register(path);
        self.has_host_routes |= host.is_some();
        let order = self.route_count;
        self.route_count += 1;
        let target = |empty_tail| RouteTarget {
            handler,
            pattern: normalized.as_ref().into(),
            convertors: convertors.as_slice().into(),
            host: host.map(Into::into),
            allow,
            empty_tail,
            order,
            next: None,
        };
        // like Starlette's `path` convertor, which also matches nothing, `/p/{x:path}`
        // matches `/p/`: matchit's catch-all does not, so that path is a target of its own.
        if let Some((head, index)) = without_path_tail(&normalized, &convertors) {
            self.insert(method, head.to_owned(), index > 0, target(Some(index)));
        }
        let target = target(None);
        self.insert(method, normalized.into_owned(), has_params, target);
    }

    fn insert(
        &mut self,
        method: HttpMethod,
        pattern: String,
        has_params: bool,
        target: RouteTarget<H>,
    ) {
        let idx = method as usize;
        if has_params {
            self.param_entries[idx].push((pattern, target));
            return;
        }
        match self.static_routes[idx].entry(pattern.into_boxed_str()) {
            Entry::Occupied(mut first) => first.get_mut().push(target),
            Entry::Vacant(slot) => {
                slot.insert(target);
            }
        }
    }

    #[must_use]
    pub fn build(self) -> FrozenRouter<H> {
        let mut param_entries = self.param_entries;
        let param_routes = from_fn(|idx| {
            let entries = take(&mut param_entries[idx]);
            if entries.is_empty() {
                return Box::from([]);
            }
            // Routes with the same pattern share one matchit entry, in registration order.
            let mut grouped: Vec<(String, RouteTarget<H>)> = Vec::with_capacity(entries.len());
            for (path, target) in entries {
                match grouped.iter_mut().find(|(existing, _)| *existing == path) {
                    Some((_, first)) => first.push(target),
                    None => grouped.push((path, target)),
                }
            }
            // Partition overlapping or matchit-conflicting patterns into disjoint layers so no
            // route is dropped and convertor/host/order fallbacks remain exact.
            let mut drafts: Vec<LayerDraft<H>> = Vec::new();
            'routes: for (path, target) in grouped {
                let order = target.order;
                for layer in &mut drafts {
                    if !layer
                        .patterns
                        .iter()
                        .any(|existing| patterns_overlap(existing, &path))
                        && layer.probe.insert(&path, ()).is_ok()
                    {
                        layer.patterns.push(path.clone());
                        layer.entries.push((path, target));
                        continue 'routes;
                    }
                }
                let mut probe = Router::new();
                match probe.insert(&path, ()) {
                    Ok(()) => drafts.push(LayerDraft {
                        probe,
                        patterns: vec![path.clone()],
                        entries: vec![(path, target)],
                        min_order: order,
                    }),
                    Err(e) => tracing::warn!("Failed to insert parameterized route '{path}': {e}"),
                }
            }
            drafts
                .into_iter()
                .map(|draft| {
                    let mut router = Router::new();
                    for (path, target) in draft.entries {
                        if let Err(e) = router.insert(&path, target) {
                            tracing::warn!("Failed to insert parameterized route '{path}': {e}");
                        }
                    }
                    ParamLayer {
                        router,
                        min_order: draft.min_order,
                    }
                })
                .collect()
        });

        FrozenRouter {
            static_routes: self.static_routes,
            param_routes,
            has_host_routes: self.has_host_routes,
        }
    }
}

impl<H: 'static> Default for FrozenRouterBuilder<H> {
    fn default() -> Self {
        Self::new()
    }
}

/// Whether two normalized `matchit` route patterns can both match some request path.
/// Two patterns are provably disjoint if, before any catch-all `{*...}`, they differ at a
/// pure-literal segment or have different segment counts.
fn patterns_overlap(a: &str, b: &str) -> bool {
    let mut a_segs = a.split('/');
    let mut b_segs = b.split('/');
    loop {
        match (a_segs.next(), b_segs.next()) {
            (Some(sa), Some(sb)) => {
                if sa.contains("{*") || sb.contains("{*") {
                    return true;
                }
                if !sa.contains('{') && !sb.contains('{') && sa != sb {
                    return false;
                }
            }
            (Some(sa), None) => return sa.contains("{*"),
            (None, Some(sb)) => return sb.contains("{*"),
            (None, None) => return true,
        }
    }
}

/// Checks each typed convertor against its captured value.
/// A parameter without a convertor always passes.
fn convertors_match(
    convertors: &[(String, PathConvertor)],
    params: &matchit::Params<'_, '_>,
) -> bool {
    convertors.iter().all(|(name, convertor)| {
        params
            .iter()
            .find(|(param_name, _)| *param_name == name)
            .is_none_or(|(_, value)| convertor.matches(value))
    })
}

/// The pattern of a route that ends with a `{name:path}` parameter without it, and the
/// index of that parameter among the parameters of the route.
fn without_path_tail<'a>(
    pattern: &'a str,
    convertors: &[(String, PathConvertor)],
) -> Option<(&'a str, usize)> {
    let (name, PathConvertor::Path) = convertors.last()? else {
        return None;
    };
    let head = pattern
        .strip_suffix('}')?
        .strip_suffix(name.as_str())?
        .strip_suffix("{*")?;
    Some((head, convertors.len() - 1))
}

/// The `matchit` pattern of a route path: `{name:path}` becomes `{*name}` and the other
/// convertors are removed, as the route table registers it.
#[must_use]
pub fn matchit_pattern(path: &str) -> Cow<'_, str> {
    normalize_register(path).0
}

fn normalize_register(input: &str) -> (Cow<'_, str>, bool, Vec<(String, PathConvertor)>) {
    let base = if input.starts_with('/') {
        Cow::Borrowed(input)
    } else {
        let mut s = String::with_capacity(input.len() + 1);
        s.push('/');
        s.push_str(input);
        Cow::Owned(s)
    };

    let mut has_params = false;
    let mut in_param = false;
    let bytes = base.as_bytes();
    let mut i = 0;
    let len = bytes.len();

    while i < len {
        match bytes[i] {
            b'{' => {
                if i + 1 < len && bytes[i + 1] == b'{' {
                    i += 2;
                    continue;
                }
                if in_param {
                    return (base, false, Vec::new());
                }
                in_param = true;
                has_params = true;
            }
            b'}' => {
                if i + 1 < len && bytes[i + 1] == b'}' {
                    i += 2;
                    continue;
                }
                if !in_param {
                    return (base, false, Vec::new());
                }
                in_param = false;
            }
            _ => {}
        }
        i += 1;
    }

    if in_param {
        return (base, false, Vec::new());
    }

    if !base.contains(':') {
        return (base, has_params, Vec::new());
    }

    let mut out = String::with_capacity(base.len());
    let mut convertors: Vec<(String, PathConvertor)> = Vec::new();
    let mut rest = base.as_ref();
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open..];
        if let Some(close) = after[1..].find('}') {
            let inner = &after[1..=close];
            let (name, convertor) = match inner.split_once(':') {
                Some((name, conv)) => (name, PathConvertor::from_name(conv)),
                None => (inner, Some(PathConvertor::Str)),
            };
            match convertor {
                Some(PathConvertor::Path) => {
                    has_params = true;
                    out.push('{');
                    out.push('*');
                    out.push_str(name);
                    out.push('}');
                    convertors.push((name.to_string(), PathConvertor::Path));
                }
                Some(convertor) => {
                    has_params = true;
                    out.push('{');
                    out.push_str(name);
                    out.push('}');
                    convertors.push((name.to_string(), convertor));
                }
                None => out.push_str(&after[..close + 2]),
            }
            rest = &after[close + 2..];
        } else {
            out.push_str(after);
            rest = "";
        }
    }
    out.push_str(rest);

    (
        if out == base { base } else { Cow::Owned(out) },
        has_params,
        convertors,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn add(
        builder: &mut FrozenRouterBuilder<&'static str>,
        method: HttpMethod,
        path: &str,
        name: &'static &'static str,
        host: Option<&str>,
    ) {
        builder.add_route(method, path, name, host, method.bit());
    }

    #[test]
    fn conflicting_param_names_are_not_dropped() {
        let mut builder = FrozenRouterBuilder::new();
        add(
            &mut builder,
            HttpMethod::GET,
            "/items/{id:int}",
            &"item_int",
            None,
        );
        add(
            &mut builder,
            HttpMethod::GET,
            "/items/{slug}",
            &"item_slug",
            None,
        );
        add(
            &mut builder,
            HttpMethod::POST,
            "/items/{slug}",
            &"create_slug",
            None,
        );
        let router = builder.build();

        assert_eq!(
            router
                .resolve(HttpMethod::GET, "/items/42", None)
                .map(|m| *m.target().handler),
            Some("item_int")
        );
        assert_eq!(
            router
                .resolve(HttpMethod::GET, "/items/abc", None)
                .map(|m| *m.target().handler),
            Some("item_slug")
        );
        assert_eq!(
            router.allowed_methods("/items/abc", None),
            HttpMethod::GET.bit()
        );
    }

    #[test]
    fn convertor_and_host_mismatch_fall_back_to_later_routes() {
        let mut builder = FrozenRouterBuilder::new();
        add(
            &mut builder,
            HttpMethod::GET,
            "/files/{id:int}/info",
            &"file_int",
            None,
        );
        add(
            &mut builder,
            HttpMethod::GET,
            "/{rest:path}",
            &"catchall",
            None,
        );
        let router = builder.build();

        assert_eq!(
            router
                .resolve(HttpMethod::GET, "/files/42/info", None)
                .map(|m| *m.target().handler),
            Some("file_int")
        );
        assert_eq!(
            router
                .resolve(HttpMethod::GET, "/files/abc/info", None)
                .map(|m| *m.target().handler),
            Some("catchall")
        );

        let mut host_builder = FrozenRouterBuilder::new();
        add(
            &mut host_builder,
            HttpMethod::GET,
            "/{rest:path}",
            &"host_a",
            Some("a.example.com"),
        );
        add(
            &mut host_builder,
            HttpMethod::GET,
            "/items/{id:int}",
            &"host_b",
            Some("b.example.com"),
        );
        let host_router = host_builder.build();

        assert_eq!(
            host_router
                .resolve(HttpMethod::GET, "/items/42", Some("a.example.com"))
                .map(|m| *m.target().handler),
            Some("host_a")
        );
        assert_eq!(
            host_router
                .resolve(HttpMethod::GET, "/items/42", Some("b.example.com"))
                .map(|m| *m.target().handler),
            Some("host_b")
        );
        assert_eq!(
            host_router.allowed_methods("/items/42", Some("a.example.com")),
            HttpMethod::GET.bit()
        );
    }

    #[test]
    fn overlapping_static_and_param_routes_follow_registration_order() {
        let mut builder = FrozenRouterBuilder::new();
        add(
            &mut builder,
            HttpMethod::GET,
            "/order/{id}",
            &"dynamic_first",
            None,
        );
        add(
            &mut builder,
            HttpMethod::GET,
            "/order/me",
            &"static_second",
            None,
        );
        add(
            &mut builder,
            HttpMethod::GET,
            "/{a}/static",
            &"param_first",
            None,
        );
        add(
            &mut builder,
            HttpMethod::GET,
            "/static/{b}",
            &"static_first",
            None,
        );
        let router = builder.build();

        assert_eq!(
            router
                .resolve(HttpMethod::GET, "/order/me", None)
                .map(|m| *m.target().handler),
            Some("dynamic_first")
        );
        assert_eq!(
            router
                .resolve(HttpMethod::GET, "/static/static", None)
                .map(|m| *m.target().handler),
            Some("param_first")
        );
        assert_eq!(
            router
                .resolve(HttpMethod::GET, "/static/other", None)
                .map(|m| *m.target().handler),
            Some("static_first")
        );
    }
}
