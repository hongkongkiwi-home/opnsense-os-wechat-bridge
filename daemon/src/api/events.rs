//! `GET /api/v1/events` — SSE (§Canonical API): `id:` = journal seq,
//! `Last-Event-ID` replay from the ring + journal, 15 s `: keepalive`.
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
    // (events between subscribe and the ring snapshot) is deduped by id.
    let rx = state.sse.subscribe();
    let replay = state.sse.replay(last_event_id);
    let last = last_event_id;
    let live = BroadcastStream::new(rx)
        .filter_map(|res| async move { res.ok() })
        .filter(move |ev: &StoredEvent| futures_util::future::ready(ev.id > last));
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

fn to_sse_event(stored: StoredEvent) -> Result<Event, Infallible> {
    Ok(Event::default()
        .event(stored.name)
        .id(stored.id.to_string())
        .data(stored.data.to_string()))
}
