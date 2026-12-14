//! `GET /api/v1/status` (§Canonical API field list).

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};

use crate::store::unix_now;

use super::SharedState;

pub async fn status(State(state): State<SharedState>) -> Response {
    Json(status_payload(&state)).into_response()
}

/// The §status payload (shared with the MCP `bridge_status` tool).
pub(crate) fn status_payload(state: &SharedState) -> Value {
    let engine = state.engine();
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
    json!({
        "ok": true,
        "logged_in": engine.is_some(),
        "account_id": account_id,
        "user_id": user_id,
        "base_url": base_url,
        "poll_running": state.poll_running(),
        "contacts": contacts,
        "pending_total": pending_total,
        "uptime_s": state.started_at.elapsed().as_secs(),
        "version": env!("CARGO_PKG_VERSION"),
        "session_age_s": session_age_s,
        "last_poll_at": last_poll_at,
        "last_error": last_error,
    })
}
