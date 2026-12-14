//! API auth (§Canonical API): optional CIDR allow-list on every route, the
//! API token on `/api/v1` via `Authorization: Bearer` | `X-Api-Token` |
//! `?token=` — compared in constant time with the hmac crate's
//! `verify_slice`. Errors use the identical `{"ok":false,"error":…}` envelope
//! (401 unauthorized / 403 forbidden).

use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::net::SocketAddr;

use super::{err_body, SharedState};

/// CIDR gate: applied to the whole router (healthz and media included).
pub async fn cidr_check(
    State(state): State<SharedState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    req: Request,
    next: Next,
) -> Response {
    if state.cfg.ip_allowed(addr.ip()) {
        return next.run(req).await;
    }
    (StatusCode::FORBIDDEN, Json(err_body("forbidden"))).into_response()
}

/// Token gate for `/api/v1`: a supplied token must match the daemon token.
pub async fn auth(State(state): State<SharedState>, req: Request, next: Next) -> Response {
    match supplied_token(&req) {
        Some(t) if ct_eq(&t, &state.token) => next.run(req).await,
        _ => (StatusCode::UNAUTHORIZED, Json(err_body("unauthorized"))).into_response(),
    }
}

/// Token from `Authorization: Bearer <t>` | `X-Api-Token: <t>` | `?token=<t>`
/// (first match wins; the header values win over the query string).
fn supplied_token(req: &Request) -> Option<String> {
    let headers = req.headers();
    if let Some(token) = headers
        .get(header::AUTHORIZATION)
        .and_then(|raw| raw.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
    {
        return Some(token.trim().to_string());
    }
    if let Some(v) = headers.get("x-api-token").and_then(|v| v.to_str().ok()) {
        return Some(v.trim().to_string());
    }
    query_token(req.uri().query())
}

/// Minimal `?token=` extraction (no url crate: split on `&`, percent-decode).
fn query_token(query: Option<&str>) -> Option<String> {
    let query = query?;
    for pair in query.split('&') {
        let (k, v) = pair.split_once('=')?;
        if k != "token" {
            continue;
        }
        let decoded = percent_encoding::percent_decode_str(v);
        let decoded = decoded.decode_utf8().ok()?;
        let trimmed = decoded.trim();
        return (!trimmed.is_empty()).then(|| trimmed.to_string());
    }
    None
}

/// Constant-time equality: the supplied token is HMAC'd under the expected
/// token, and a fresh Mac over the expected token verifies that tag inside
/// `verify_slice` (the constant-time comparison). Any HMAC key length is
/// accepted, so `new_from_slice` cannot fail here in practice.
pub(crate) fn ct_eq(supplied: &str, expected: &str) -> bool {
    let supplied_tag = match mac_under_expected(supplied, expected) {
        Some(tag) => tag,
        None => return false,
    };
    let mut mac = match <Hmac<Sha256> as Mac>::new_from_slice(expected.as_bytes()) {
        Ok(m) => m,
        Err(_) => return false,
    };
    mac.update(expected.as_bytes());
    mac.verify_slice(supplied_tag.as_slice()).is_ok()
}

/// HMAC(msg, key = expected token).
fn mac_under_expected(
    msg: &str,
    expected: &str,
) -> Option<hmac::digest::Output<Hmac<Sha256>>> {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(expected.as_bytes()).ok()?;
    mac.update(msg.as_bytes());
    Some(mac.finalize().into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ct_eq_matches_only_equal_tokens() {
        let t = "0123456789abcdef0123456789abcdef";
        assert!(ct_eq(t, t));
        assert!(!ct_eq(&format!("{t}x"), t));
        assert!(!ct_eq("", t));
        assert!(!ct_eq(t, ""));
        // Timing-attack probes differing in one char must not pass.
        assert!(!ct_eq("0123456789abcdef0123456789abcde0", t));
    }

    #[test]
    fn query_token_parses_and_decodes() {
        assert_eq!(query_token(Some("token=abc123")), Some("abc123".into()));
        assert_eq!(
            query_token(Some("a=1&token=abc%20def")),
            Some("abc def".into())
        );
        assert_eq!(query_token(Some("a=1")), None);
        assert_eq!(query_token(Some("token=")), None);
        assert_eq!(query_token(None), None);
    }
}
