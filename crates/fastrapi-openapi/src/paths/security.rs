//! The security schemes and the security requirements of an operation.

use fastrapi_core::security::SecurityKind;
use fastrapi_routing::route::RouteEntry;
use indexmap::IndexMap;
use simd_json::json;
use simd_json::owned::Value as JsonValue;
use simd_json::prelude::ValueAsMutObject;

/// Makes the `OpenAPI` `securitySchemes` entry for a security scheme.
fn scheme_to_openapi(
    kind: &SecurityKind,
    description: Option<&str>,
    scopes: Option<&JsonValue>,
) -> JsonValue {
    let mut base = match kind {
        SecurityKind::OAuth2PasswordBearer {
            token_url,
            refresh_url,
            ..
        } => {
            let flow_scopes = scopes.cloned().unwrap_or_else(|| json!({}));
            let mut password_flow = json!({ "tokenUrl": token_url, "scopes": flow_scopes });
            if let Some(refresh) = refresh_url
                && let Some(obj) = password_flow.as_object_mut()
            {
                obj.insert(String::from("refreshUrl"), json!(refresh));
            }
            json!({ "type": "oauth2", "flows": { "password": password_flow } })
        }
        SecurityKind::OAuth2AuthorizationCode {
            authorization_url,
            token_url,
            refresh_url,
            ..
        } => {
            let flow_scopes = scopes.cloned().unwrap_or_else(|| json!({}));
            let mut code_flow = json!({
                "authorizationUrl": authorization_url,
                "tokenUrl": token_url,
                "scopes": flow_scopes,
            });
            if let Some(refresh) = refresh_url
                && let Some(obj) = code_flow.as_object_mut()
            {
                let key = String::from("refreshUrl");
                obj.insert(key, json!(refresh));
            }
            json!({ "type": "oauth2", "flows": { "authorizationCode": code_flow } })
        }
        SecurityKind::OAuth2 { flows, .. } => json!({ "type": "oauth2", "flows": flows }),
        SecurityKind::OpenIdConnect { url, .. } => json!({
            "type": "openIdConnect",
            "openIdConnectUrl": url
        }),
        SecurityKind::HTTPBearer { bearer_format, .. } => {
            let mut entry = json!({ "type": "http", "scheme": "bearer" });
            if let Some(fmt) = bearer_format
                && let Some(obj) = entry.as_object_mut()
            {
                let key = String::from("bearerFormat");
                obj.insert(key, json!(fmt));
            }
            entry
        }
        SecurityKind::HTTPBasic { .. } => json!({ "type": "http", "scheme": "basic" }),
        SecurityKind::HTTPDigest { .. } => json!({ "type": "http", "scheme": "digest" }),
        SecurityKind::APIKeyHeader { name, .. } => {
            json!({ "type": "apiKey", "in": "header", "name": name })
        }
        SecurityKind::APIKeyQuery { name, .. } => {
            json!({ "type": "apiKey", "in": "query", "name": name })
        }
        SecurityKind::APIKeyCookie { name, .. } => {
            json!({ "type": "apiKey", "in": "cookie", "name": name })
        }
        SecurityKind::Model { scheme } => scheme.clone(),
    };

    if let (Some(obj), Some(desc)) = (base.as_object_mut(), description) {
        let key = String::from("description");
        obj.insert(key, json!(desc));
    }

    base
}

/// The `security` of an operation. The schemes of the route go into `security_schemes`.
/// Like FastAPI, the scopes of one scheme merge into a single requirement, and the
/// last definition of a scheme name wins.
pub(super) fn security_requirements(
    route: &RouteEntry,
    security_schemes: &mut IndexMap<String, JsonValue>,
) -> Option<Vec<JsonValue>> {
    if route.security.is_empty() {
        return None;
    }
    let mut requirements: IndexMap<&str, Vec<&str>> = IndexMap::new();
    for req in &route.security {
        let compiled = req.scheme.as_ref();
        security_schemes.insert(
            compiled.name.clone(),
            scheme_to_openapi(
                &compiled.kind,
                compiled.description.as_deref(),
                compiled.scopes.as_ref(),
            ),
        );
        let scopes = requirements.entry(compiled.name.as_str()).or_default();
        for scope in req.scopes.iter() {
            if !scopes.contains(&scope.as_str()) {
                scopes.push(scope);
            }
        }
    }
    Some(
        requirements
            .into_iter()
            .map(|(name, scopes)| json!({ name: scopes }))
            .collect(),
    )
}
