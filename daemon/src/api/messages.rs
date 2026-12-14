//! History + catalogs (§Canonical API): `GET /api/v1/messages` (pull-mode
//! `after_seq` cursor / `before_seq` history pages / latest), `/contacts`,
//! `/delivery?id=`.

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::store::contacts::Contact;
use crate::store::journal::JournalEntry;

use super::send::{stage_code, stage_detail};
use super::{err_resp, SharedState};

fn default_limit() -> usize {
    200
}

#[derive(Deserialize)]
pub struct MessagesQuery {
    #[serde(default = "default_limit")]
    pub limit: usize,
    #[serde(default)]
    pub before_seq: Option<u64>,
    #[serde(default)]
    pub after_seq: Option<u64>,
}

/// GET /api/v1/messages — the journal is the backing store: `after_seq` is
/// the pull-consumer cursor (entries strictly AFTER the last seen seq,
/// oldest first, at-least-once); `before_seq` pages history newest-first;
/// without either it returns the latest `limit` entries newest-first.
/// Core shared with the MCP `get_messages` tool.
pub(crate) async fn messages_payload(
    state: &SharedState,
    account: Option<&str>,
    before_seq: Option<u64>,
    after_seq: Option<u64>,
    limit_raw: usize,
) -> Result<Value, (StatusCode, String)> {
    let engine = state.engine_for(account).map_err(engine_err)?;
    if before_seq.is_some() && after_seq.is_some() {
        return Err((
            StatusCode::BAD_REQUEST,
            "use either before_seq or after_seq, not both".into(),
        ));
    }
    let limit = limit_raw.clamp(1, 1000);
    let (entries, has_more) = if let Some(after) = after_seq {
        let entries = engine
            .journal
            .read_range(after + 1, limit + 1)
            .unwrap_or_default();
        let has_more = entries.len() > limit;
        (entries.into_iter().take(limit).collect(), has_more)
    } else if let Some(before) = before_seq {
        // Window [before-limit, before): read enough, keep seq < before,
        // newest first.
        let from = before.saturating_sub(limit as u64);
        let entries = engine
            .journal
            .read_range(from, limit.saturating_mul(2))
            .unwrap_or_default();
        let mut page: Vec<JournalEntry> = entries
            .into_iter()
            .filter(|e| e.seq < before)
            .collect();
        if page.len() > limit {
            page = page.split_off(page.len() - limit);
        }
        let has_more = page.first().map(|e| e.seq > 1).unwrap_or(false);
        page.reverse();
        (page, has_more)
    } else {
        let next = engine.journal.next_seq();
        let from = next.saturating_sub(limit as u64);
        let entries = engine
            .journal
            .read_range(from, limit)
            .unwrap_or_default();
        let has_more = entries.first().map(|e| e.seq > 1).unwrap_or(false);
        let mut page = entries;
        page.reverse();
        (page, has_more)
    };
    let messages: Vec<Value> = entries.iter().map(entry_json).collect();
    Ok(json!({
        "ok": true,
        "messages": messages,
        "has_more": has_more,
    }))
}

pub async fn messages(
    State(state): State<SharedState>,
    scope: super::accounts::AccountScope,
    Query(q): Query<MessagesQuery>,
) -> Response {
    match messages_payload(&state, scope.0.as_deref(), q.before_seq, q.after_seq, q.limit).await {
        Ok(v) => Json(v).into_response(),
        Err((status, msg)) => err_resp(status, msg),
    }
}

/// Account-unaware resolution for the `Err((status, msg))` payload fns:
/// unknown account → 404, no session → the historical 503.
pub(crate) fn engine_err(e: String) -> (StatusCode, String) {
    if e.starts_with("unknown account") {
        (StatusCode::NOT_FOUND, e)
    } else {
        (StatusCode::SERVICE_UNAVAILABLE, "not logged in".into())
    }
}

/// One journal entry in the §API shape (parsed projection + seq/ts +
/// upstream message_id when present). The verbatim `raw` stays in the
/// journal file — the API surface stays lean.
fn entry_json(entry: &JournalEntry) -> Value {
    let p = &entry.parsed;
    let mut v = json!({
        "seq": entry.seq,
        "ts": entry.ts,
        "from": p.from,
        "from_name": p.from_name,
        "msg_type": p.msg_type,
        "text": p.text,
    });
    if let Some(media) = &p.media {
        v["media"] = media.clone();
    }
    if let Some(quote) = &p.quote {
        v["reference"] = quote.clone();
    }
    if let Some(id) = entry.raw.get("message_id") {
        v["message_id"] = id.clone();
    }
    v
}

/// GET /api/v1/contacts — learned contacts + proactive-send readiness.
/// `last_context_token` is intentionally NOT exposed.
/// Core shared with the MCP `list_contacts` tool.
pub(crate) fn contacts_payload(
    state: &SharedState,
    account: Option<&str>,
) -> Result<Value, (StatusCode, String)> {
    let engine = state.engine_for(account).map_err(engine_err)?;
    let list: Vec<Value> = engine
        .contacts
        .all()
        .into_iter()
        .map(|(user_id, c)| contact_json(&engine, &user_id, &c))
        .collect();
    Ok(json!({
        "ok": true,
        "contacts": list,
    }))
}

pub async fn contacts(
    State(state): State<SharedState>,
    scope: super::accounts::AccountScope,
) -> Response {
    match contacts_payload(&state, scope.0.as_deref()) {
        Ok(v) => Json(v).into_response(),
        Err((status, msg)) => err_resp(status, msg),
    }
}

fn contact_json(engine: &crate::engine::Engine, user_id: &str, c: &Contact) -> Value {
    json!({
        "user_id": user_id,
        "name": c.name,
        "remark": c.remark,
        "last_inbound_at": c.last_inbound_at,
        "context_token_at": c.context_token_at,
        "can_proactive": engine.contacts.can_proactive(user_id),
        "consecutive_sends": c.consecutive_sends,
        "delivery_status": c.delivery_status,
        "muted_until": c.muted_until,
        "pending_session_id": c.pending_session_id,
    })
}

/// GET /api/v1/delivery?id= — the delivery state machine's current stage
/// (direct/accepted_unconfirmed/buffered/pulled/uncertain/discarded/failed).
/// Core shared with the MCP `get_delivery` tool.
pub(crate) fn delivery_payload(
    state: &SharedState,
    account: Option<&str>,
    id: &str,
) -> Result<Value, (StatusCode, String)> {
    let engine = state.engine_for(account).map_err(engine_err)?;
    match engine.gate.stage_of(id) {
        Some(stage) => Ok(json!({
            "ok": true,
            "id": id,
            "delivery_stage": stage_code(&stage),
            "stage": stage_detail(&stage),
        })),
        None => Err((StatusCode::NOT_FOUND, "unknown delivery id".into())),
    }
}

pub async fn delivery(
    State(state): State<SharedState>,
    scope: super::accounts::AccountScope,
    Query(q): Query<DeliveryQuery>,
) -> Response {
    match delivery_payload(&state, scope.0.as_deref(), &q.id) {
        Ok(v) => Json(v).into_response(),
        Err((status, msg)) => err_resp(status, msg),
    }
}

#[derive(Deserialize)]
pub struct DeliveryQuery {
    pub id: String,
}

#[cfg(test)]
mod messages_tests {
    use super::super::testutil::{
        build_engine, journal_append, read_sse, set_engine, spawn_app, test_state, TestClient,
        TEST_TOKEN,
    };
    use serde_json::json;

    async fn app() -> (std::sync::Arc<super::super::AppState>, std::path::PathBuf, TestClient) {
        let (state, dir, _fake) = test_state("");
        let engine = build_engine(&state, "user-9");
        set_engine(&state, engine);
        let addr = spawn_app(state.clone()).await;
        (state, dir, TestClient::new(addr))
    }


    #[tokio::test]
    async fn messages_fresh_install_is_empty() {
        let (_state, dir, client) = app().await;
        let r = client.get("/api/v1/messages", Some(TEST_TOKEN)).await;
        assert_eq!(r.status, 200);
        let b = r.json();
        assert_eq!(b["ok"], true);
        assert_eq!(b["messages"].as_array().unwrap().len(), 0);
        assert_eq!(b["has_more"], false);
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn messages_after_seq_cursor_walks_forward() {
        let (state, dir, client) = app().await;
        let engine = state.engine().expect("engine");
        for i in 1..=3u64 {
            journal_append(&engine, "user-1", &format!("m{i}"), 1000 + i);
        }
        // Cursor after 0 (fresh consumer) → all, oldest first.
        let r = client
            .get("/api/v1/messages?after_seq=0", Some(TEST_TOKEN))
            .await;
        let seqs: Vec<u64> = r.json()["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["seq"].as_u64().unwrap())
            .collect();
        assert_eq!(seqs, vec![1, 2, 3]);
        // Cursor after 1 → strictly past it.
        let r = client
            .get("/api/v1/messages?after_seq=1", Some(TEST_TOKEN))
            .await;
        let b = r.json();
        let seqs: Vec<u64> = b["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["seq"].as_u64().unwrap())
            .collect();
        assert_eq!(seqs, vec![2, 3]);
        // Cursor at the end → empty.
        let r = client
            .get("/api/v1/messages?after_seq=3", Some(TEST_TOKEN))
            .await;
        assert_eq!(r.json()["messages"].as_array().unwrap().len(), 0);
        // Content check: from + text + message_id ride along.
        let r = client
            .get("/api/v1/messages?after_seq=2", Some(TEST_TOKEN))
            .await;
        let body = r.json();
        let m = &body["messages"].as_array().unwrap()[0];
        assert_eq!(m["from"], "user-1");
        assert_eq!(m["text"], "m3");
        assert_eq!(m["message_id"], 1003);
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn messages_before_seq_pages_history_newest_first() {
        let (state, dir, client) = app().await;
        let engine = state.engine().expect("engine");
        for i in 1..=4u64 {
            journal_append(&engine, "user-1", &format!("m{i}"), 2000 + i);
        }
        // Page under the cursor 4 with limit 2 → seqs 3,2 (newest first);
        // seq 1 remains, so has_more.
        let r = client
            .get("/api/v1/messages?before_seq=4&limit=2", Some(TEST_TOKEN))
            .await;
        assert_eq!(r.status, 200);
        let b = r.json();
        let seqs: Vec<u64> = b["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["seq"].as_u64().unwrap())
            .collect();
        assert_eq!(seqs, vec![3, 2], "newest first below the cursor");
        assert_eq!(b["has_more"], true);
        // The tail page: nothing older than seq 1 → has_more false.
        let r = client
            .get("/api/v1/messages?before_seq=2&limit=5", Some(TEST_TOKEN))
            .await;
        let b = r.json();
        let seqs: Vec<u64> = b["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["seq"].as_u64().unwrap())
            .collect();
        assert_eq!(seqs, vec![1]);
        assert_eq!(b["has_more"], false);
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn messages_latest_default_and_limit_cap() {
        let (state, dir, client) = app().await;
        let engine = state.engine().expect("engine");
        for i in 1..=6u64 {
            journal_append(&engine, "user-1", &format!("m{i}"), 3000 + i);
        }
        let r = client
            .get("/api/v1/messages?limit=2", Some(TEST_TOKEN))
            .await;
        let b = r.json();
        let seqs: Vec<u64> = b["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["seq"].as_u64().unwrap())
            .collect();
        assert_eq!(seqs, vec![6, 5], "latest page, newest first");
        assert_eq!(b["has_more"], true);
        // Both cursors at once → 400.
        let r = client
            .get(
                "/api/v1/messages?after_seq=1&before_seq=2",
                Some(TEST_TOKEN),
            )
            .await;
        assert_eq!(r.status, 400);
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn contacts_list_hides_context_tokens_and_reports_can_proactive() {
        let (state, dir, client) = app().await;
        let engine = state.engine().expect("engine");
        engine
            .contacts
            .on_inbound("user-1", Some("Alice"), None, Some("fresh-token"))
            .expect("seed");
        engine
            .contacts
            .on_inbound("user-2", Some("Bob"), None, None)
            .expect("seed");
        let r = client.get("/api/v1/contacts", Some(TEST_TOKEN)).await;
        assert_eq!(r.status, 200);
        let b = r.json();
        let contacts = b["contacts"].as_array().unwrap();
        assert_eq!(contacts.len(), 2);
        let serialized = serde_json::to_string(&b).unwrap();
        assert!(
            !serialized.contains("fresh-token"),
            "context tokens must not leak over the API"
        );
        let alice = contacts
            .iter()
            .find(|c| c["user_id"] == "user-1")
            .unwrap();
        assert_eq!(alice["can_proactive"], true);
        assert_eq!(alice["name"], "Alice");
        let bob = contacts
            .iter()
            .find(|c| c["user_id"] == "user-2")
            .unwrap();
        assert_eq!(bob["can_proactive"], false);
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn delivery_lookup_direct_and_unknown() {
        let (_state, dir, fake, client) = {
            let (state, dir, fake) = test_state("");
            let engine = build_engine(&state, "user-9");
            set_engine(&state, engine.clone());
            engine
                .contacts
                .on_inbound("user-1", Some("Alice"), None, Some("ctx"))
                .expect("seed");
            let addr = spawn_app(state.clone()).await;
            (state, dir, fake, TestClient::new(addr))
        };
        fake.push_json(
            200,
            &json!({"ret":0, "message_id": 4242}),
        );
        let r = client
            .post_json(
                "/api/v1/send",
                Some(TEST_TOKEN),
                json!({"to":"Alice","text":"hi","request_id":"rid-1"}),
            )
            .await;
        assert_eq!(r.status, 200);
        let r = client
            .get("/api/v1/delivery?id=rid-1", Some(TEST_TOKEN))
            .await;
        assert_eq!(r.status, 200);
        let b = r.json();
        assert_eq!(b["delivery_stage"], "direct");
        assert_eq!(b["stage"]["direct"]["message_id"], 4242);
        let r = client
            .get("/api/v1/delivery?id=never-seen", Some(TEST_TOKEN))
            .await;
        assert_eq!(r.status, 404);
        assert_eq!(r.json()["ok"], false);
        std::fs::remove_dir_all(dir).ok();
    }

    // ---- SSE ----

    fn frame_id(frame: &str) -> u64 {
        frame
            .lines()
            .find(|l| l.starts_with("id:"))
            .and_then(|l| l[3..].trim().parse().ok())
            .unwrap_or(0)
    }

    fn frame_has_id(frame: &str) -> bool {
        frame.lines().any(|l| l.starts_with("id:"))
    }

    fn frame_event(frame: &str) -> String {
        frame
            .lines()
            .find(|l| l.starts_with("event:"))
            .map(|l| l[6..].trim().to_string())
            .unwrap_or_default()
    }

    #[tokio::test]
    async fn sse_replays_journal_after_last_event_id() {
        let (state, dir, _fake) = test_state("");
        let engine = build_engine(&state, "user-9");
        set_engine(&state, engine.clone());
        for i in 1..=2u64 {
            journal_append(&engine, "user-1", &format!("old{i}"), 4000 + i);
        }
        let addr = spawn_app(state).await;
        let frames = read_sse(
            addr,
            format!("/api/v1/events?token={TEST_TOKEN}&last_event_id=1"),
            Vec::new(),
            std::time::Duration::from_millis(800),
        )
        .await;
        assert_eq!(frames.len(), 1, "only seq 2 replays: {frames:?}");
        assert_eq!(frame_id(&frames[0]), 2);
        assert!(frame_has_id(&frames[0]));
        assert_eq!(frame_event(&frames[0]), "message.received");
        assert!(frames[0].contains("old2"));
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn sse_mixed_stream_only_journal_events_carry_ids() {
        let (state, dir, _fake) = test_state("");
        let engine = build_engine(&state, "user-9");
        set_engine(&state, engine.clone());
        let stored_seq = journal_append(&engine, "user-1", "stored", 5001);
        let addr = spawn_app(state.clone()).await;
        // Connect first, then emit a live journal event + three live-only
        // events around it.
        let reader = tokio::spawn(read_sse(
            addr,
            format!("/api/v1/events?token={TEST_TOKEN}"),
            Vec::new(),
            std::time::Duration::from_millis(900),
        ));
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        let _ = engine.bus.send(crate::engine::Event::Login);
        let live_seq = journal_append(&engine, "user-2", "live", 5002);
        let _ = engine.bus.send(crate::engine::Event::MessageReceived {
            seq: live_seq,
            from: "user-2".into(),
            from_name: Some("Bob".into()),
            text: Some("live".into()),
            msg_type: 1,
        });
        let _ = engine.bus.send(crate::engine::Event::MessageSent {
            to: "user-2".into(),
            message_id: Some(77),
        });
        let _ = engine.bus.send(crate::engine::Event::DeliveryBuffered {
            to: "user-2".into(),
            entry_id: "pe_x".into(),
        });
        let frames = reader.await.expect("reader");
        // Exactly the message.received frames carry an id: line (the
        // replayed stored_seq + the live live_seq). login / message.sent /
        // delivery.buffered are live-only (no id) so the Last-Event-ID
        // space stays journal-only.
        let with_ids: Vec<&String> = frames.iter().filter(|f| frame_has_id(f)).collect();
        assert_eq!(with_ids.len(), 2, "only message.received frames have ids: {frames:?}");
        assert!(with_ids.iter().all(|f| frame_event(f) == "message.received"));
        assert_eq!(frame_id(with_ids[0]), stored_seq);
        assert_eq!(frame_id(with_ids[1]), live_seq);
        assert!(frames.iter().any(|f| frame_event(f) == "login" && !frame_has_id(f)));
        assert!(frames.iter().any(|f| frame_event(f) == "message.sent" && !frame_has_id(f)));
        assert!(frames.iter().any(|f| frame_event(f) == "delivery.buffered" && !frame_has_id(f)));
        // Reconnect at the stored cursor replays exactly the journal
        // entries after it — no losses, no duplicate ids, no live-only
        // events.
        let replay = read_sse(
            addr,
            format!("/api/v1/events?token={TEST_TOKEN}&last_event_id={stored_seq}"),
            Vec::new(),
            std::time::Duration::from_millis(700),
        )
        .await;
        let ids: Vec<u64> = replay.iter().filter(|f| frame_has_id(f)).map(|f| frame_id(f)).collect();
        assert_eq!(ids, vec![live_seq], "dense, no losses: {replay:?}");
        assert!(!replay.iter().any(|f| frame_event(f) != "message.received"), "{replay:?}");
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn sse_requires_token() {
        let (state, dir, _fake) = test_state("");
        let engine = build_engine(&state, "user-9");
        set_engine(&state, engine);
        let addr = spawn_app(state).await;
        let frames = read_sse(
            addr,
            "/api/v1/events".to_string(),
            Vec::new(),
            std::time::Duration::from_millis(400),
        )
        .await;
        assert!(frames.is_empty(), "unauthenticated SSE yields no frames");
        std::fs::remove_dir_all(dir).ok();
    }
}
