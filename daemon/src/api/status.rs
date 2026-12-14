//! `GET /api/v1/status` (§Canonical API field list).

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};

use crate::store::unix_now;

use super::{accounts::AccountScope, SharedState};

pub async fn status(
    State(state): State<SharedState>,
    scope: AccountScope,
) -> Response {
    Json(status_payload_scoped(&state, scope.0.as_deref())).into_response()
}

/// The §status payload (shared with the MCP `bridge_status` tool, which
/// sees the default account). Top-level fields describe the resolved
/// account; `accounts: [...]` lists every installed identity.
pub(crate) fn status_payload(state: &SharedState) -> Value {
    status_payload_scoped(state, None)
}

pub(crate) fn status_payload_scoped(state: &SharedState, account: Option<&str>) -> Value {
    let engine = state.engine_for(account).ok();
    let (account_id, user_id, base_url, contacts, pending_total, session_age_s, last_poll_at, last_error) =
        match &engine {
            Some(e) => (
                Value::String(e.account_id.clone()),
                Value::String(e.session.ilink_user_id.clone()),
                Value::String(e.session.base_url.clone()),
                Value::from(e.contacts.count()),
                Value::from(e.pending.total()),
                Value::from(unix_now().saturating_sub(e.session.created_at)),
                match e.cursor.updated_at() {
                    Some(ts) => Value::from(ts),
                    None => Value::Null,
                },
                match e.last_error() {
                    Some((_ts, msg)) => Value::String(msg),
                    None => Value::Null,
                },
            ),
            None => (
                Value::Null,
                Value::Null,
                Value::Null,
                Value::from(0),
                Value::from(0),
                Value::Null,
                Value::Null,
                Value::Null,
            ),
        };
    let accounts: Vec<Value> = state
        .accounts_snapshot()
        .into_iter()
        .map(|(id, e, is_default)| {
            json!({
                "account_id": id,
                "ilink_bot_id": e.session.ilink_bot_id,
                "created_at": e.session.created_at,
                "last_poll_at": e.session.last_poll_at,
                "poll_running": state.poll_running_for(Some(&e.account_id)),
                "default": is_default,
            })
        })
        .collect();
    json!({
        "ok": true,
        "logged_in": engine.is_some(),
        "account_id": account_id,
        "user_id": user_id,
        "base_url": base_url,
        "poll_running": state.poll_running_for(account),
        "contacts": contacts,
        "pending_total": pending_total,
        "uptime_s": state.started_at.elapsed().as_secs(),
        "version": env!("CARGO_PKG_VERSION"),
        "session_age_s": session_age_s,
        "last_poll_at": last_poll_at,
        "last_error": last_error,
        "accounts": accounts,
    })
}
