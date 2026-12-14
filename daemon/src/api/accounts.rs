//! Multi-account endpoints (§Phase 7 task 7.2): list identities, pick the
//! default, remove one (logout / purge), and start a login for an additional
//! identity. Account scoping for the rest of `/api/v1` lives here too: the
//! [`AccountScope`] extractor reads `?account_id=` (or the
//! `X-Wechat-Account` header) and every engine-touching handler resolves its
//! engine through it — omitted = the default account.

use std::convert::Infallible;

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{extract::State, Json};
use serde_json::json;

use super::err_resp;
use crate::api::{lock_or_recover, SharedState};

/// Which account a request targets: `?account_id=` wins over the
/// `X-Wechat-Account` header; neither present → `None` (default account).
/// Percent-decoded — WeChat user ids carry `@` (clients commonly
/// `encodeURIComponent` the value). Never rejects: an unknown account is
/// the handler's 404, not an extractor error.
#[derive(Debug, Clone, Default)]
pub struct AccountScope(pub Option<String>);

impl<S> FromRequestParts<S> for AccountScope
where
    S: Send + Sync,
{
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let header = parts
            .headers
            .get("x-wechat-account")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|v| !v.is_empty());
        if let Some(h) = header {
            return Ok(AccountScope(Some(h.to_owned())));
        }
        let queried = parts.uri.query().and_then(|q| {
            q.split('&').find_map(|pair| {
                let (k, v) = pair.split_once('=')?;
                (k == "account_id").then_some(v)
            })
        });
        let decoded = queried.map(|v| {
            percent_encoding::percent_decode_str(v)
                .decode_utf8_lossy()
                .into_owned()
        });
        Ok(AccountScope(decoded.filter(|v| !v.is_empty())))
    }
}

/// GET /api/v1/accounts — installed identities (no secrets; the session
/// token never appears).
pub async fn list(State(state): State<SharedState>) -> Response {
    let default = state.default_account();
    let accounts: Vec<serde_json::Value> = state
        .accounts_snapshot()
        .into_iter()
        .map(|(id, engine, is_default)| {
            json!({
                "account_id": id,
                "ilink_bot_id": engine.session.ilink_bot_id,
                "created_at": engine.session.created_at,
                "last_poll_at": engine.session.last_poll_at,
                "poll_running": state.poll_running_for(Some(&engine.account_id)),
                "default": is_default,
            })
        })
        .collect();
    Json(json!({
        "ok": true,
        "accounts": accounts,
        "default": default,
    }))
    .into_response()
}

/// POST /api/v1/accounts — start a QR login for an additional identity.
/// Same flow as `/qr/start`; the account materializes at confirm time
/// keyed by the scanned bot's user id.
pub async fn start_login(State(state): State<SharedState>) -> Response {
    super::qr::start(State(state)).await
}

/// POST /api/v1/accounts/default — switch the implicit (default) account.
/// Body: `{"account_id": "…"}`.
pub async fn set_default(
    State(state): State<SharedState>,
    Json(body): Json<serde_json::Value>,
) -> Response {
    let Some(id) = body.get("account_id").and_then(|v| v.as_str()) else {
        return err_resp(StatusCode::BAD_REQUEST, "account_id is required");
    };
    let known = lock_or_recover(&state.accounts).contains_key(id);
    if !known {
        return err_resp(StatusCode::NOT_FOUND, format!("unknown account '{id}'"));
    }
    *lock_or_recover(&state.default_account) = Some(id.to_owned());
    Json(json!({"ok": true, "default": id}))
        .into_response()
}

/// DELETE /api/v1/accounts/{id}?purge=true — stop the poller, notify
/// logout, drop the session file. `purge=true` also removes the whole
/// account store dir (journal, quotes, contacts, media). Other accounts
/// keep running; the default pointer falls over (see `remove_account`).
pub async fn remove(
    State(state): State<SharedState>,
    axum::extract::Path(id): axum::extract::Path<String>,
    axum::extract::RawQuery(raw): axum::extract::RawQuery,
) -> Response {
    let known = lock_or_recover(&state.accounts).contains_key(&id);
    if !known {
        return err_resp(StatusCode::NOT_FOUND, format!("unknown account '{id}'"));
    }
    let purge = raw
        .as_deref()
        .map(|q| q.split('&').any(|kv| kv == "purge=true" || kv == "purge=1"))
        .unwrap_or(false);
    state.remove_account(&id, true);
    if let Err(e) = crate::store::session::delete_session_for(&state.cfg.data_dir, &id) {
        return err_resp(StatusCode::INTERNAL_SERVER_ERROR, format!("logout failed: {e}"));
    }
    if purge {
        let dir = crate::store::session::account_dir(&state.cfg.data_dir, &id);
        if let Err(e) = std::fs::remove_dir_all(&dir)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return err_resp(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("cannot purge {}: {e}", dir.display()),
            );
        }
    }
    Json(json!({
        "ok": true,
        "removed": id,
        "purged": purge,
        "message": "account stopped and removed",
    }))
    .into_response()
}
