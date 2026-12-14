//! iLink facade (§Phase 6, Tasks 6.2/6.3): the `/ilink/*` surface emulating
//! the upstream bot API (`ilinkai.weixin.qq.com`) against the bridge's
//! journaled session. Compatibility decision: the bridge OWNS the session —
//! the facade mints per-app credentials (§api::apps) and serves polling and
//! sends from the journal/engine, never proxying client sessions.
//!
//! Mounting mirrors `/mcp`: the router sits OUTSIDE the global CIDR layer
//! with its own auth middleware (header-only: `Authorization: Bearer` or
//! `X-Api-Token` = a facade app token or the main API token — `?token=` is
//! NOT accepted, keeping tokens out of proxy logs) and its own CIDR gate
//! inheriting the global allow-list. Facade
//! responses mirror the upstream wire shapes (`{ret, errmsg, …}`) so
//! reference clients (hermes adapter.py, openclaw api.ts, muse ilink.py, acp)
//! check `ret` and work unmodified.

use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{ConnectInfo, RawQuery, Request, State};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use hmac::{Hmac, Mac};
use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use serde_json::{json, Value};
use std::net::SocketAddr;

use crate::engine::delivery::DeliveryStage;
use crate::engine::outbound::{SendRequest, SendResponse};
use crate::engine::Engine;
use crate::net::headers::{build_get, build_with_body, IlinkHeaders, CHANNEL_VERSION};
use crate::store::journal::Journal;

use super::auth;
use super::SharedState;

/// Max msgs per getupdates response (§Task 6.2).
const FACADE_BATCH: usize = 50;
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

/// The account a facade caller is pinned to (§Phase 7): an app's mint-time
/// `account` binding wins; the main token may scope via the same
/// `X-Wechat-Account`/`?account_id=` extractor as `/api/v1`. None = the
/// default account (unbound app = every account only for `getupdates`
/// fan-out; sends still need one engine → default).
fn caller_account(
    state: &SharedState,
    caller: &Caller,
    scope: &super::accounts::AccountScope,
) -> Option<String> {
    if let Caller::App(name) = caller {
        return state
            .apps
            .list()
            .into_iter()
            .find(|a| &a.name == name)
            .and_then(|a| a.account);
    }
    scope.0.clone()
}

/// Engine resolution in the facade envelope: unknown account → 404, no
/// session → 503 (both `ret:-1` shaped).
fn facade_engine(
    state: &SharedState,
    account: Option<&str>,
) -> Result<std::sync::Arc<Engine>, Response> {
    state.engine_for(account).map_err(|e| {
        if e.starts_with("unknown account") {
            facade_err(StatusCode::NOT_FOUND, e)
        } else {
            facade_err(StatusCode::SERVICE_UNAVAILABLE, "not logged in")
        }
    })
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
    let caller = match auth::supplied_token_headers(&req) {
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
    scope: super::accounts::AccountScope,
    bytes: Bytes,
) -> Response {
    let bound = caller_account(&state, &caller, &scope);
    let engine = match facade_engine(&state, bound.as_deref()) {
        Ok(e) => e,
        Err(resp) => return resp,
    };
    let name = caller_name(&caller);
    let body = parse_body(&bytes);
    let sent_buf = body.get("get_updates_buf").and_then(Value::as_str);
    let mut from_seq = match decode_buf(&state.token, &name, sent_buf) {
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
    // Clamp a cursor stranded past the journal head (e.g. after a
    // whole-journal reset): unclamped, every message until the old seq is
    // silently skipped — the client would see nothing forever.
    let head = engine.journal.next_seq().saturating_sub(1);
    if from_seq > head {
        log::warn!(
            "facade: caller '{name}' cursor seq {from_seq} is ahead of the \
             journal head ({head}); clamping to the head"
        );
        from_seq = head;
    }

    let (mut msgs, mut new_seq) = facade_msgs(&engine.journal, from_seq);
    if msgs.is_empty() {
        let (held, held_seq) = hold_for_growth(&state, &engine, from_seq, bound.as_deref()).await;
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
        // The ACTUAL hold budget (the same atomic the hold reads): clients
        // (hermes) adopt it as their abort timeout — a const here would
        // abort mid-hold polls early and degrade quiet polls to backoff.
        "longpolling_timeout_ms": state
            .facade_hold_ms
            .load(std::sync::atomic::Ordering::Relaxed),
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
    account: Option<&str>,
) -> (Vec<Value>, u64) {
    let deadline = tokio::time::Instant::now()
        + Duration::from_millis(state.facade_hold_ms.load(std::sync::atomic::Ordering::Relaxed));
    let mut events = engine.subscribe();
    let mut shutdown = state.poll_ctl_subscribe_for(account);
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
        .route("/ilink/bot/sendmessage", post(sendmessage))
        .route("/ilink/bot/getconfig", post(getconfig))
        .route("/ilink/bot/sendtyping", post(sendtyping))
        .route("/ilink/bot/getuploadurl", post(getuploadurl))
        // openclaw paths (§iLink reference) + the plan's /ilink/msg/ alias.
        .route("/ilink/bot/msg/notifystart", post(notify_noop))
        .route("/ilink/bot/msg/notifystop", post(notify_noop))
        .route("/ilink/msg/notifystart", post(notify_noop))
        .route("/ilink/msg/notifystop", post(notify_noop))
        .route("/ilink/bot/get_bot_qrcode", get(qr_code).post(qr_code))
        .route(
            "/ilink/bot/get_qrcode_status",
            get(qr_status).post(qr_status),
        )
        .fallback(|| async { facade_err(StatusCode::NOT_FOUND, "not found") })
        .method_not_allowed_fallback(|| async {
            facade_err(StatusCode::METHOD_NOT_ALLOWED, "method not allowed")
        })
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            auth_layer,
        ))
        .with_state(state)
}

// ── sendmessage (§Task 6.3) ──────────────────────────────────────────────

/// Map an engine send outcome onto the upstream wire shape. `message_id` is
/// a STRING (§sendmessage wire); a buffered send answers `ret:0` with
/// `errmsg:"buffered"` and NO message_id — the documented contract: facade
/// clients treat a missing message_id as retryable.
fn map_send(resp: &SendResponse) -> Value {
    let sent = |id: u64| json!({"message_id": id.to_string(), "ret": 0, "errmsg": ""});
    match resp {
        SendResponse::Direct { message_id, .. } => sent(*message_id),
        SendResponse::Buffered { .. } => json!({"ret": 0, "errmsg": "buffered"}),
        SendResponse::AcceptedUnconfirmed => json!({"ret": 0, "errmsg": "unconfirmed"}),
        // Deterministic refusals map to ret:-1 (hermes-class clients treat
        // -2 as rate-limit and burn 4 backoff retries); -2 stays reserved
        // for genuinely throttle-shaped outcomes.
        SendResponse::Refused { blocked_reason } => json!({
            "ret": -1,
            "errmsg": format!(
                "refused ({})",
                super::send::blocked_reason_code(blocked_reason)
            ),
        }),
        SendResponse::Failed { error } => json!({"ret": -1, "errmsg": error}),
        SendResponse::IdempotencyConflict => json!({
            "ret": -1,
            "errmsg": "client_id was already used with a different payload",
        }),
        SendResponse::Replayed { stage, buffered } => match stage {
            DeliveryStage::Direct { message_id }
            | DeliveryStage::Confirmed { message_id }
            | DeliveryStage::Pulled { message_id } => sent(*message_id),
            DeliveryStage::Buffered { .. } => {
                let _ = buffered;
                json!({"ret": 0, "errmsg": "buffered"})
            }
            DeliveryStage::AcceptedUnconfirmed | DeliveryStage::Uncertain => {
                json!({"ret": 0, "errmsg": "unconfirmed"})
            }
            DeliveryStage::Discarded => json!({
                "ret": -1,
                "errmsg": "request was previously refused or discarded",
            }),
            DeliveryStage::Failed { error } => json!({"ret": -1, "errmsg": error}),
        },
    }
}

/// POST /ilink/bot/sendmessage — accept the upstream envelope verbatim,
/// translate to the engine outbound path (10-limit buffering, client_id as
/// the engine idempotency key, per-contact single-flight, context_token
/// substituted from contacts). `message_type`/`message_state` are
/// normalized upstream-side; only text items are supported (media clients
/// send via the canonical `POST /api/v1/send/{image|video|file}` —
/// getuploadurl fails fast, see docs/facade.md).
pub async fn sendmessage(
    State(state): State<SharedState>,
    Extension(caller): Extension<Caller>,
    scope: super::accounts::AccountScope,
    bytes: Bytes,
) -> Response {
    let body = parse_body(&bytes);
    // Send routing (§Phase 7): explicit body `account` wins, then the
    // app's mint-time binding / main-token scope, then the default.
    let account = body
        .get("account")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| caller_account(&state, &caller, &scope));
    let engine = match facade_engine(&state, account.as_deref()) {
        Ok(e) => e,
        Err(resp) => return resp,
    };
    let msg = body.get("msg").unwrap_or(&Value::Null);
    let to = msg
        .get("to_user_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if to.is_empty() {
        return (StatusCode::OK, Json(json!({"ret": -1, "errmsg": "missing to_user_id"})))
            .into_response();
    }
    let mut texts: Vec<&str> = Vec::new();
    let mut media_items = 0usize;
    for item in msg
        .get("item_list")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if item.get("type").and_then(Value::as_i64)
            == Some(crate::ilink::types::item_type::TEXT)
        {
            if let Some(text) = item
                .pointer("/text_item/text")
                .and_then(Value::as_str)
                .filter(|t| !t.is_empty())
            {
                texts.push(text);
            }
        } else {
            media_items += 1;
        }
    }
    if media_items > 0 {
        return (StatusCode::OK, Json(json!({
            "ret": -1,
            "errmsg": "media items are not supported on the facade send path; \
                       send via the canonical POST /api/v1/send/{image|video|file}",
        })))
        .into_response();
    }
    if texts.is_empty() {
        return (
            StatusCode::OK,
            Json(json!({"ret": -1, "errmsg": "empty item_list (no text_item)"})),
        )
            .into_response();
    }
    let text = texts.join("\n");
    let client_id = msg
        .get("client_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|c| !c.is_empty());
    let resp = engine
        .send_text(SendRequest {
            to_query: &to,
            text: &text,
            source: "facade",
            request_id: client_id,
            allow_buffer: true,
        })
        .await;
    (StatusCode::OK, Json(map_send(&resp))).into_response()
}

// ── Upstream passthroughs (§Task 6.3) ────────────────────────────────────

/// Forward a client body verbatim to an upstream path over the session
/// transport, answering the upstream JSON verbatim (clients compare `ret`).
/// Session-absent → 503; transport failure → 502, both in the facade
/// envelope.
async fn forward_json(
    state: &SharedState,
    path: &str,
    body: Value,
    timeout: Duration,
    account: Option<&str>,
) -> Response {
    let engine = match facade_engine(state, account) {
        Ok(e) => e,
        Err(resp) => return resp,
    };
    let req = build_with_body(&engine.headers, path, None, &body);
    match crate::ilink::send(&*state.transport, req, timeout).await {
        Ok(resp) => {
            let value: Value = serde_json::from_slice(&resp.body).unwrap_or_else(|_| {
                json!({"ret": -1, "errmsg": "upstream returned a non-JSON body"})
            });
            (StatusCode::OK, Json(value)).into_response()
        }
        Err(e) => facade_err(StatusCode::BAD_GATEWAY, e),
    }
}

/// POST /ilink/bot/getconfig — typing ticket fetch (per bot session; the
/// bridge's session is the bot session).
pub async fn getconfig(
    State(state): State<SharedState>,
    Extension(caller): Extension<Caller>,
    scope: super::accounts::AccountScope,
    bytes: Bytes,
) -> Response {
    let account = caller_account(&state, &caller, &scope);
    forward_json(
        &state,
        "/ilink/bot/getconfig",
        parse_body(&bytes),
        crate::ilink::typing::TYPING_TIMEOUT,
        account.as_deref(),
    )
    .await
}

/// POST /ilink/bot/sendtyping — typing status with the client's ticket.
pub async fn sendtyping(
    State(state): State<SharedState>,
    Extension(caller): Extension<Caller>,
    scope: super::accounts::AccountScope,
    bytes: Bytes,
) -> Response {
    let account = caller_account(&state, &caller, &scope);
    forward_json(
        &state,
        "/ilink/bot/sendtyping",
        parse_body(&bytes),
        crate::ilink::typing::TYPING_TIMEOUT,
        account.as_deref(),
    )
    .await
}

/// POST /ilink/bot/getuploadurl — fail fast: a verbatim passthrough would
/// have clients upload ciphertext to the CDN only to be refused at
/// sendmessage (the facade send path is text-only). Media goes through the
/// canonical `POST /api/v1/send/{image|video|file}` with plaintext bytes
/// (§docs/facade.md §4). QR passthroughs stay untouched.
pub async fn getuploadurl() -> Response {
    (StatusCode::OK, Json(json!({
        "ret": -1,
        "errmsg": "media not supported via facade; \
                   upload+send via POST /api/v1/send/{image|video|file}",
    })))
    .into_response()
}

// ── Notify + QR (§Task 6.3) ──────────────────────────────────────────────

/// POST /ilink/msg/notifystart|notifystop (and the /ilink/bot/msg/ alias) —
/// openclaw-only lifecycle pings with no upstream counterpart: `{ret:0}`.
pub async fn notify_noop() -> Response {
    (StatusCode::OK, Json(json!({"ret": 0, "errmsg": ""}))).into_response()
}

/// The QR gate: while ANY identity is logged in, the QR endpoints answer
/// 409 — clients must use `POST /api/v1/ilink/apps` instead of logging in.
fn qr_gate(state: &SharedState) -> Result<(), Response> {
    if !super::lock_or_recover(&state.accounts).is_empty() {
        return Err((
            StatusCode::CONFLICT,
            Json(json!({
                "ret": -1,
                "errmsg": "already logged in via bridge; use POST /api/v1/ilink/apps",
            })),
        )
            .into_response());
    }
    Ok(())
}

/// One `key=value` pair from a raw query string (find_map scan; percent-
/// decoded, trimmed, empty → None). Same shape as the auth query helper.
fn query_param(query: &str, key: &str) -> Option<String> {
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        if k != key {
            return None;
        }
        let decoded = percent_encoding::percent_decode_str(v).decode_utf8().ok()?;
        let trimmed = decoded.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    })
}

/// GET/POST /ilink/bot/get_bot_qrcode — 409 when logged in; otherwise a
/// rare-path verbatim proxy of the real upstream endpoint (pre-login, no
/// bearer, `bot_type=3` hermes/muse style; openclaw's bind-to-other-owner
/// POST body has no counterpart here).
pub async fn qr_code(
    State(state): State<SharedState>,
    Extension(_caller): Extension<Caller>,
    RawQuery(query): RawQuery,
    _bytes: Bytes,
) -> Response {
    if let Err(resp) = qr_gate(&state) {
        return resp;
    }
    let pass_query = query
        .as_deref()
        .filter(|q| !q.trim().is_empty())
        .unwrap_or("bot_type=3")
        .to_string();
    let headers = IlinkHeaders {
        base_url: state.cfg.ilink_base_url.clone(),
        token: None,
        channel_version: CHANNEL_VERSION.into(),
    };
    let req = build_get(&headers, "/ilink/bot/get_bot_qrcode", Some(&pass_query));
    match crate::ilink::send(&*state.transport, req, crate::ilink::login::QR_POLL_TIMEOUT).await {
        Ok(resp) => {
            let value: Value = serde_json::from_slice(&resp.body).unwrap_or_else(|_| {
                json!({"ret": -1, "errmsg": "upstream returned a non-JSON body"})
            });
            (StatusCode::OK, Json(value)).into_response()
        }
        Err(e) => facade_err(StatusCode::BAD_GATEWAY, e),
    }
}

/// GET/POST /ilink/bot/get_qrcode_status — 409 when logged in; otherwise
/// proxy the poll (35 s long poll upstream; a transport timeout answers 504
/// — clients already treat unrecognized responses as "keep waiting").
pub async fn qr_status(
    State(state): State<SharedState>,
    Extension(_caller): Extension<Caller>,
    RawQuery(query): RawQuery,
    _bytes: Bytes,
) -> Response {
    if let Err(resp) = qr_gate(&state) {
        return resp;
    }
    let raw = query.as_deref().unwrap_or("");
    let Some(qrcode) = query_param(raw, "qrcode") else {
        return facade_err(StatusCode::BAD_REQUEST, "qrcode required");
    };
    const QR_QUERY_SET: &AsciiSet = NON_ALPHANUMERIC;
    let mut pass_query = format!("qrcode={}", utf8_percent_encode(&qrcode, QR_QUERY_SET));
    if let Some(pin) = query_param(raw, "verify_code") {
        pass_query.push_str(&format!(
            "&verify_code={}",
            utf8_percent_encode(&pin, QR_QUERY_SET)
        ));
    }
    let headers = IlinkHeaders {
        base_url: state.cfg.ilink_base_url.clone(),
        token: None,
        channel_version: CHANNEL_VERSION.into(),
    };
    let req = build_get(&headers, "/ilink/bot/get_qrcode_status", Some(&pass_query));
    match crate::ilink::send(&*state.transport, req, crate::ilink::login::QR_POLL_TIMEOUT).await {
        Ok(resp) => {
            let value: Value = serde_json::from_slice(&resp.body).unwrap_or_else(|_| {
                json!({"ret": -1, "errmsg": "upstream returned a non-JSON body"})
            });
            (StatusCode::OK, Json(value)).into_response()
        }
        Err(crate::ilink::errors::IlinkError::Timeout) => {
            facade_err(StatusCode::GATEWAY_TIMEOUT, "upstream long poll timed out")
        }
        Err(e) => facade_err(StatusCode::BAD_GATEWAY, e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::testutil::{
        self, build_engine, journal_append, set_engine, spawn_app, test_state, TestClient,
        TEST_TOKEN,
    };

    /// State with an engine installed, a short facade hold and one app
    /// ("hermes") registered. Returns the pieces tests touch.
    #[allow(clippy::type_complexity)]
    async fn facade_app() -> (
        std::sync::Arc<crate::engine::Engine>,
        SharedState,
        std::path::PathBuf,
        SocketAddr,
        String, // app token
        std::sync::Arc<crate::ilink::testutil::FakeTransport>,
    ) {
        let (state, dir, fake) = test_state("");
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
        (engine, state, dir, addr, token, fake)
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

    /// POST a facade path with the app token and a JSON body.
    async fn post_facade(
        addr: SocketAddr,
        token: &str,
        path: &str,
        body: Value,
    ) -> (u16, Value) {
        let resp = TestClient::new(addr)
            .send(
                axum::http::Method::POST,
                path,
                bearer(token),
                Some(Bytes::from(body.to_string())),
            )
            .await;
        (resp.status, resp.json())
    }

    /// GET a facade path with the app token (query string appended).
    async fn get_facade(addr: SocketAddr, token: &str, path: &str) -> (u16, Value) {
        let resp = TestClient::new(addr)
            .send(axum::http::Method::GET, path, bearer(token), None)
            .await;
        (resp.status, resp.json())
    }

    /// The §sendmessage upstream envelope hermes/openclaw/muse put on the wire.
    fn send_envelope(to: &str, text: &str, client_id: &str, context_token: Option<&str>) -> Value {
        let mut msg = json!({
            "from_user_id": "",
            "to_user_id": to,
            "client_id": client_id,
            "message_type": 2,
            "message_state": 2,
            "item_list": [{"type": 1, "text_item": {"text": text}}],
        });
        if let Some(ctx) = context_token {
            msg["context_token"] = json!(ctx);
        }
        json!({"msg": msg, "base_info": {"channel_version": "2.2.0"}})
    }

    #[tokio::test]
    async fn two_apps_have_independent_cursors() {
        let (engine, state, dir, addr, token1, _fake) = facade_app().await;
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
        // The field echoes the ACTUAL hold budget (facade_app sets 300 ms),
        // not a const — hermes adopts it as its abort timeout.
        assert_eq!(v3["longpolling_timeout_ms"], 300);
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn payloads_are_verbatim_raw_with_seq() {
        let (engine, _state, dir, addr, token, _fake) = facade_app().await;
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

    /// §golden wire: a realistic upstream WeixinMessage raw (openclaw
    /// types.ts `WeixinMessage`; api.test.ts:205-208 lossless u64
    /// message_id) must survive getupdates for an app verbatim — EVERY
    /// upstream key intact, only `seq` stamped on top, and the cursor in
    /// `wbj1.<seq>.<8 hex>` form.
    #[tokio::test]
    async fn facade_getupdates_golden_preserves_upstream_keys() {
        let (engine, _state, dir, addr, token, _fake) = facade_app().await;
        let m = testutil::test_message("peer@im.wechat", "hello", u64::MAX);
        let golden = json!({
            "message_id": 18446744073709551615u64,
            "from_user_id": "peer@im.wechat",
            "to_user_id": "acct@im.wechat",
            "client_id": "",
            "create_time_ms": 1737000000000u64,
            "update_time_ms": 1737000000000u64,
            "delete_time_ms": 0,
            "session_id": "SID123",
            "group_id": "",
            "message_type": 1,
            "message_state": 2,
            "item_list": [{
                "type": 1,
                "create_time_ms": 1737000000000u64,
                "update_time_ms": 1737000000000u64,
                "is_completed": true,
                "msg_id": "7225000000000000001",
                "text_item": {"text": "hello"},
            }],
            "context_token": "CTX",
            "run_id": "",
        });
        let seq = engine
            .journal
            .append(&m, &golden)
            .unwrap()
            .expect("fresh id")
            .seq;
        let (s, v) = poll(addr, &token, None).await;
        assert_eq!(s, 200);
        let msgs = v["msgs"].as_array().unwrap();
        assert_eq!(msgs.len(), 1);
        let got = &msgs[0];
        // Every upstream key survives verbatim (big u64 ids included —
        // JSON numbers, never stringified or truncated).
        for (k, expected) in golden.as_object().unwrap() {
            assert_eq!(got.get(k), Some(expected), "key {k} must survive verbatim");
        }
        assert_eq!(got["seq"], seq, "journal seq stamped at top level");
        // Cursor string format: wbj1.<seq>.<8 hex>.
        let buf = v["get_updates_buf"].as_str().unwrap();
        let (cur_seq, sig) = buf
            .strip_prefix("wbj1.")
            .expect("wbj1 prefix")
            .split_once('.')
            .expect("seq.sig split");
        assert_eq!(cur_seq, seq.to_string());
        assert_eq!(sig.len(), 8, "8-hex sig, got {sig}");
        assert!(sig.chars().all(|c| c.is_ascii_hexdigit()), "sig {sig}");
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn unknown_and_tampered_bufs_replay_from_seq_zero() {
        let (engine, _state, dir, addr, token, _fake) = facade_app().await;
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

    /// A cursor stranded past the journal head (what a whole-journal reset
    /// leaves behind) must clamp to the head — unclamped it would silently
    /// skip every message until the old seq number came back around.
    #[tokio::test]
    async fn cursor_ahead_of_the_journal_head_is_clamped() {
        let (engine, _state, dir, addr, token, _fake) = facade_app().await;
        let seq1 = journal_append(&engine, "peer@im.wechat", "one", 1100);
        assert_eq!(seq1, 1);
        let stranded = mint_buf(TEST_TOKEN, "hermes", 9999);
        let (s, v) = poll(addr, &token, Some(&stranded)).await;
        assert_eq!(s, 200);
        assert_eq!(v["msgs"].as_array().unwrap().len(), 0, "nothing past the head");
        let buf = v["get_updates_buf"].as_str().unwrap().to_string();
        assert!(buf.starts_with("wbj1.1."), "cursor clamped to the head: {buf}");
        // The next message is delivered — no silent skip.
        let seq2 = journal_append(&engine, "peer@im.wechat", "two", 1101);
        assert_eq!(seq2, 2);
        let (_s, v2) = poll(addr, &token, Some(&buf)).await;
        let msgs = v2["msgs"].as_array().unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0]["message_id"], 1101);
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn quiet_poll_holds_then_echoes_the_cursor() {
        let (engine, _state, dir, addr, token, _fake) = facade_app().await; // hold = 300 ms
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
        let (engine, _state, dir, addr, token, _fake) = facade_app().await;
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
        let (_engine, _state, dir, addr, _token, _fake) = facade_app().await;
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
        // Header-only gate: `?token=` is NOT accepted on the facade (it
        // would leak app tokens into proxy logs; /api/v1 keeps query
        // parity). Even a VALID token in the query answers 401.
        let client = TestClient::new(addr);
        let resp = client
            .send(
                axum::http::Method::POST,
                &format!("/ilink/bot/getupdates?token={TEST_TOKEN}"),
                Vec::new(),
                Some(Bytes::from("{}")),
            )
            .await;
        assert_eq!(resp.status, 401);
        let vq = resp.json();
        assert_eq!(vq["ret"], -1);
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

    #[tokio::test]
    async fn app_account_binding_scopes_getupdates() {
        // §Phase 7: an app minted with {"account": …} polls only that
        // identity's journal; the main token defaults to the default
        // account; unknown-account mints are rejected 404.
        let (state, dir, _fake) = test_state("");
        let e1 = build_engine(&state, "acct-1");
        let e2 = build_engine(&state, "acct-2");
        set_engine(&state, e1.clone());
        set_engine(&state, e2.clone());
        state.facade_hold_ms.store(50, std::sync::atomic::Ordering::Relaxed);
        let addr = spawn_app(state.clone()).await;
        let client = TestClient::new(addr);
        let r = client
            .post_json(
                "/api/v1/ilink/apps",
                Some(TEST_TOKEN),
                json!({"name": "hermes", "account": "acct-1"}),
            )
            .await;
        assert_eq!(r.status, 200);
        let app_token = r.json()["token"].as_str().unwrap().to_string();
        let r = client
            .post_json(
                "/api/v1/ilink/apps",
                Some(TEST_TOKEN),
                json!({"name": "nope-app", "account": "nope"}),
            )
            .await;
        assert_eq!(r.status, 404, "unknown account binding rejected");

        journal_append(&e1, "user-a", "from-acct-1", 1);
        journal_append(&e2, "user-b", "from-acct-2", 2);

        // The bound app sees acct-1's entry only (journal seqs are
        // per-account, so distinguish by the sender).
        let (s, v) = poll(addr, &app_token, None).await;
        assert_eq!(s, 200);
        let msgs = v["msgs"].as_array().cloned().unwrap_or_default();
        assert_eq!(msgs.len(), 1, "bound app sees only its account: {v}");
        assert_eq!(msgs[0]["from_user_id"], "user-a");

        // The main token (no scope) → default account (acct-1) — same entry.
        let (s, v) = poll(addr, TEST_TOKEN, None).await;
        assert_eq!(s, 200);
        let msgs = v["msgs"].as_array().cloned().unwrap_or_default();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0]["from_user_id"], "user-a");

        // Main token scoped by header → acct-2's journal.
        let scoped: Vec<(String, String)> = bearer(TEST_TOKEN)
            .into_iter()
            .chain([("x-wechat-account".into(), "acct-2".into())])
            .collect();
        let resp = client
            .send(axum::http::Method::POST, "/ilink/bot/getupdates", scoped, Some(Bytes::from("{}")))
            .await;
        assert_eq!(resp.status, 200);
        let v = resp.json();
        let msgs = v["msgs"].as_array().cloned().unwrap_or_default();
        assert_eq!(msgs.len(), 1, "header scope picks acct-2: {v}");
        assert_eq!(msgs[0]["from_user_id"], "user-b");

        // Scoped to an unknown account → 404 in the facade envelope.
        let scoped: Vec<(String, String)> = bearer(TEST_TOKEN)
            .into_iter()
            .chain([("x-wechat-account".into(), "nope".into())])
            .collect();
        let resp = client
            .send(axum::http::Method::POST, "/ilink/bot/getupdates", scoped, Some(Bytes::from("{}")))
            .await;
        assert_eq!(resp.status, 404);
        assert_eq!(resp.json()["ret"], -1);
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

    #[tokio::test]
    async fn sendmessage_translates_envelope_through_the_engine() {
        let (engine, _state, dir, addr, token, fake) = facade_app().await;
        // A known contact with a fresh context token (learned inbound).
        engine
            .contacts
            .on_inbound("peer@im.wechat", Some("Peer"), None, Some("CTX1"))
            .unwrap();
        fake.push_ok(&json!({"message_id": 4242, "ret": 0}));
        let (s, v) = post_facade(
            addr,
            &token,
            "/ilink/bot/sendmessage",
            // Client omits context_token entirely (§wire: never null).
            send_envelope("peer@im.wechat", "hello", "cid-77", None),
        )
        .await;
        assert_eq!(s, 200, "{v}");
        assert_eq!(v["ret"], 0);
        assert_eq!(v["errmsg"], "");
        assert_eq!(v["message_id"], "4242", "message_id is a STRING on the wire");
        // The upstream envelope: contact context_token substituted, target
        // preserved, sent through the engine's sendmessage path.
        let req = fake.last_request();
        assert!(req.url.ends_with("/ilink/bot/sendmessage"), "{}", req.url);
        let body = req.body_json();
        assert_eq!(body["msg"]["to_user_id"], "peer@im.wechat");
        assert_eq!(body["msg"]["context_token"], "CTX1", "substituted from contacts");
        assert_eq!(body["msg"]["message_type"], 2, "normalized to BOT");
        assert_eq!(body["msg"]["item_list"][0]["text_item"]["text"], "hello");
        let sends_after_first = fake.request_count();

        // client_id passthrough = engine idempotency: the SAME envelope is a
        // replay — same wire answer, no second upstream call.
        let (s2, v2) = post_facade(
            addr,
            &token,
            "/ilink/bot/sendmessage",
            send_envelope("peer@im.wechat", "hello", "cid-77", None),
        )
        .await;
        assert_eq!(s2, 200);
        assert_eq!(v2, v, "replay returns the original outcome");
        assert_eq!(fake.request_count(), sends_after_first, "no re-send");

        // A fresh client_id sends again.
        fake.push_ok(&json!({"message_id": 4243, "ret": 0}));
        let (_s, v3) = post_facade(
            addr,
            &token,
            "/ilink/bot/sendmessage",
            send_envelope("peer@im.wechat", "again", "cid-78", Some("CTX1")),
        )
        .await;
        assert_eq!(v3["message_id"], "4243");
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn buffered_send_answers_without_message_id() {
        let (engine, _state, dir, addr, token, _fake) = facade_app().await;
        engine
            .contacts
            .on_inbound("peer@im.wechat", Some("Peer"), None, Some("CTX1"))
            .unwrap();
        // Burn the 10-message quota: the next send must buffer, not send.
        use crate::store::contacts::DeliveryStatus;
        engine
            .contacts
            .record_sends("peer@im.wechat", DeliveryStatus::Normal, 10)
            .unwrap();
        let (s, v) = post_facade(
            addr,
            &token,
            "/ilink/bot/sendmessage",
            send_envelope("peer@im.wechat", "queued", "cid-90", None),
        )
        .await;
        assert_eq!(s, 200);
        assert_eq!(v["ret"], 0);
        assert_eq!(v["errmsg"], "buffered");
        assert!(v.get("message_id").is_none(), "no message_id when buffered: {v}");
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn sendmessage_rejects_bad_targets_and_media_items() {
        let (_engine, _state, dir, addr, token, _fake) = facade_app().await;
        // Unknown contact → engine Failed → deterministic refusal (ret -1;
        // -2 is reserved for throttle-shaped outcomes).
        let (s, v) = post_facade(
            addr,
            &token,
            "/ilink/bot/sendmessage",
            send_envelope("stranger@im.wechat", "hi", "cid-1", None),
        )
        .await;
        assert_eq!(s, 200);
        assert_eq!(v["ret"], -1);
        // Media item → documented refusal.
        let mut env = send_envelope("peer@im.wechat", "hi", "cid-2", None);
        env["msg"]["item_list"][0] = json!({"type": 2, "image_item": {"mid_size": 10}});
        let (_s, v2) = post_facade(addr, &token, "/ilink/bot/sendmessage", env).await;
        assert_eq!(v2["ret"], -1);
        assert!(v2["errmsg"].as_str().unwrap().contains("media"));
        // Missing to_user_id → ret -1.
        let mut env3 = send_envelope("", "hi", "cid-3", None);
        env3["msg"]["to_user_id"] = json!("");
        let (_s, v3) = post_facade(addr, &token, "/ilink/bot/sendmessage", env3).await;
        assert_eq!(v3["ret"], -1);
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn typing_passes_through_and_getuploadurl_fails_fast() {
        let (_engine, _state, dir, addr, token, fake) = facade_app().await;
        // sendtyping: forwarded verbatim; upstream answer passed back.
        fake.push_ok(&json!({"ret": 0, "errmsg": ""}));
        let typing_req = json!({
            "ilink_user_id": "peer@im.wechat",
            "typing_ticket": "TICKET=",
            "status": 1,
            "base_info": {"channel_version": "2.2.0"},
        });
        let (s, v) = post_facade(addr, &token, "/ilink/bot/sendtyping", typing_req.clone()).await;
        assert_eq!(s, 200);
        assert_eq!(v["ret"], 0);
        let req = fake.last_request();
        assert!(req.url.ends_with("/ilink/bot/sendtyping"), "{}", req.url);
        assert_eq!(req.body_json(), typing_req, "body forwarded verbatim");

        // getuploadurl: fail fast, NO upstream call — a passthrough would
        // have clients upload ciphertext to the CDN only to be refused at
        // sendmessage. Media goes through POST /api/v1/send/{image|video|file}.
        let before = fake.request_count();
        let upload_req = json!({
            "filekey": "0123456789abcdef0123456789abcdef",
            "media_type": 1,
            "to_user_id": "peer@im.wechat",
            "rawsize": 10, "rawfilemd5": "abc", "filesize": 16,
            "no_need_thumb": true,
            "aeskey": "0123456789abcdef0123456789abcdef",
            "base_info": {"channel_version": "2.2.0"},
        });
        let (s, v) = post_facade(addr, &token, "/ilink/bot/getuploadurl", upload_req).await;
        assert_eq!(s, 200);
        assert_eq!(v["ret"], -1);
        assert_eq!(
            v["errmsg"],
            "media not supported via facade; upload+send via POST /api/v1/send/{image|video|file}"
        );
        assert_eq!(fake.request_count(), before, "no upstream call");
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn notify_endpoints_are_noops() {
        let (_engine, _state, dir, addr, token, fake) = facade_app().await;
        let before = fake.request_count();
        for path in [
            "/ilink/bot/msg/notifystart",
            "/ilink/bot/msg/notifystop",
            "/ilink/msg/notifystart",
            "/ilink/msg/notifystop",
        ] {
            let (s, v) = post_facade(addr, &token, path, json!({"base_info": {}})).await;
            assert_eq!(s, 200, "{path}");
            assert_eq!(v["ret"], 0, "{path}");
        }
        assert_eq!(fake.request_count(), before, "no upstream calls");
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn qr_endpoints_conflict_while_logged_in() {
        let (_engine, _state, dir, addr, token, fake) = facade_app().await;
        for path in ["/ilink/bot/get_bot_qrcode", "/ilink/bot/get_qrcode_status"] {
            let (s, v) = get_facade(addr, &token, path).await;
            assert_eq!(s, 409, "{path}");
            assert_eq!(v["ret"], -1);
            assert_eq!(
                v["errmsg"],
                "already logged in via bridge; use POST /api/v1/ilink/apps"
            );
            // POST answers the same (openclaw style).
            let (s2, v2) = post_facade(addr, &token, path, json!({"local_token_list": []})).await;
            assert_eq!(s2, 409, "{path}");
            assert_eq!(v2["ret"], -1);
        }
        assert_eq!(fake.request_count(), 0, "no upstream calls while logged in");
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn qr_endpoints_proxy_when_not_logged_in() {
        let (state, dir, fake) = test_state("");
        state.facade_hold_ms.store(50, std::sync::atomic::Ordering::Relaxed);
        let addr = spawn_app(state.clone()).await;
        fake.push_ok(&json!({
            "ret": 0,
            "qrcode": "qid-1",
            "qrcode_img_content": "https://liteapp.weixin.qq.com/q/qid-1",
        }));
        let (s, v) = get_facade(addr, TEST_TOKEN, "/ilink/bot/get_bot_qrcode?bot_type=3").await;
        assert_eq!(s, 200);
        assert_eq!(v["qrcode"], "qid-1", "upstream body verbatim");
        let req = fake.last_request();
        assert!(req.url.contains("bot_type=3"), "{}", req.url);
        assert!(req.header("authorization").is_none(), "pre-login: no bearer");

        // Missing qrcode on status → 400 envelope.
        let (s2, v2) = get_facade(addr, TEST_TOKEN, "/ilink/bot/get_qrcode_status").await;
        assert_eq!(s2, 400);
        assert_eq!(v2["errmsg"], "qrcode required");
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn send_without_session_answers_the_facade_envelope() {
        let (state, dir, _fake) = test_state("");
        let addr = spawn_app(state.clone()).await;
        let (s, v) = post_facade(
            addr,
            TEST_TOKEN,
            "/ilink/bot/sendmessage",
            send_envelope("peer@im.wechat", "hi", "cid-1", None),
        )
        .await;
        assert_eq!(s, 503);
        assert_eq!(v["ret"], -1);
        assert_eq!(v["errmsg"], "not logged in");
        std::fs::remove_dir_all(dir).ok();
    }
}
