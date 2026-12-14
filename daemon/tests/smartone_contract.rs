//! smartone-aon integration contract (§Task 4.4 / §Primary integration).
//!
//! Byte-freezes the only calls `WechatClient` (sibling daemon
//! `opnsense-os-smartone-aon`, `daemon/src/bridge.rs::Bridge::Sibling`)
//! makes against this API — `GET /api/v1/status`, `POST /api/v1/send`,
//! `POST /api/v1/pull`, `GET /api/v1/messages?after_seq=` — with the
//! bearer token read from `<data_dir>/api-token`, the file smartone reads
//! as root (no env, no shared-secret setup). Response key SETS are asserted
//! exactly, so an added or removed field fails here instead of in the field.

use std::collections::HashMap;
use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use wechatbridge_daemon::api::testutil::{build_engine, journal_append, set_engine, spawn_app, TestClient};
use wechatbridge_daemon::api::{AppState, SharedState};
use wechatbridge_daemon::config::Config;
use wechatbridge_daemon::ilink::testutil::FakeTransport;
use wechatbridge_daemon::net::client::Transport;
use wechatbridge_daemon::webhook::WebhookDispatcher;

/// The token smartone would find in `/var/db/wechat-bridge/api-token`.
const CONTRACT_TOKEN: &str = "smartone-contract-token-0123456789abcdef";

fn temp_data_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "wxbr-smartone-{name}-{}-{}",
        std::process::id(),
        rand_suffix()
    ));
    fs::create_dir_all(&dir).expect("temp data dir");
    dir
}

fn rand_suffix() -> u32 {
    // No C deps, no new crates: rough uniqueness from the clock + pid.
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .subsec_nanos();
    nanos ^ (std::process::id() << 13)
}

/// Write `<data_dir>/api-token` the way the daemon's first run does (0600).
fn write_token_file(data_dir: &Path) {
    let path = data_dir.join("api-token");
    fs::write(&path, format!("{CONTRACT_TOKEN}\n")).expect("write api-token");
    fs::set_permissions(&path, Permissions::from_mode(0o600)).expect("chmod api-token");
}

/// Contract config: NO `WECHAT_TOKEN` — the credential comes from the
/// token file, exactly as smartone-aon-daemon relies on.
fn contract_config(data_dir: &Path) -> Config {
    let map: HashMap<String, String> = [
        ("WECHAT_DATA_DIR".to_string(), data_dir.to_string_lossy().into_owned()),
        ("WECHAT_SEND_SPACING_MS".to_string(), "0".to_string()),
    ]
    .into_iter()
    .collect();
    Config::from_lookup(|k| map.get(k).cloned()).expect("contract config")
}

/// The API exactly as `main.rs::serve` builds it — file-token credential,
/// scripted transport (no network), engine installed (`logged_in=true`),
/// contact Alice → user-1 seeded — plus a `WechatClient`-style client.
async fn contract_app(name: &str) -> (SharedState, PathBuf, Arc<FakeTransport>, TestClient) {
    let dir = temp_data_dir(name);
    write_token_file(&dir);
    let cfg = contract_config(&dir);

    // smartone's credential path: the bearer IS `<data_dir>/api-token`.
    let token = cfg.resolve_token().expect("token from <data_dir>/api-token");
    assert_eq!(token, CONTRACT_TOKEN, "token must come from the file");

    let fake = Arc::new(FakeTransport::new(Vec::new()));
    let transport: Arc<dyn Transport> = fake.clone();
    let webhook = WebhookDispatcher::start(
        transport.clone(),
        None,
        token.clone(),
        Arc::new(Vec::new()),
        Duration::ZERO,
        1,
    );
    let state: SharedState = Arc::new(AppState::new(cfg, token, transport, webhook.0));
    let engine = build_engine(&state, "user-9");
    set_engine(&state, engine.clone());
    engine
        .contacts
        .on_inbound("user-1", Some("Alice"), None, Some("ctx-tok"))
        .expect("seed contact");
    let addr = spawn_app(state.clone()).await;
    (state, dir, fake, TestClient::new(addr))
}

/// Byte-contract guard: the response's key set must equal `keys` exactly,
/// so contract drift (added/renamed/removed fields) fails this test.
fn assert_keys(body: &Value, keys: &[&str]) {
    let obj = body.as_object().unwrap_or_else(|| panic!("not an object: {body}"));
    let mut actual: Vec<&str> = obj.keys().map(String::as_str).collect();
    actual.sort_unstable();
    let mut expected: Vec<&str> = keys.to_vec();
    expected.sort_unstable();
    assert_eq!(actual, expected, "contract drift: {body}");
}

fn sendmessage_ok(id: u64) -> Value {
    json!({"ret": 0, "message_id": id})
}

#[test]
fn api_token_file_is_the_smartone_credential() {
    let dir = temp_data_dir("token");
    write_token_file(&dir);
    let cfg = contract_config(&dir);
    let token = cfg.resolve_token().expect("resolve from file");
    assert_eq!(token, CONTRACT_TOKEN, "file content wins over generation");
    let mode = fs::metadata(dir.join("api-token")).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600, "api-token must stay 0600");
    fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn status_shape_is_frozen_and_logged_in() {
    let (_state, dir, _fake, client) = contract_app("status").await;
    let r = client
        .get("/api/v1/status", Some(CONTRACT_TOKEN))
        .await;
    assert_eq!(r.status, 200);
    assert_eq!(r.header("content-type"), Some("application/json"));
    let b = r.json();
    assert_keys(
        &b,
        &[
            "ok",
            "logged_in",
            "account_id",
            "user_id",
            "base_url",
            "poll_running",
            "contacts",
            "pending_total",
            "uptime_s",
            "version",
            "session_age_s",
            "last_poll_at",
            "last_error",
            // §Phase 7 (additive, 2026-12-15): per-identity list; the
            // top-level fields above stay = the default account.
            "accounts",
        ],
    );
    assert_eq!(b["ok"], true);
    assert_eq!(b["logged_in"], true, "WechatClient::check gates on this");
    assert_eq!(b["account_id"], "user-9");
    assert_eq!(b["contacts"], 1);
    assert_eq!(b["pending_total"], 0);
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn send_direct_shape_is_frozen() {
    let (_state, dir, fake, client) = contract_app("direct").await;
    fake.push_json(200, &sendmessage_ok(42));
    // Exactly the body WechatClient::send_text builds: {"to", "text"} only.
    let r = client
        .post_json("/api/v1/send", Some(CONTRACT_TOKEN), json!({"to": "Alice", "text": "SMS 1234"}))
        .await;
    assert_eq!(r.status, 200);
    let b = r.json();
    assert_keys(&b, &["ok", "message_id", "delivery_stage", "stage"]);
    assert_eq!(b["ok"], true);
    assert_eq!(b["message_id"], 42);
    assert_eq!(b["delivery_stage"], "direct");
    assert_eq!(b["stage"], json!({"direct": {"message_id": 42}}));
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn send_accepted_unconfirmed_shape_is_frozen() {
    let (_state, dir, fake, client) = contract_app("unconfirmed").await;
    // Ack without message_id → accepted_unconfirmed (never retried).
    fake.push_json(200, &json!({"ret": 0}));
    let r = client
        .post_json("/api/v1/send", Some(CONTRACT_TOKEN), json!({"to": "Alice", "text": "SMS 5678"}))
        .await;
    assert_eq!(r.status, 200);
    let b = r.json();
    assert_keys(&b, &["ok", "message_id", "delivery_stage", "stage"]);
    assert_eq!(b["ok"], true);
    assert_eq!(b["message_id"], Value::Null);
    assert_eq!(b["delivery_stage"], "accepted_unconfirmed");
    assert_eq!(b["stage"], json!({"accepted_unconfirmed": {}}));
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn buffered_send_is_http_200_with_quota_10() {
    let (state, dir, _fake, client) = contract_app("buffered").await;
    // SMS burst: contact hit the 10-consecutive limit (per-contact iLink cap).
    state
        .engine()
        .expect("engine")
        .contacts
        .record_sends("user-1", wechatbridge_daemon::store::contacts::DeliveryStatus::Normal, 10)
        .expect("prime counter");
    let r = client
        .post_json("/api/v1/send", Some(CONTRACT_TOKEN), json!({"to": "Alice", "text": "burst 11"}))
        .await;
    // smartone must treat this as logged-and-done, not retry.
    assert_eq!(r.status, 200);
    let b = r.json();
    assert_keys(&b, &["ok", "buffered", "entry_id", "blocked_reason", "delivery_stage"]);
    assert_eq!(b["ok"], true);
    assert_eq!(b["buffered"], true);
    assert_eq!(b["blocked_reason"], "quota_10");
    assert_eq!(b["delivery_stage"], "buffered");
    assert!(b["entry_id"].is_string());
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn contacts_shape_is_frozen() {
    // Doc claim (docs/integration-smartone.md: GET /api/v1/contacts is the
    // GUI target picker) — freeze the exact top-level and per-contact key
    // sets so added/removed fields fail here first.
    let (_state, dir, _fake, client) = contract_app("contacts").await;
    let r = client
        .get("/api/v1/contacts", Some(CONTRACT_TOKEN))
        .await;
    assert_eq!(r.status, 200);
    assert_eq!(r.header("content-type"), Some("application/json"));
    let b = r.json();
    assert_keys(&b, &["ok", "contacts"]);
    let list = b["contacts"].as_array().expect("contacts array");
    assert_eq!(list.len(), 1, "Alice seeded: {b}");
    assert_keys(
        &list[0],
        &[
            "user_id",
            "name",
            "remark",
            "last_inbound_at",
            "context_token_at",
            "can_proactive",
            "consecutive_sends",
            "delivery_status",
            "muted_until",
            "pending_session_id",
        ],
    );
    assert_eq!(list[0]["user_id"], "user-1");
    assert_eq!(list[0]["name"], "Alice");
    assert_eq!(list[0]["can_proactive"], true, "fresh ctx-tok → proactive ok");
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn send_allow_buffer_false_blocked_is_http_400() {
    // Doc claim: "Blocked with `allow_buffer=false`: HTTP 400." Freeze the
    // 400 envelope smartone must expect when the burst cap hits with
    // buffering refused.
    let (state, dir, _fake, client) = contract_app("no-buffer").await;
    state
        .engine()
        .expect("engine")
        .contacts
        .record_sends("user-1", wechatbridge_daemon::store::contacts::DeliveryStatus::Normal, 10)
        .expect("prime counter");
    let r = client
        .post_json(
            "/api/v1/send",
            Some(CONTRACT_TOKEN),
            json!({"to": "Alice", "text": "burst 13", "allow_buffer": false}),
        )
        .await;
    assert_eq!(r.status, 400);
    let b = r.json();
    assert_keys(&b, &["ok", "error", "blocked_reason"]);
    assert_eq!(b["ok"], false);
    assert_eq!(b["blocked_reason"], "quota_10");
    assert!(b["error"].as_str().expect("error string").contains("allow_buffer=false"));
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn pull_flushes_buffered_and_messages_replay_shape() {
    let (state, dir, fake, client) = contract_app("pull").await;
    // Buffer one message (limit hit); the flush test below covers the
    // caveat + the post-reply pull.
    let engine = state.engine().expect("engine");
    engine
        .contacts
        .record_sends("user-1", wechatbridge_daemon::store::contacts::DeliveryStatus::Normal, 10)
        .expect("prime counter");
    let buffered = client
        .post_json("/api/v1/send", Some(CONTRACT_TOKEN), json!({"to": "Alice", "text": "burst 12"}))
        .await;
    assert_eq!(buffered.json()["buffered"], true);

    fake.push_json(200, &sendmessage_ok(77));
    // First pull with the contact still at the ten-limit: nothing flushes —
    // the SMS-burst caveat shape smartone must expect (log, don't retry).
    let r = client
        .post_json("/api/v1/pull", Some(CONTRACT_TOKEN), json!({"to": "Alice"}))
        .await;
    assert_eq!(r.status, 200);
    let b = r.json();
    assert_keys(&b, &["ok", "to", "flushed", "stopped_reason"]);
    assert_eq!(b["to"], "user-1");
    assert_eq!(b["flushed"], json!([]));
    assert_eq!(b["stopped_reason"], "quota_10");

    // The user replies: any inbound resets the per-contact counter...
    engine
        .gate
        .on_inbound("user-1", Some("Alice"), None, Some("ctx-reply"))
        .expect("inbound reset");
    // ...and the next pull flushes oldest-first as `pulled`.
    let r = client
        .post_json("/api/v1/pull", Some(CONTRACT_TOKEN), json!({"to": "Alice"}))
        .await;
    assert_eq!(r.status, 200);
    let b = r.json();
    assert_keys(&b, &["ok", "to", "flushed", "stopped_reason"]);
    assert_eq!(b["ok"], true);
    assert_eq!(b["to"], "user-1");
    let flushed = b["flushed"].as_array().expect("flushed array");
    assert_eq!(flushed.len(), 1, "pull response: {b}");
    assert_keys(&flushed[0], &["entry_id", "message_id", "delivery_stage", "stage"]);
    assert_eq!(flushed[0]["message_id"], 77);
    assert_eq!(flushed[0]["delivery_stage"], "pulled");
    assert_eq!(b["stopped_reason"], Value::Null, "drained: {b}");

    // Pull consumer cursor shape: entries strictly after `after_seq`.
    journal_append(&engine, "user-1", "hello from wechat", 1);
    let r = client
        .get("/api/v1/messages?after_seq=0", Some(CONTRACT_TOKEN))
        .await;
    assert_eq!(r.status, 200);
    let b = r.json();
    assert_keys(&b, &["ok", "messages", "has_more"]);
    let messages = b["messages"].as_array().expect("messages array");
    assert_eq!(messages.len(), 1);
    assert_keys(
        &messages[0],
        &["seq", "ts", "from", "from_name", "msg_type", "text", "message_id"],
    );
    assert_eq!(messages[0]["seq"], 1);
    assert_eq!(messages[0]["from"], "user-1");
    assert_eq!(messages[0]["text"], "hello from wechat");
    // Cursor advanced: nothing strictly after seq 1.
    let r = client
        .get("/api/v1/messages?after_seq=1", Some(CONTRACT_TOKEN))
        .await;
    assert_eq!(r.status, 200);
    assert_eq!(r.json()["messages"], json!([]));
    std::fs::remove_dir_all(dir).ok();
}
