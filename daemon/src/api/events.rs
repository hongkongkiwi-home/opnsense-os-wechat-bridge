//! `GET /api/v1/events` — SSE (§Canonical API): `id:` = journal seq
//! (`message.received` only — every other event is live-only without an
//! id line), `Last-Event-ID` replay from the ring + journal, 15 s
//! `: keepalive`.
//! Events: message.received, message.sent, login, logout, session.expired,
//! delivery.buffered, delivery.flushed (delivery.swept rides along).

use std::convert::Infallible;
use std::time::Duration;

use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use serde::Deserialize;
use tokio_stream::wrappers::BroadcastStream;

use crate::api::sse::StoredEvent;

use super::SharedState;

/// §Canonical API: 15 s keepalive comment.
pub const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);

#[derive(Deserialize, Default)]
pub struct EventsQuery {
    /// Manual cursor for clients that cannot send headers (EventSource
    /// auto-reconnect sends the Last-Event-ID header itself).
    #[serde(default)]
    pub last_event_id: Option<u64>,
}

pub async fn events(
    State(state): State<SharedState>,
    scope: super::accounts::AccountScope,
    Query(q): Query<EventsQuery>,
    headers: HeaderMap,
) -> Response {
    // The reconnect header wins over the manual query parameter.
    let last_event_id = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .or(q.last_event_id)
        .unwrap_or(0);
    // Subscribe BEFORE replaying so nothing is missed; the overlap window
    // (events between subscribe and the ring snapshot) is deduped: live
    // journal events with `id <= last` were already replayed, live-only
    // events (no id) always pass. Replay is account-scoped (§Phase 7:
    // per-account id spaces); when the request names an account, the live
    // stream narrows to it too.
    let rx = state.sse.subscribe();
    let account = scope.0.clone();
    let replay = state.sse.replay(last_event_id, account.as_deref());
    let last = last_event_id;
    let live = BroadcastStream::new(rx)
        .filter_map(|res| async move { res.ok() })
        .filter(move |ev: &StoredEvent| {
            futures_util::future::ready(
                live_passes(ev, last)
                    && account.as_deref().is_none_or(|a| ev.account_id == a),
            )
        });
    let stream = futures_util::stream::iter(replay.into_iter().map(to_sse_event))
        .chain(live.map(to_sse_event));
    Sse::new(stream)
        .keep_alive(
            KeepAlive::new()
                .interval(KEEPALIVE_INTERVAL)
                .text("keepalive"),
        )
        .into_response()
}

/// Live/replay overlap dedupe: the replay stream carries journal events up
/// to the subscribe instant, so a live `message.received` with
/// `id <= last_replayed` is a duplicate; live-only events (`id: None`) have
/// no replay source and always pass.
fn live_passes(ev: &StoredEvent, last_replayed: u64) -> bool {
    match ev.id {
        Some(id) => id > last_replayed,
        None => true,
    }
}

fn to_sse_event(stored: StoredEvent) -> Result<Event, Infallible> {
    let mut event = Event::default().event(stored.name);
    if let Some(id) = stored.id {
        event = event.id(id.to_string());
    }
    Ok(event.data(stored.data.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(id: Option<u64>, name: &'static str) -> StoredEvent {
        StoredEvent { account_id: "a".into(), id, name, data: serde_json::json!({}) }
    }

    #[test]
    fn live_filter_dedupes_replayed_ids_and_keeps_idless_events() {
        // Journal events at or below the replay cursor are duplicates.
        assert!(!live_passes(&ev(Some(3), "message.received"), 3));
        assert!(!live_passes(&ev(Some(2), "message.received"), 3));
        // Newer journal events pass.
        assert!(live_passes(&ev(Some(4), "message.received"), 3));
        // Live-only events (login, message.sent, replay.truncated, …) have
        // no replay source — they must never be dropped by the cursor.
        assert!(live_passes(&ev(None, "login"), 3));
        assert!(live_passes(&ev(None, "message.sent"), 0));
        // The publish-between-subscribe-and-replay window: replay covers
        // ids <= last, the filter suppresses exactly those.
        let last = 5;
        for id in 1..=7 {
            assert_eq!(live_passes(&ev(Some(id), "message.received"), last), id > last);
        }
    }
}
