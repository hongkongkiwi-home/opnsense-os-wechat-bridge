//! iLink facade (§Phase 6, Tasks 6.2/6.3): the `/ilink/*` surface emulating
//! the upstream bot API (`ilinkai.weixin.qq.com`) against the bridge's
//! journaled session. Compatibility decision: the bridge OWNS the session —
//! the facade mints per-app credentials (§api::apps) and serves polling and
//! sends from the journal/engine, never proxying client sessions.
//!
//! Mounting mirrors `/mcp`: the router sits OUTSIDE the global CIDR layer
//! with its own auth middleware (Bearer = a facade app token or the main API
//! token) and its own CIDR gate inheriting the global allow-list. Facade
//! responses mirror the upstream wire shapes (`{ret, errmsg, …}`) so
//! reference clients (hermes adapter.py, openclaw api.ts, muse ilink.py, acp)
//! check `ret` and work unmodified.

use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Extension, Json, Router};
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use std::net::SocketAddr;

use crate::engine::Engine;
use crate::store::journal::Journal;

use super::auth;
use super::SharedState;

/// Max msgs per getupdates response (§Task 6.2).
const FACADE_BATCH: usize = 50;
/// Suggested client re-poll delay (§Task 6.2 response field).
const FACADE_LONGPOLL_MS: u64 = 5000;
/// Fallback wake while holding: the engine bus is the primary signal.
const HOLD_TICK: Duration = Duration::from_secs(1);

/// Who is calling: the main API token or a named facade app. Inserted as a
/// request extension by the auth layer; handlers key cursors off it.
#[derive(Debug, Clone)]
pub enum Caller {
    Main,
    App(String),
}

/// Cursor sig domain name: apps use their name, the main token "main".
fn caller_name(caller: &Caller) -> String {
    match caller {
        Caller::Main => "main".to_string(),
        Caller::App(name) => name.clone(),
    }
}

/// The facade error envelope — mirrors upstream so clients checking `ret`
/// see one shape for every failure (§ground rules).
fn facade_err(status: StatusCode, msg: impl std::fmt::Display) -> Response {
    (status, Json(json!({"ret": -1, "errmsg": msg.to_string()}))).into_response()
}

/// Tolerant body parse: any malformed/absent facade body is `Null`, which
/// every handler treats as "all defaults" (serde-tolerant external input).
fn parse_body(bytes: &Bytes) -> Value {
    serde_json::from_slice(bytes).unwrap_or(Value::Null)
}

// ── Auth ─────────────────────────────────────────────────────────────────

/// Facade gate: CIDR first (inheriting the global allow-list), then the
/// token — main API token or a registered app token, constant-time.
async fn auth_layer(
    State(state): State<SharedState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    mut req: Request,
    next: Next,
) -> Response {
    if !state.cfg.ip_allowed(peer.ip()) {
        return facade_err(StatusCode::FORBIDDEN, "forbidden");
    }
    let caller = match auth::supplied_token(&req) {
        Some(t) if auth::ct_eq(&t, &state.token) => Some(Caller::Main),
        Some(t) => state.apps.find_by_token(&t).map(Caller::App),
        None => None,
    };
    match caller {
        Some(caller) => {
            req.extensions_mut().insert(caller);
            next.run(req).await
        }
        None => facade_err(StatusCode::UNAUTHORIZED, "unauthorized"),
    }
}

// ── Cursors (§Task 6.2) ──────────────────────────────────────────────────

/// `wbj1.<seq>.<8 hex>`: sig = first 8 hex of HMAC-SHA256(api_token,
/// "<name>.<seq>"). Clients treat the whole string as opaque; the daemon
/// verifies on receipt, so a tampered/foreign/legacy buf falls back to a
/// seq-0 replay instead of being trusted.
fn cursor_sig(api_token: &str, name: &str, seq: u64) -> String {
    let mut mac = <Hmac<sha2::Sha256> as Mac>::new_from_slice(api_token.as_bytes())
        .expect("hmac accepts any key length");
    mac.update(format!("{name}.{seq}").as_bytes());
    let tag = mac.finalize().into_bytes();
    crate::ilink::media::hex_encode(&tag[..4])
}

fn mint_buf(api_token: &str, name: &str, seq: u64) -> String {
    format!("wbj1.{seq}.{}", cursor_sig(api_token, name, seq))
}

/// Decode a client-supplied buf for `name`. None = absent/empty (first
/// poll) or unverifiable (wrong name, tampered sig, legacy upstream buf) —
/// the caller replays from seq 0 and logs when a buf WAS supplied.
fn decode_buf(api_token: &str, name: &str, buf: Option<&str>) -> Option<u64> {
    let buf = buf?;
    let rest = buf.strip_prefix("wbj1.")?;
    let (seq, sig) = rest.split_once('.')?;
    let seq = seq.parse::<u64>().ok()?;
    auth::ct_eq(sig, &cursor_sig(api_token, name, seq)).then_some(seq)
}

// ── getupdates (§Task 6.2) ───────────────────────────────────────────────

/// Journal entries from `from_seq`, capped at [`FACADE_BATCH`], mapped to
/// their verbatim upstream raw Values with the journal seq stamped in (the
/// upstream msgs[] carry `seq` at top level). Only user messages (type 1)
/// replay — bot echoes never appear (clients expect them absent inbound).
fn facade_msgs(journal: &Journal, from_seq: u64) -> (Vec<Value>, u64) {
    // Strictly AFTER the cursor: the minted buf names the last consumed seq.
    let batch = journal
        .read_range(from_seq.saturating_add(1), FACADE_BATCH)
        .unwrap_or_default();
    let new_seq = batch.last().map(|e| e.seq).unwrap_or(from_seq);
    let msgs = batch
        .iter()
        .filter(|e| e.parsed.msg_type == crate::ilink::types::message_type::USER)
        .map(|e| {
            let mut raw = e.raw.clone();
            raw["seq"] = json!(e.seq);
            raw
        })
        .collect();
    (msgs, new_seq)
}

/// POST /ilink/bot/getupdates — replay journal entries past the opaque
/// cursor. Empty → hold up to `facade_hold` awaiting growth (engine bus
/// wake, tick, poller shutdown), then return empty ECHOING the same buf
/// (the upstream empty-poll semantics clients already implement).
pub async fn getupdates(
    State(state): State<SharedState>,
    Extension(caller): Extension<Caller>,
    bytes: Bytes,
) -> Response {
    let Some(engine) = state.engine() else {
        return facade_err(StatusCode::SERVICE_UNAVAILABLE, "not logged in");
    };
    let name = caller_name(&caller);
    let body = parse_body(&bytes);
    let sent_buf = body.get("get_updates_buf").and_then(Value::as_str);
    let from_seq = match decode_buf(&state.token, &name, sent_buf) {
        Some(seq) => seq,
        None if sent_buf.is_none() || sent_buf == Some("") => 0,
        None => {
            log::warn!(
                "facade: caller '{name}' sent an unverifiable get_updates_buf; \
                 replaying from the journal head"
            );
            0
        }
    };

    let (mut msgs, mut new_seq) = facade_msgs(&engine.journal, from_seq);
    if msgs.is_empty() {
        let (held, held_seq) = hold_for_growth(&state, &engine, from_seq).await;
        if !held.is_empty() {
            msgs.extend(held);
            new_seq = held_seq;
        }
    }

    let minted = mint_buf(&state.token, &name, new_seq);
    if let Caller::App(app) = &caller {
        // Best-effort per-app cursor persistence (§State apps/<name>.cursor):
        // diagnostics/recovery only — the wire cursor carries its own seq.
        let _ = crate::store::atomic_write(&state.apps.cursor_path(app), minted.as_bytes(), false);
    }
    Json(json!({
        "ret": 0,
        "msgs": msgs,
        "get_updates_buf": minted,
        "longpolling_timeout_ms": FACADE_LONGPOLL_MS,
    }))
    .into_response()
}

/// Bounded hold: wake on any engine bus event (messages, deliveries,
/// lifecycle) or a 1 s tick, re-reading the journal range; exit early on
/// poller shutdown / engine swap. Never exceeds `state.facade_hold`.
async fn hold_for_growth(
    state: &SharedState,
    engine: &std::sync::Arc<Engine>,
    from_seq: u64,
) -> (Vec<Value>, u64) {
    let deadline = tokio::time::Instant::now()
        + Duration::from_millis(state.facade_hold_ms.load(std::sync::atomic::Ordering::Relaxed));
    let mut events = engine.subscribe();
    let mut shutdown = state.poll_ctl_subscribe();
    loop {
        let shutdown_fut = async {
            match shutdown.as_mut() {
                Some(rx) => loop {
                    if *rx.borrow_and_update() {
                        return;
                    }
                    if rx.changed().await.is_err() {
                        return;
                    }
                },
                None => std::future::pending::<()>().await,
            }
        };
        tokio::select! {
            _ = tokio::time::sleep_until(deadline) => return (Vec::new(), from_seq),
            _ = shutdown_fut => return (Vec::new(), from_seq),
            _ = tokio::time::sleep(HOLD_TICK) => {}
            recv = events.recv() => {
                if recv.is_err() {
                    // Channel closed/lagged: the tick arm still re-checks.
                    continue;
                }
            }
        }
        let (msgs, seq) = facade_msgs(&engine.journal, from_seq);
        if !msgs.is_empty() {
            return (msgs, seq);
        }
    }
}

// ── Router (§Task 6.2; Task 6.3 adds the send/config/typing/QR routes) ───

/// The facade router, merged OUTSIDE the global CIDR layer (like `/mcp`).
pub fn router(state: SharedState) -> Router {
    Router::new()
        .route("/ilink/bot/getupdates", post(getupdates))
        .fallback(|| async { facade_err(StatusCode::NOT_FOUND, "not found") })
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            auth_layer,
        ))
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::testutil::{
        self, build_engine, journal_append, set_engine, spawn_app, test_state, TestClient,
        TEST_TOKEN,
    };
    use std::path::PathBuf;

    /// State with an engine installed, a short facade hold and one app
    /// ("hermes") registered. Returns the pieces tests touch.
    async fn facade_app() -> (
        std::sync::Arc<crate::engine::Engine>,
        SharedState,
        PathBuf,
        SocketAddr,
        String, // app token
    ) {
        let (state, dir, _fake) = test_state("");
        let engine = build_engine(&state, "acct@im.wechat");
        set_engine(&state, engine.clone());
        state.facade_hold_ms.store(300, std::sync::atomic::Ordering::Relaxed);
        let addr = spawn_app(state.clone()).await;
        let client = TestClient::new(addr);
        let token = client
            .post_json(
                "/api/v1/ilink/apps",
                Some(TEST_TOKEN),
                json!({"name": "hermes"}),
            )
            .await
            .json()["token"]
            .as_str()
            .unwrap()
            .to_string();
        (engine, state, dir, addr, token)
    }

    fn bearer(token: &str) -> Vec<(String, String)> {
        testutil::auth_headers(Some(token))
    }

    async fn poll(addr: SocketAddr, token: &str, buf: Option<&str>) -> (u16, Value) {
        let body = match buf {
            Some(b) => json!({"get_updates_buf": b}).to_string(),
            None => "{}".to_string(),
        };
        let resp = TestClient::new(addr)
            .send(
                axum::http::Method::POST,
                "/ilink/bot/getupdates",
                bearer(token),
                Some(Bytes::from(body)),
            )
            .await;
        (resp.status, resp.json())
    }

    #[tokio::test]
    async fn two_apps_have_independent_cursors() {
        let (engine, state, dir, addr, token1) = facade_app().await;
        let client = TestClient::new(addr);
        let token2 = client
            .post_json(
                "/api/v1/ilink/apps",
                Some(TEST_TOKEN),
                json!({"name": "openclaw"}),
            )
            .await
            .json()["token"]
            .as_str()
            .unwrap()
            .to_string();
        journal_append(&engine, "peer@im.wechat", "hello", 1001);

        // Both apps replay the same journal independently from seq 0.
        let (s1, v1) = poll(addr, &token1, None).await;
        let (s2, v2) = poll(addr, &token2, None).await;
        assert_eq!((s1, s2), (200, 200));
        assert_eq!(v1["ret"], 0);
        assert_eq!(v1["msgs"].as_array().unwrap().len(), 1);
        assert_eq!(v2["msgs"].as_array().unwrap().len(), 1);
        let buf1 = v1["get_updates_buf"].as_str().unwrap().to_string();
        let buf2 = v2["get_updates_buf"].as_str().unwrap().to_string();
        assert_ne!(buf1, buf2, "cursors are minted per app name");
        assert!(buf1.starts_with("wbj1.1."));
        // Each app's cursor file persists under apps/.
        assert!(state.apps.cursor_path("hermes").exists());
        assert!(state.apps.cursor_path("openclaw").exists());

        // Re-poll with the own cursor: empty, echoing the same buf.
        let (s3, v3) = poll(addr, &token1, Some(&buf1)).await;
        assert_eq!(s3, 200);
        assert_eq!(v3["msgs"].as_array().unwrap().len(), 0);
        assert_eq!(v3["get_updates_buf"].as_str().unwrap(), buf1);
        assert_eq!(v3["longpolling_timeout_ms"], 5000);
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn payloads_are_verbatim_raw_with_seq() {
        let (engine, _state, dir, addr, token) = facade_app().await;
        let m = testutil::test_message("peer@im.wechat", "hi", 1002);
        let mut raw = serde_json::to_value(&m).unwrap();
        raw["zz_facade_probe"] = json!(7); // unknown upstream field
        let seq = engine
            .journal
            .append(&m, &raw)
            .unwrap()
            .expect("fresh id")
            .seq;
        let (_s, v) = poll(addr, &token, None).await;
        let msgs = v["msgs"].as_array().unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0]["zz_facade_probe"], 7, "raw replayed verbatim");
        assert_eq!(msgs[0]["seq"], seq, "journal seq stamped at top level");
        assert_eq!(msgs[0]["message_id"], 1002);
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn unknown_and_tampered_bufs_replay_from_seq_zero() {
        let (engine, _state, dir, addr, token) = facade_app().await;
        journal_append(&engine, "peer@im.wechat", "one", 1003);
        journal_append(&engine, "peer@im.wechat", "two", 1004);
        // First poll consumes both and mints a cursor at seq 2.
        let (_s, v) = poll(addr, &token, None).await;
        let buf = v["get_updates_buf"].as_str().unwrap().to_string();
        let (_s, empty) = poll(addr, &token, Some(&buf)).await;
        assert_eq!(empty["msgs"].as_array().unwrap().len(), 0);
        // Tampered sig → unverifiable → seq 0 replay.
        let tampered = format!("{}0", &buf[..buf.len() - 1]);
        let (_s, replay) = poll(addr, &token, Some(&tampered)).await;
        assert_eq!(replay["msgs"].as_array().unwrap().len(), 2);
        // A legacy upstream buf (no wbj1 prefix) → the same fallback.
        let (_s, legacy) = poll(addr, &token, Some("eyJob2hrIjoxfQ==")).await;
        assert_eq!(legacy["msgs"].as_array().unwrap().len(), 2);
        // A validly-signed cursor for a DIFFERENT app name → also rejected.
        let foreign = mint_buf(TEST_TOKEN, "openclaw", 2);
        let (_s, f) = poll(addr, &token, Some(&foreign)).await;
        assert_eq!(f["msgs"].as_array().unwrap().len(), 2);
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn quiet_poll_holds_then_echoes_the_cursor() {
        let (engine, _state, dir, addr, token) = facade_app().await; // hold = 300 ms
        journal_append(&engine, "peer@im.wechat", "old", 1005);
        let (_s, v) = poll(addr, &token, None).await;
        let buf = v["get_updates_buf"].as_str().unwrap().to_string();
        let started = std::time::Instant::now();
        let (s, v2) = poll(addr, &token, Some(&buf)).await;
        let elapsed = started.elapsed();
        assert_eq!(s, 200);
        assert_eq!(v2["ret"], 0);
        assert_eq!(v2["msgs"].as_array().unwrap().len(), 0, "nothing grew");
        assert_eq!(v2["get_updates_buf"].as_str().unwrap(), buf, "echo");
        assert!(
            elapsed >= Duration::from_millis(250),
            "held for the bounded window, got {elapsed:?}"
        );
        assert!(elapsed < Duration::from_secs(5), "no runaway hold");
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn bot_echoes_never_replay() {
        let (engine, _state, dir, addr, token) = facade_app().await;
        // message_type 2 = own bot echo: journaled defensively, filtered out.
        let mut m = testutil::test_message("acct@im.wechat", "echo", 1006);
        m.message_type = Some(crate::ilink::types::message_type::BOT);
        let raw = serde_json::to_value(&m).unwrap();
        engine.journal.append(&m, &raw).unwrap().unwrap();
        let (_s, v) = poll(addr, &token, None).await;
        assert_eq!(v["msgs"].as_array().unwrap().len(), 0, "echo absent");
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn auth_accepts_app_and_main_tokens_only() {
        let (_engine, _state, dir, addr, token) = facade_app().await;
        // No token → 401 with the facade envelope.
        let (s, v) = poll(addr, "", None).await;
        assert_eq!(s, 401);
        assert_eq!(v["ret"], -1);
        // Wrong token → 401.
        let (s, v) = poll(addr, "nope", None).await;
        assert_eq!(s, 401);
        assert_eq!(v["ret"], -1);
        // The main API token is a valid facade caller.
        let (s, v) = poll(addr, TEST_TOKEN, None).await;
        assert_eq!(s, 200);
        assert_eq!(v["ret"], 0);
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn not_logged_in_answers_the_facade_envelope() {
        let (state, dir, _fake) = test_state("");
        state.facade_hold_ms.store(50, std::sync::atomic::Ordering::Relaxed);
        let addr = spawn_app(state.clone()).await;
        let (s, v) = poll(addr, TEST_TOKEN, None).await;
        assert_eq!(s, 503);
        assert_eq!(v["ret"], -1);
        assert_eq!(v["errmsg"], "not logged in");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn cursor_round_trip_and_rejections() {
        let token = "test-token-0123456789abcdef";
        let buf = mint_buf(token, "hermes", 9);
        assert!(buf.starts_with("wbj1.9."));
        assert_eq!(decode_buf(token, "hermes", Some(&buf)), Some(9));
        assert_eq!(decode_buf(token, "hermes", Some("")), None);
        assert_eq!(decode_buf(token, "hermes", None), None);
        assert_eq!(decode_buf(token, "other", Some(&buf)), None);
        assert_eq!(decode_buf(token, "hermes", Some("wbj1.9.00000000")), None);
        assert_eq!(decode_buf(token, "hermes", Some("legacy-buf")), None);
        assert_eq!(decode_buf(token, "hermes", Some("wbj1.x.00000000")), None);
    }
}
