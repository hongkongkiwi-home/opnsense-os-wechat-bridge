//! yuuouu WeChat-Bridge compatible routes (§Task 4.1): the `/api/*` surface
//! existing yuuouu integrations already speak, mapped THINLY onto the
//! canonical engine paths. Source of truth:
//! `reference/yuuouu/app/webapp/api_handlers.py` + `docs/api-reference.md`.
//!
//! Security posture: every compat route sits behind the global CIDR layer
//! AND the API token — exactly one exception, `GET /api/status`, which is
//! unauthenticated in yuuouu (`handle_status` never calls
//! `_check_api_token`). `/api/events` keeps the token (yuuouu checks it in
//! `handle_events`). Deltas are documented in README.md.

use std::convert::Infallible;
use base64::Engine as _;

use axum::extract::{Query, Request, State};
use axum::http::{header, StatusCode};
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Json;
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::engine::outbound::SendRequest;
use crate::ilink::media::MediaKind;
use crate::store::contacts::DeliveryStatus;

use super::auth;
use super::qr;
use super::send::{
    json_body, map_send_response, multipart_body, send_media_core, send_result_json, MediaPayload,
    B64_BODY_MAX_BYTES, FILE_MAX_BYTES, VIDEO_MAX_BYTES, VOICE_MAX_BYTES,
};
use super::{err_resp, SharedState};

/// yuuouu keeps this exact string for a contact that never messaged the bot
/// (integrations match on `ok`/`error` presence, but the text is preserved
/// for parity — §Task 4.1).
pub(crate) fn contact_not_found(query: &str) -> String {
    format!("找不到联系人「{query}」。对方需先给你发过消息才会出现在联系人列表中")
}

/// The one query-param bag every compat endpoint reads from. Unknown
/// parameters are ignored; `bot_id` / `markdown_mode` / `play_length` /
/// `all` are accepted and no-op (single-account build; markdown render
/// modes are a Phase 8 concern; media durations are computed upstream).
#[derive(Deserialize, Default)]
#[allow(dead_code)] // tolerated-but-unread params are the compat surface
pub struct CompatQuery {
    pub to: Option<String>,
    pub text: Option<String>,
    pub content: Option<String>,
    pub title: Option<String>,
    pub markdown: Option<String>,
    pub markdown_mode: Option<String>,
    pub request_id: Option<String>,
    pub allow_buffer: Option<String>,
    /// `/api/contacts?all=1`: multi-account aggregation upstream — the same
    /// payload on this single-account build.
    pub all: Option<String>,
    pub login_id: Option<String>,
    pub verify_code: Option<String>,
    pub file_name: Option<String>,
    pub filename: Option<String>,
    pub play_length: Option<String>,
    /// `/api/send_voice` playtime (yuuouu accepts `playtime_ms`|`playtime`).
    pub playtime_ms: Option<String>,
    pub playtime: Option<String>,
    /// `/api/send_reference` query aliases (yuuouu `quote_text`/`quote_title`).
    pub ref_text: Option<String>,
    pub quote_text: Option<String>,
    pub ref_title: Option<String>,
    pub quote_title: Option<String>,
    /// `/api/webhook?type=grafana` (the path segment wins when both exist).
    #[serde(rename = "type")]
    pub schema: Option<String>,
    /// Accepted and ignored: this bridge serves exactly one account.
    pub bot_id: Option<String>,
}

/// yuuouu `_bool_value`: 1/true/yes/on → true, 0/false/no/off → false,
/// anything else → `default`.
fn bool_value(v: Option<&String>, default: bool) -> bool {
    match v.map(|s| s.trim().to_lowercase()).as_deref() {
        Some("1" | "true" | "yes" | "on") => true,
        Some("0" | "false" | "no" | "off") => false,
        _ => default,
    }
}

/// yuuouu `_compose_title_text`.
fn compose_title_text(title: &str, text: &str) -> String {
    match (!title.is_empty(), !text.is_empty()) {
        (true, true) => format!("【{title}】\n{text}"),
        (true, false) => title.to_string(),
        _ => text.to_string(),
    }
}

/// A normalized send request after the query/JSON merge. `markdown` is
/// accepted from queries/bodies but intentionally not carried: this bridge
/// sends text verbatim today (render modes are a Phase 8 concern).
pub(crate) struct SendParams {
    pub(crate) to: String,
    pub(crate) text: String,
    pub(crate) title: String,
    pub(crate) request_id: Option<String>,
    pub(crate) allow_buffer: bool,
}

/// Merge the query bag with an optional JSON body (body fields win; the
/// `text`/`content` aliases collapse like yuuouu's
/// `data.get("text") or data.get("content")`).
pub(crate) fn send_params(q: &CompatQuery, body: Option<&Value>) -> SendParams {
    let pick = |body_key: &str, query: Option<&String>| -> Option<String> {
        if let Some(v) = body.and_then(|b| b.get(body_key)) {
            if let Some(s) = v.as_str() {
                if !s.is_empty() {
                    return Some(s.to_string());
                }
            } else if !v.is_null() {
                return Some(v.to_string());
            }
        }
        query.filter(|s| !s.is_empty()).cloned()
    };
    let text = pick("text", q.text.as_ref())
        .or_else(|| pick("content", q.content.as_ref()))
        .unwrap_or_default();
    // yuuouu markdown=true means "render as markdown" (our default); the
    // only transform this bridge runs today is `plain` → canonical "strip",
    // and render modes are a Phase 8 concern — accepted, not applied yet.
    let _markdown = pick("markdown", q.markdown.as_ref()).and_then(|m| match m.as_str() {
        "plain" => Some("strip".to_string()),
        _ => None,
    });
    let allow_buffer_raw = body
        .and_then(|b| b.get("allow_buffer"))
        .map(|v| match v {
            Value::Bool(b) => b.to_string(),
            other => other.to_string().trim_matches('"').to_string(),
        });
    SendParams {
        to: pick("to", q.to.as_ref()).unwrap_or_default(),
        text,
        title: pick("title", q.title.as_ref()).unwrap_or_default(),
        request_id: pick("request_id", q.request_id.as_ref()),
        allow_buffer: bool_value(allow_buffer_raw.as_ref().or(q.allow_buffer.as_ref()), true),
    }
}

/// `GET /api/send` — the qinglong/ntfy GET style (`?text=…&title=…`).
pub async fn send_get(
    State(state): State<SharedState>,
    scope: super::accounts::AccountScope,
    Query(q): Query<CompatQuery>,
) -> Response {
    compat_send(&state, send_params(&q, None), "compat", scope.0.as_deref()).await
}

/// `POST /api/send` — JSON body, query params as fallback.
pub async fn send_post(
    State(state): State<SharedState>,
    scope: super::accounts::AccountScope,
    Query(q): Query<CompatQuery>,
    bytes: axum::body::Bytes,
) -> Response {
    let body = match parse_body(&bytes) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    compat_send(&state, send_params(&q, body.as_ref()), "compat", scope.0.as_deref()).await
}

/// yuuouu `_load_json`: invalid JSON is a 400 envelope; an empty body is
/// absent (query-only request).
fn parse_body(bytes: &[u8]) -> Result<Option<Value>, Response> {
    if bytes.is_empty() {
        return Ok(None);
    }
    serde_json::from_slice(bytes)
        .map(Some)
        .map_err(|e| err_resp(StatusCode::BAD_REQUEST, format!("invalid JSON: {e}")))
}

/// The compat send path: contact resolution first (so the preserved yuuouu
/// 找不到联系人 error is exact), then the canonical engine send — buffering,
/// idempotency and stage mapping stay the canonical path's (§Task 4.1).
/// Multicast (comma list) → `{"ok": <any success>, "summary", "results"}`.
pub(crate) async fn compat_send(
    state: &SharedState,
    p: SendParams,
    source: &str,
    account: Option<&str>,
) -> Response {
    let engine = match state.engine_for(account) {
        Ok(e) => e,
        Err(e) if e.starts_with("unknown account") => return err_resp(StatusCode::NOT_FOUND, e),
        Err(_) => return not_logged_in(),
    };
    let text = compose_title_text(&p.title, &p.text);
    let targets: Vec<String> = p
        .to
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if targets.is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "to is required (this bridge does not track a default contact)",
        );
    }
    if text.is_empty() {
        return err_resp(StatusCode::BAD_REQUEST, "text (or content) is required");
    }
    // Resolve every target up front: an unknown contact never reaches the
    // engine (the canonical path would answer a generic 502; yuuouu spells
    // this error out per target).
    let mut resolved = Vec::with_capacity(targets.len());
    for target in &targets {
        resolved.push(match engine.contacts.find_to(target) {
            Ok(user_id) => Ok(user_id),
            Err(_) => Err(target.clone()),
        });
    }
    if targets.len() == 1 {
        return match resolved.into_iter().next().expect("one target") {
            Ok(user_id) => {
                let resp = engine
                    .send_text(SendRequest {
                        to_query: &user_id,
                        text: &text,
                        source,
                        request_id: p.request_id.as_deref(),
                        allow_buffer: p.allow_buffer,
                    })
                    .await;
                map_send_response(resp)
            }
            Err(target) => (
                StatusCode::BAD_REQUEST,
                Json(json!({"ok": false, "error": contact_not_found(&target)})),
            )
                .into_response(),
        };
    }
    // Multicast: yuuouu `{"ok": success > 0, "summary": "成功 X/Y",
    // "results": [{to, <per-send result>}]}`. The top-level `ok` is NOT an
    // aggregate — one success flips it. Inter-target pacing is the engine's
    // global send spacing, so no explicit sleep.
    let mut results = Vec::with_capacity(targets.len());
    let mut success = 0usize;
    for (index, outcome) in resolved.into_iter().enumerate() {
        let target = &targets[index];
        let entry = match outcome {
            Ok(user_id) => {
                // yuuouu suffixes the multicast request_id per target.
                let request_id = p
                    .request_id
                    .as_deref()
                    .map(|r| format!("{r}.{}", index + 1));
                let resp = engine
                    .send_text(SendRequest {
                        to_query: &user_id,
                        text: &text,
                        source,
                        request_id: request_id.as_deref(),
                        allow_buffer: p.allow_buffer,
                    })
                    .await;
                send_result_json(resp, target)
            }
            Err(target) => json!({
                "ok": false,
                "to": target,
                "error": contact_not_found(&target),
            }),
        };
        if entry["ok"] == true {
            success += 1;
        }
        results.push(entry);
    }
    Json(json!({
        "ok": success > 0,
        "summary": format!("成功 {success}/{}", targets.len()),
        "results": results,
    }))
    .into_response()
}

fn not_logged_in() -> Response {
    // yuuouu answers 401 未登录; the plan's documented English equivalent.
    err_resp(StatusCode::UNAUTHORIZED, "not logged in")
}

/// `GET|POST /api/push` — title + `text|content`, the qinglong/ntfy/bark
/// quick-push shape (`handle_push_get`/`handle_push_post`).
pub async fn push_get(
    State(state): State<SharedState>,
    scope: super::accounts::AccountScope,
    Query(q): Query<CompatQuery>,
) -> Response {
    compat_push(&state, send_params(&q, None), scope.0.as_deref()).await
}

pub async fn push_post(
    State(state): State<SharedState>,
    scope: super::accounts::AccountScope,
    Query(q): Query<CompatQuery>,
    bytes: axum::body::Bytes,
) -> Response {
    let body = match parse_body(&bytes) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    compat_push(&state, send_params(&q, body.as_ref()), scope.0.as_deref()).await
}

async fn compat_push(state: &SharedState, p: SendParams, account: Option<&str>) -> Response {
    let composed = compose_title_text(&p.title, &p.text);
    if p.to.is_empty() || composed.is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "to and text (or content) are required",
        );
    }
    compat_send(
        state,
        SendParams {
            text: composed,
            title: String::new(), // already composed above
            ..p
        },
        "compat_push",
        account,
    )
    .await
}

/// `POST /api/send_image` — multipart `image` | JSON `{to, image: <b64>}` |
/// raw body + `?to=`; 100 B – 10 MiB (`handle_send_image`).
pub async fn send_image(
    State(state): State<SharedState>,
    scope: super::accounts::AccountScope,
    Query(q): Query<CompatQuery>,
    req: Request,
) -> Response {
    compat_media(&state, MediaKind::Image, q, req, IMAGE_MIN_BYTES, scope.0.as_deref()).await
}

/// `POST /api/send_video` — same body styles, ≤50 MiB (`handle_send_video`).
pub async fn send_video(
    State(state): State<SharedState>,
    scope: super::accounts::AccountScope,
    Query(q): Query<CompatQuery>,
    req: Request,
) -> Response {
    compat_media(&state, MediaKind::Video, q, req, VIDEO_MIN_BYTES, scope.0.as_deref()).await
}

/// `POST /api/send_file` — multipart `file` | JSON b64 | raw body +
/// `?file_name=`; ≤50 MiB (`handle_send_file`).
pub async fn send_file(
    State(state): State<SharedState>,
    scope: super::accounts::AccountScope,
    Query(q): Query<CompatQuery>,
    req: Request,
) -> Response {
    compat_media(&state, MediaKind::File, q, req, FILE_MIN_BYTES, scope.0.as_deref()).await
}

/// `POST /api/send_voice` — yuuouu parity (`handle_send_voice`,
/// api_handlers.py:1332-1394): multipart | JSON
/// `{to, playtime_ms|playtime, text, voice|audio: <b64>}` | raw body +
/// `?to=&playtime_ms=`. SILK v3 only, 64 B – 10 MiB. NOTE: upstream accepts
/// the send but never renders a voice bubble (muse/hermes/openclaw all
/// report the drop) — the route exists for client parity, like yuuouu's.
pub async fn send_voice(
    State(state): State<SharedState>,
    scope: super::accounts::AccountScope,
    Query(q): Query<CompatQuery>,
    req: Request,
) -> Response {
    // Early 401 gate (yuuouu parity) — but an explicitly-unknown account
    // falls through to the core's 404.
    if let Err(e) = state.engine_for(scope.0.as_deref())
        && !e.starts_with("unknown account")
    {
        return not_logged_in();
    }
    let content_type = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let query_playtime = q
        .playtime_ms
        .as_ref()
        .or(q.playtime.as_ref())
        .and_then(|s| s.trim().parse::<u64>().ok());
    let fallback_to = q.to.clone().unwrap_or_default();
    let mut voice_text = String::new();
    let (payload, playtime_ms) = if content_type.starts_with("multipart/form-data") {
        match multipart_body(req, &state, fallback_to).await {
            Ok(p) => (p, query_playtime.unwrap_or(0)),
            Err(resp) => return resp,
        }
    } else if content_type.starts_with("application/json") {
        let bytes = match axum::body::to_bytes(req.into_body(), B64_BODY_MAX_BYTES).await {
            Ok(b) => b,
            Err(e) => return err_resp(StatusCode::BAD_REQUEST, format!("unreadable body: {e}")),
        };
        let v: Value = match serde_json::from_slice(&bytes) {
            Ok(v) => v,
            Err(e) => return err_resp(StatusCode::BAD_REQUEST, format!("invalid JSON: {e}")),
        };
        let to = v
            .get("to")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let playtime = v
            .get("playtime_ms")
            .or_else(|| v.get("playtime"))
            .and_then(Value::as_u64)
            .or(query_playtime)
            .unwrap_or(0);
        let text = v
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let data = match v
            .get("voice")
            .or_else(|| v.get("audio"))
            .and_then(Value::as_str)
        {
            Some(b64) => match base64::engine::general_purpose::STANDARD.decode(b64.trim()) {
                Ok(d) => d,
                Err(e) => {
                    return err_resp(StatusCode::BAD_REQUEST, format!("invalid base64: {e}"))
                }
            },
            None => Vec::new(),
        };
        voice_text = text;
        (
            MediaPayload {
                to: if to.is_empty() { fallback_to } else { to },
                data,
                file_name: None,
                // Voice `text` is the transcript carried INSIDE the
                // voice_item (yuuouu), not a caption — keep payload.text
                // empty so no separate text message is sent.
                text: None,
                request_id: q.request_id.clone(),
                allow_buffer: bool_value(q.allow_buffer.as_ref(), true),
            },
            playtime,
        )
    } else {
        // Raw binary stream: `?to=` + `?playtime_ms=` carry the metadata.
        let bytes = match axum::body::to_bytes(req.into_body(), VOICE_MAX_BYTES + 1024).await {
            Ok(b) => b.to_vec(),
            Err(e) => return err_resp(StatusCode::BAD_REQUEST, format!("unreadable body: {e}")),
        };
        (
            MediaPayload {
                to: fallback_to,
                data: bytes,
                file_name: None,
                text: None,
                request_id: q.request_id.clone(),
                allow_buffer: bool_value(q.allow_buffer.as_ref(), true),
            },
            query_playtime.unwrap_or(0),
        )
    };
    if payload.to.is_empty() {
        return err_resp(StatusCode::BAD_REQUEST, "to is required");
    }
    if !crate::ilink::media::is_silk(&payload.data) {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "voice must be SILK v3 (#!SILK_V3); convert before uploading",
        );
    }
    send_media_core(
        &state,
        MediaKind::Voice,
        payload,
        Some(super::super::engine::outbound::VoiceExtras {
            playtime_ms,
            text: std::mem::take(&mut voice_text),
        }),
        scope.0.as_deref(),
    )
    .await
}

/// `POST /api/send_reference` — yuuouu parity
/// (`handle_send_reference` + `format_reference_fallback_text`,
/// api_handlers.py:1465+, ilink.py:155-168,1135-1158): the server accepts
/// `ref_msg` but the WeChat client never renders a native quote bubble, so
/// yuuouu degrades to formatted text and flags the response
/// `native_reference:false, fallback:"text_quote"`. Same here.
pub async fn send_reference(
    State(state): State<SharedState>,
    scope: super::accounts::AccountScope,
    Query(q): Query<CompatQuery>,
    req: Request,
) -> Response {
    // JSON body optional; query params fill the gaps (body wins, like
    // yuuouu's `data.get(...) or params.get(...)` chain).
    let body: Option<Value> = {
        let content_type = req
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if content_type.starts_with("application/json") {
            let bytes = match axum::body::to_bytes(req.into_body(), REFERENCE_BODY_MAX_BYTES).await {
                Ok(b) => b,
                Err(e) => return err_resp(StatusCode::BAD_REQUEST, format!("unreadable body: {e}")),
            };
            match serde_json::from_slice(&bytes) {
                Ok(v) => Some(v),
                Err(e) => return err_resp(StatusCode::BAD_REQUEST, format!("invalid JSON: {e}")),
            }
        } else {
            None
        }
    };
    let pick = |keys: &[&str]| -> String {
        for k in keys {
            if let Some(v) = body
                .as_ref()
                .and_then(|b| b.get(*k))
                .and_then(Value::as_str)
                .filter(|v| !v.is_empty())
            {
                return v.to_string();
            }
        }
        for k in keys {
            if let Some(s) = query_str(&q, k).filter(|s| !s.is_empty()) {
                return s;
            }
        }
        String::new()
    };
    let to = pick(&["to"]);
    let text = pick(&["text", "content"]);
    let ref_text = pick(&["ref_text", "quote_text"]);
    let ref_title = pick(&["ref_title", "quote_title"]);
    if to.is_empty() {
        return err_resp(StatusCode::BAD_REQUEST, "to is required");
    }
    if text.is_empty() {
        return err_resp(StatusCode::BAD_REQUEST, "reference body text is required");
    }
    if ref_text.is_empty() && ref_title.is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "a reference needs ref_text or ref_title",
        );
    }
    let mut params = send_params(&q, None);
    params.to = to;
    params.title = String::new();
    params.text = reference_fallback_text(&text, &ref_text, &ref_title);
    let resp = compat_send(&state, params, "reference", scope.0.as_deref()).await;
    rewrite_json_body(resp, |v| {
        v["native_reference"] = json!(false);
        v["fallback"] = json!("text_quote");
    })
    .await
}

/// yuuouu `format_reference_fallback_text` (app/ilink.py:155-168): the
/// quoted preview is `title | first 80 chars of whitespace-normalized
/// ref_text`, prefixed `[引用:…]` above the body text.
pub(crate) fn reference_fallback_text(text: &str, ref_text: &str, ref_title: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    let title = ref_title.trim();
    if !title.is_empty() {
        parts.push(title.to_string());
    }
    if !ref_text.is_empty() {
        let normalized: String = ref_text.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut cut: String = normalized.chars().take(80).collect();
        if normalized.chars().count() > 80 {
            cut.push_str("...");
        }
        parts.push(cut);
    }
    format!("[引用:{}]\n{}", parts.join(" | "), text)
}

/// One `CompatQuery` field by serde name (query fallback for the reference
/// body picker).
fn query_str(q: &CompatQuery, key: &str) -> Option<String> {
    match key {
        "to" => q.to.clone(),
        "ref_text" => q.ref_text.clone(),
        "quote_text" => q.quote_text.clone(),
        "ref_title" => q.ref_title.clone(),
        "quote_title" => q.quote_title.clone(),
        "text" => q.text.clone(),
        "content" => q.content.clone(),
        _ => None,
    }
}

/// yuuouu floors: images 100 B; videos/files have no local floor.
const IMAGE_MIN_BYTES: usize = 100;
const VIDEO_MIN_BYTES: usize = 0;
const FILE_MIN_BYTES: usize = 0;
/// `/api/send_reference` bodies are small text JSON.
const REFERENCE_BODY_MAX_BYTES: usize = 64 * 1024;

/// The three yuuouu body styles normalized onto the canonical media send.
async fn compat_media(
    state: &SharedState,
    kind: MediaKind,
    q: CompatQuery,
    req: Request,
    min_bytes: usize,
    account: Option<&str>,
) -> Response {
    // Early 401 gate (yuuouu parity) — an explicitly-unknown account falls
    // through to the core's 404.
    if let Err(e) = state.engine_for(account)
        && !e.starts_with("unknown account")
    {
        return not_logged_in();
    }
    let content_type = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let fallback_to = q.to.clone().unwrap_or_default();
    let payload = if content_type.starts_with("multipart/form-data") {
        match multipart_body(req, state, fallback_to).await {
            Ok(p) => p,
            Err(resp) => return resp,
        }
    } else if content_type.starts_with("application/json") {
        match json_body(req).await {
            Ok(mut p) => {
                if p.to.is_empty() {
                    p.to = fallback_to;
                }
                p
            }
            Err(resp) => return resp,
        }
    } else {
        // Raw binary stream (octet-stream or unspecified): `?to=` carries
        // the target, `?file_name=` the name.
        match axum::body::to_bytes(req.into_body(), FILE_MAX_BYTES + 1024).await {
            Ok(bytes) => MediaPayload {
                to: fallback_to,
                data: bytes.to_vec(),
                file_name: q
                    .file_name
                    .clone()
                    .or_else(|| q.filename.clone())
                    .filter(|s| !s.is_empty()),
                text: None,
                request_id: q.request_id.clone(),
                allow_buffer: bool_value(q.allow_buffer.as_ref(), true),
            },
            Err(e) => return err_resp(StatusCode::BAD_REQUEST, format!("unreadable body: {e}")),
        }
    };
    // yuuouu per-kind sanity before the canonical cap checks: image 10 MiB,
    // video and file 50 MiB.
    let cap = match kind {
        MediaKind::Image => super::send::IMAGE_MAX_BYTES,
        MediaKind::Video | MediaKind::File => VIDEO_MAX_BYTES,
        MediaKind::Voice => unreachable!("voice is a static 400 route"),
    };
    if payload.data.len() < min_bytes {
        return err_resp(
            StatusCode::BAD_REQUEST,
            format!("media data too small (minimum {min_bytes} bytes)"),
        );
    }
    if payload.data.len() > cap {
        return err_resp(
            StatusCode::BAD_REQUEST,
            format!("media data exceeds the {} MiB cap", cap / (1024 * 1024)),
        );
    }
    if payload.to.is_empty() {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "to is required (this bridge does not track a default contact)",
        );
    }
    send_media_core(state, kind, payload, None, account).await
}

/// `GET /api/delivery?message_id=` — yuuouu parity
/// (`handle_delivery`, api_handlers.py:663-694): stage lookup by delivery id
/// or upstream message id. `pending_message_id` / `blocked_reason` /
/// `overflow_session_id` are always null here — the gate keeps stage only
/// (yuuouu stores them per-message in its DB); the keys exist so yuuouu
/// integrations parse one fixed shape.
pub async fn delivery_compat(
    State(state): State<SharedState>,
    scope: super::accounts::AccountScope,
    Query(q): Query<DeliveryCompatQuery>,
) -> Response {
    let engine = match state.engine_for(scope.0.as_deref()) {
        Ok(e) => e,
        Err(e) if e.starts_with("unknown account") => return err_resp(StatusCode::NOT_FOUND, e),
        Err(_) => return err_resp(StatusCode::SERVICE_UNAVAILABLE, "not logged in"),
    };
    let stage = engine
        .gate
        .stage_of(&q.message_id)
        .or_else(|| engine.gate.stage_of(&format!("out-{}", q.message_id)));
    match stage {
        Some(stage) => Json(json!({
            "ok": true,
            "message_id": q.message_id,
            "delivery_stage": super::send::stage_code(&stage),
            "pending_message_id": Value::Null,
            "blocked_reason": Value::Null,
            "overflow_session_id": Value::Null,
        }))
        .into_response(),
        None => err_resp(StatusCode::NOT_FOUND, "message not found"),
    }
}

#[derive(Deserialize)]
pub struct DeliveryCompatQuery {
    pub message_id: String,
}

/// `POST /api/typing` — `{to}` (state defaults to start; yuuouu has no stop).
pub async fn typing(
    State(state): State<SharedState>,
    scope: super::accounts::AccountScope,
    Query(q): Query<CompatQuery>,
    bytes: axum::body::Bytes,
) -> Response {
    let body = match parse_body(&bytes) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let to = body
        .as_ref()
        .and_then(|b| b.get("to"))
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .or(q.to)
        .unwrap_or_default();
    super::send::typing_core(&state, super::send::TypingBody { to, state: None }, scope.0.as_deref())
        .await
}

/// `GET /api/contacts` — the yuuouu receive-target cache shape: `contacts`
/// is an id→display-name map, `context_tokens` carries the proactive-send
/// freshness hint truncated to 20 chars + "..." (never the full token),
/// `delivery_states` the per-contact outbound state. `all=1` aggregates
/// accounts upstream — one account here, same shape.
pub async fn contacts(
    State(state): State<SharedState>,
    scope: super::accounts::AccountScope,
    Query(_q): Query<CompatQuery>,
) -> Response {
    let engine = match state.engine_for(scope.0.as_deref()) {
        Ok(e) => e,
        Err(e) if e.starts_with("unknown account") => return err_resp(StatusCode::NOT_FOUND, e),
        Err(_) => return not_logged_in(),
    };
    let mut names = serde_json::Map::new();
    let mut context_tokens = serde_json::Map::new();
    let mut delivery_states = serde_json::Map::new();
    for (user_id, c) in engine.contacts.all() {
        let display = if !c.name.is_empty() {
            c.name.clone()
        } else {
            c.remark.clone().unwrap_or_else(|| user_id.clone())
        };
        names.insert(user_id.clone(), Value::String(display));
        if let Some(tok) = &c.last_context_token {
            let truncated: String = tok.chars().take(20).collect();
            context_tokens.insert(user_id.clone(), Value::String(format!("{truncated}...")));
        }
        let state_code = match c.delivery_status {
            DeliveryStatus::Normal => "normal",
            DeliveryStatus::Warned => "warned",
            DeliveryStatus::Buffering => "buffering",
        };
        delivery_states.insert(user_id.clone(), Value::String(state_code.to_string()));
    }
    Json(json!({
        "contacts": names,
        "context_tokens": context_tokens,
        "delivery_states": delivery_states,
    }))
    .into_response()
}

/// `GET /api/status` — UNAUTHENTICATED (the one compat exception; yuuouu
/// `handle_status` never checks the token). Field names are yuuouu's
/// `get_runtime_status` + version.
pub async fn status(
    State(state): State<SharedState>,
    scope: super::accounts::AccountScope,
) -> Response {
    let account = scope.0.as_deref();
    let engine = state.engine_for(account).ok();
    let logged_in = engine.is_some();
    let (bot_id, contacts_count, pending_total, buffering_users) = match &engine {
        Some(e) => (
            Value::String(e.session.ilink_bot_id.clone()),
            Value::from(e.contacts.count()),
            Value::from(e.pending.total()),
            Value::from(
                e.contacts
                    .all()
                    .iter()
                    .filter(|(_, c)| c.delivery_status == DeliveryStatus::Buffering)
                    .count(),
            ),
        ),
        None => (Value::Null, Value::from(0), Value::from(0), Value::from(0)),
    };
    Json(json!({
        "logged_in": logged_in,
        "bot_id": bot_id,
        "contacts_count": contacts_count,
        "contacts_total": contacts_count,
        "poll_running": state.poll_running_for(account),
        "pending_total": pending_total,
        "buffering_users": buffering_users,
        "version": env!("CARGO_PKG_VERSION"),
    }))
    .into_response()
}

/// `GET /api/events` — LIVE-ONLY SSE in the yuuouu frame style: a single
/// `data:` line per event carrying `{"event": …, "data": …}`; `: keepalive`
/// every 15 s; no `id:`/`event:` lines and NO journal replay (yuuouu has no
/// replay either — pull consumers use `/api/v1/messages?after_seq=`).
/// Token required (same as yuuouu `handle_events`).
pub async fn events(
    State(state): State<SharedState>,
    scope: super::accounts::AccountScope,
) -> Response {
    let account = scope.0.clone();
    let rx = state.sse.subscribe();
    let stream = tokio_stream::wrappers::BroadcastStream::new(rx)
        .filter_map(|res| async move { res.ok() })
        .filter(move |ev: &super::sse::StoredEvent| {
            futures_util::future::ready(
                account.as_deref().is_none_or(|a| ev.account_id == a),
            )
        })
        .map(|ev| {
            Ok::<_, Infallible>(SseEvent::default().data(
                json!({"event": ev.name, "data": ev.data}).to_string(),
            ))
        });
    Sse::new(stream)
        .keep_alive(
            KeepAlive::new()
                .interval(super::events::KEEPALIVE_INTERVAL)
                .text("keepalive"),
        )
        .into_response()
}

/// `GET|POST /api/accounts` — the yuuouu list shape, one entry per
/// installed identity (§Phase 7).
pub async fn accounts(State(state): State<SharedState>) -> Response {
    let accounts: Vec<Value> = state
        .accounts_snapshot()
        .into_iter()
        .map(|(id, e, is_default)| {
            json!({
                "bot_id": e.session.ilink_bot_id,
                "account_id": id,
                "logged_in": true,
                "is_default": if is_default { 1 } else { 0 },
                "contacts_count": e.contacts.count(),
                "contacts_total": e.contacts.count(),
                "poll_running": state.poll_running_for(Some(&e.account_id)),
                "data_dir": crate::store::session::account_dir(
                    &state.cfg.data_dir, &id,
                ).display().to_string(),
            })
        })
        .collect();
    let default_bot_id = state
        .engine()
        .map(|e| e.session.ilink_bot_id.clone())
        .unwrap_or_default();
    Json(json!({
        "accounts": accounts,
        "default_bot_id": default_bot_id,
    }))
    .into_response()
}

/// `POST /api/accounts/qr` — canonical QR start augmented with yuuouu's
/// `qrcode_img_content` alias for the QR URL.
pub async fn account_qr(State(state): State<SharedState>) -> Response {
    let resp = qr::qr_start_core(&state).await;
    rewrite_json_body(resp, |v| {
        if v["ok"] == true
            && let Some(url) = v.get("qrcode_url").and_then(|u| u.as_str())
        {
            v["qrcode_img_content"] = Value::String(url.to_string());
        }
    })
    .await
}

/// `GET /api/accounts/qr_status?login_id=&verify_code=` — canonical poll
/// with yuuouu's `scaned` spelling (one "n") + the `logged_in` flag.
pub async fn account_qr_status(
    State(state): State<SharedState>,
    Query(q): Query<CompatQuery>,
) -> Response {
    let Some(login_id) = q.login_id.filter(|s| !s.is_empty()) else {
        return err_resp(StatusCode::BAD_REQUEST, "login_id is required");
    };
    let verify_code = q.verify_code.filter(|s| !s.is_empty());
    let resp = qr::poll_step(state, login_id, verify_code).await;
    rewrite_json_body(resp, |v| {
        if v["ok"] == true && v["status"] == "scanned" {
            v["status"] = Value::String("scaned".into());
        }
        if v["ok"] == true {
            v["logged_in"] = Value::Bool(v["status"] == "confirmed");
        }
    })
    .await
}

/// `POST /api/logout` — canonical logout (JSON envelope). Delta vs yuuouu,
/// which answers a 302 to `/` for its web session; API integrations match
/// on `ok`.
pub async fn logout(State(state): State<SharedState>) -> Response {
    qr::logout_core(&state).await
}

/// Run `f` over a JSON response body (error envelopes pass through).
async fn rewrite_json_body(resp: Response, f: impl FnOnce(&mut Value)) -> Response {    let (parts, body) = resp.into_parts();
    let bytes = match axum::body::to_bytes(body, 1024 * 1024).await {
        Ok(b) => b,
        Err(_) => {
            return (
                parts.status,
                Json(json!({"ok": false, "error": "unreadable body"})),
            )
                .into_response()
        }
    };
    let mut v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    f(&mut v);
    (parts.status, Json(v)).into_response()
}

/// The `/api` compat scope: token-gated (the shared `auth::auth` layer)
/// except `GET /api/status`, which mounts in the unauthenticated half.
/// The 404/405 fallbacks sit INSIDE the auth layer so an unauthenticated
/// client cannot probe which compat routes exist. The caller nests this
/// under the global CIDR layer.
pub(crate) fn compat_router(state: SharedState) -> axum::Router<SharedState> {
    let authed = axum::Router::new()
        .route("/send", get(send_get).post(send_post))
        .route("/push", get(push_get).post(push_post))
        .route("/send_image", post(send_image))
        .route("/send_video", post(send_video))
        .route("/send_file", post(send_file))
        .route("/send_voice", post(send_voice))
        .route("/send_reference", post(send_reference))
        .route("/delivery", get(delivery_compat))
        .route("/typing", post(typing))
        .route("/contacts", get(contacts))
        .route("/events", get(events))
        .route("/accounts", get(accounts).post(accounts))
        .route("/accounts/qr", post(account_qr))
        .route("/accounts/qr_status", get(account_qr_status))
        .route("/logout", post(logout))
        .route("/webhook", post(super::webhooks_adapters::webhook_receive))
        .route(
            "/webhook/{schema}",
            post(super::webhooks_adapters::webhook_receive_typed),
        )
        .fallback(|| async { err_resp(StatusCode::NOT_FOUND, "not found") })
        .method_not_allowed_fallback(|| async {
            err_resp(StatusCode::METHOD_NOT_ALLOWED, "method not allowed")
        })
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            auth::auth,
        ))
        .with_state(state.clone());
    axum::Router::new()
        .route("/status", get(status))
        .merge(authed)
        .fallback(|| async { err_resp(StatusCode::NOT_FOUND, "not found") })
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::super::testutil::{
        build_engine, journal_append, set_engine, spawn_app, test_state, TestClient, TEST_TOKEN,
    };
    use super::super::lock_or_recover;
    use super::*;
    use serde_json::json;

    #[test]
    fn yuuouu_bool_cases() {
        assert!(bool_value(Some(&"1".to_string()), false));
        assert!(bool_value(Some(&"TRUE".to_string()), false));
        assert!(bool_value(Some(&"yes".to_string()), false));
        assert!(!bool_value(Some(&"0".to_string()), true));
        assert!(!bool_value(Some(&"off".to_string()), true));
        assert!(bool_value(None, true));
        assert!(!bool_value(Some(&"garbage".to_string()), false));
    }

    #[test]
    fn title_compose_matches_yuuouu() {
        assert_eq!(compose_title_text("提醒", "喝水"), "【提醒】\n喝水");
        assert_eq!(compose_title_text("提醒", ""), "提醒");
        assert_eq!(compose_title_text("", "喝水"), "喝水");
        assert_eq!(compose_title_text("", ""), "");
    }

    #[test]
    fn preserved_unknown_contact_string() {
        assert_eq!(
            contact_not_found("老婆"),
            "找不到联系人「老婆」。对方需先给你发过消息才会出现在联系人列表中"
        );
    }

    /// The three-request upload pipeline: getuploadurl → CDN PUT ack →
    /// sendmessage (same script send.rs media tests use).
    fn script_media_upload(
        fake: &std::sync::Arc<crate::ilink::testutil::FakeTransport>,
        message_id: u64,
    ) {
        fake.push_json(
            200,
            &json!({"ret":0, "upload_param":"up-1", "thumb_upload_param":"th-1"}),
        );
        fake.push_response(
            200,
            vec![("x-encrypted-param".to_string(), "dl-1".to_string())],
            b"cdn-ack",
        );
        fake.push_json(200, &json!({"ret":0,"message_id": message_id}));
    }

    /// Compat + a contact ("Alice" → user-1), no poll loop.
    async fn app_with_contact() -> (
        SharedState,
        std::path::PathBuf,
        std::sync::Arc<crate::ilink::testutil::FakeTransport>,
        TestClient,
    ) {
        let (state, dir, fake) = test_state("");
        let engine = build_engine(&state, "user-9");
        set_engine(&state, engine.clone());
        engine
            .contacts
            .on_inbound("user-1", Some("Alice"), None, Some("ctx-token-aaaaaaaaaaaa"))
            .expect("seed contact");
        let addr = spawn_app(state.clone()).await;
        (state, dir, fake, TestClient::new(addr))
    }

    #[tokio::test]
    async fn compat_delivery_reports_stage_by_entry_and_message_id() {
        let (state, dir, _fake, client) = app_with_contact().await;
        let engine = state.engine().expect("engine");
        // Near-full send window → the compat send buffers, carrying entry_id.
        engine
            .contacts
            .record_sends("user-1", crate::store::contacts::DeliveryStatus::Normal, 10)
            .expect("counter");
        let r = client
            .post_json(
                &format!("/api/send?token={TEST_TOKEN}"),
                Some(TEST_TOKEN),
                json!({"to": "Alice", "text": "queued"}),
            )
            .await;
        assert_eq!(r.json()["buffered"], true, "{}", r.json());
        let entry_id = r.json()["entry_id"].as_str().unwrap().to_string();
        let r = client
            .get(&format!("/api/delivery?message_id={entry_id}&token={TEST_TOKEN}"), None)
            .await;
        assert_eq!(r.status, 200);
        let b = r.json();
        assert_eq!(b["ok"], true);
        assert_eq!(b["delivery_stage"], "buffered");
        assert_eq!(b["pending_message_id"], Value::Null);
        // Direct sends register under the "out-{message_id}" delivery key
        // (engine outbound), so a bare upstream message id resolves too.
        engine.gate.record_stage(
            "out-321",
            crate::engine::delivery::DeliveryStage::Direct { message_id: 321 },
        );
        let r = client
            .get(&format!("/api/delivery?message_id=321&token={TEST_TOKEN}"), None)
            .await;
        assert_eq!(r.status, 200, "{}", r.json());
        assert_eq!(r.json()["delivery_stage"], "direct");
        // Unknown id → 404 like yuuouu's "message not found".
        let r = client
            .get(&format!("/api/delivery?message_id=nope&token={TEST_TOKEN}"), None)
            .await;
        assert_eq!(r.status, 404);
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn compat_send_get_with_title_buffers_as_200() {
        let (state, dir, _fake, client) = app_with_contact().await;
        let engine = state.engine().expect("engine");
        engine
            .contacts
            .record_sends("user-1", crate::store::contacts::DeliveryStatus::Normal, 10)
            .expect("counter");
        let r = client
            .get(&format!("/api/send?to=Alice&title=提醒&text=喝水&token={TEST_TOKEN}"), None)
            .await;
        assert_eq!(r.status, 200, "buffered sends stay HTTP 200");
        let b = r.json();
        assert_eq!(b["ok"], true);
        assert_eq!(b["buffered"], true);
        assert_eq!(b["delivery_stage"], "buffered");
        std::fs::remove_dir_all(dir).ok();
    }

    /// SILK v3 payload ≥ the 64 B yuuouu floor.
    fn silk_bytes() -> Vec<u8> {
        let mut v = b"#!SILK_V3".to_vec();
        v.extend(std::iter::repeat_n(0u8, 60));
        v
    }

    #[tokio::test]
    async fn send_voice_json_b64_goes_native() {
        let (_state, dir, fake, client) = app_with_contact().await;
        script_media_upload(&fake, 77);
        let silk = silk_bytes();
        let r = client
            .post_json(
                &format!("/api/send_voice?token={TEST_TOKEN}"),
                Some(TEST_TOKEN),
                json!({
                    "to": "Alice",
                    "voice": base64::engine::general_purpose::STANDARD.encode(&silk),
                    "playtime_ms": 1500,
                    "text": "hi",
                }),
            )
            .await;
        assert_eq!(r.status, 200, "{}", r.json());
        assert_eq!(r.json()["ok"], true);
        // getuploadurl → CDN → sendmessage; the sendmessage carried a
        // voice_item with yuuouu's 16-bit / 8 kHz metadata.
        assert_eq!(fake.request_count(), 3);
        let body = fake.request(2).body_json();
        let item = &body["msg"]["item_list"][0];
        assert_eq!(item["type"], 3);
        assert_eq!(item["voice_item"]["sample_rate"], 8000);
        assert_eq!(item["voice_item"]["bits_per_sample"], 16);
        assert_eq!(item["voice_item"]["encode_type"], 1);
        assert_eq!(item["voice_item"]["playtime"], 1500);
        assert_eq!(item["voice_item"]["text"], "hi");
        assert_eq!(item["voice_item"]["media"]["encrypt_query_param"], "dl-1");
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn send_voice_rejects_non_silk_and_undersized() {
        let (_state, dir, _fake, client) = app_with_contact().await;
        // Not SILK.
        let r = client
            .post_json(
                &format!("/api/send_voice?token={TEST_TOKEN}"),
                Some(TEST_TOKEN),
                json!({
                    "to": "Alice",
                    "voice": base64::engine::general_purpose::STANDARD.encode(vec![7u8; 200]),
                }),
            )
            .await;
        assert_eq!(r.status, 400);
        // Below the 64 B floor.
        let short = b"#!SILK_V3x".to_vec();
        let r = client
            .post_json(
                &format!("/api/send_voice?token={TEST_TOKEN}"),
                Some(TEST_TOKEN),
                json!({
                    "to": "Alice",
                    "voice": base64::engine::general_purpose::STANDARD.encode(&short),
                }),
            )
            .await;
        assert_eq!(r.status, 400);
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn send_reference_falls_back_to_text_with_flags() {
        let (_state, dir, fake, client) = app_with_contact().await;
        fake.push_json(200, &json!({"ret":0,"message_id": 55}));
        let r = client
            .post_json(
                &format!("/api/send_reference?token={TEST_TOKEN}"),
                Some(TEST_TOKEN),
                json!({
                    "to": "Alice",
                    "text": "the reply",
                    "ref_text": "the quoted original",
                    "ref_title": "Re: subject",
                }),
            )
            .await;
        assert_eq!(r.status, 200, "{}", r.json());
        let b = r.json();
        assert_eq!(b["ok"], true);
        assert_eq!(b["native_reference"], false);
        assert_eq!(b["fallback"], "text_quote");
        let body = fake.request(0).body_json();
        let sent = body["msg"]["item_list"][0]["text_item"]["text"]
            .as_str()
            .unwrap();
        assert_eq!(sent, "[引用:Re: subject | the quoted original]\nthe reply");
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn send_reference_requires_body_and_reference() {
        let (_state, dir, _fake, client) = app_with_contact().await;
        let r = client
            .post_json(
                &format!("/api/send_reference?token={TEST_TOKEN}"),
                Some(TEST_TOKEN),
                json!({"to": "Alice", "text": "x"}),
            )
            .await;
        assert_eq!(r.status, 400, "no ref_text/ref_title → 400");
        let r = client
            .post_json(
                &format!("/api/send_reference?token={TEST_TOKEN}"),
                Some(TEST_TOKEN),
                json!({"to": "Alice", "ref_title": "t"}),
            )
            .await;
        assert_eq!(r.status, 400, "empty body text → 400");
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn compat_send_direct_single_target() {
        let (_state, dir, fake, client) = app_with_contact().await;
        fake.push_json(200, &json!({"ret":0,"message_id": 7}));
        let r = client
            .post_json(
                "/api/send",
                Some(TEST_TOKEN),
                json!({"to": "Alice", "text": "hi"}),
            )
            .await;
        assert_eq!(r.status, 200);
        let b = r.json();
        assert_eq!(b["ok"], true);
        assert_eq!(b["message_id"], 7);
        assert_eq!(b["delivery_stage"], "direct");
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn compat_send_unknown_contact_keeps_yuuouu_string() {
        let (_state, dir, _fake, client) = app_with_contact().await;
        let r = client
            .post_json(
                "/api/send",
                Some(TEST_TOKEN),
                json!({"to": "nobody", "text": "hi"}),
            )
            .await;
        assert_eq!(r.status, 400);
        let b = r.json();
        assert_eq!(b["ok"], false);
        assert_eq!(b["error"], contact_not_found("nobody"));
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn compat_send_multicast_shape() {
        let (_state, dir, fake, client) = app_with_contact().await;
        fake.push_json(200, &json!({"ret":0,"message_id": 1}));
        fake.push_json(200, &json!({"ret":0,"message_id": 2}));
        let r = client
            .post_json(
                "/api/send",
                Some(TEST_TOKEN),
                json!({"to": "user-1,ghost", "text": "hi"}),
            )
            .await;
        assert_eq!(r.status, 200, "one success is ok:true (yuuouu semantics)");
        let b = r.json();
        assert_eq!(b["ok"], true);
        assert_eq!(b["summary"], "成功 1/2");
        let results = b["results"].as_array().expect("results");
        assert_eq!(results.len(), 2);
        assert_eq!(results[0]["ok"], true);
        assert_eq!(results[0]["to"], "user-1");
        assert_eq!(results[1]["ok"], false);
        assert_eq!(results[1]["error"], contact_not_found("ghost"));
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn compat_push_requires_text_and_composes_title() {
        let (_state, dir, fake, client) = app_with_contact().await;
        let r = client
            .post_json("/api/push", Some(TEST_TOKEN), json!({"to": "Alice"}))
            .await;
        assert_eq!(r.status, 400);
        assert_eq!(r.json()["ok"], false);
        fake.push_json(200, &json!({"ret":0,"message_id": 5}));
        let r = client
            .post_json(
                "/api/push",
                Some(TEST_TOKEN),
                json!({"to": "Alice", "title": "提醒", "content": "该喝水了"}),
            )
            .await;
        assert_eq!(r.status, 200);
        assert_eq!(r.json()["ok"], true);
        // The composed 【title】\ntext reached the upstream sendmessage.
        let sent = fake.last_request().body_json()["msg"]["item_list"][0]["text_item"]["text"]
            .as_str()
            .expect("sent text")
            .to_string();
        assert_eq!(sent, "【提醒】\n该喝水了");
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn compat_send_image_three_body_styles() {
        // 100 B minimum: build a 200-byte payload.
        let data = vec![0xABu8; 200];
        let b64 = base64::engine::general_purpose::STANDARD.encode(&data);
        // Style 1: multipart.
        let (_state, dir, fake, client) = app_with_contact().await;
        script_media_upload(&fake, 1);
        let boundary = "testboundary123";
        let mut mp = format!(
            "--{boundary}\r\ncontent-disposition: form-data; name=\"to\"\r\n\r\nAlice\r\n"
        );
        mp.push_str(&format!(
            "--{boundary}\r\ncontent-disposition: form-data; name=\"image\"; filename=\"p.png\"\r\ncontent-type: application/octet-stream\r\n\r\n"
        ));
        let mut body = mp.into_bytes();
        body.extend_from_slice(&data);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let r = client
            .send(
                http::Method::POST,
                "/api/send_image",
                vec![
                    ("authorization".to_string(), format!("Bearer {TEST_TOKEN}")),
                    (
                        "content-type".to_string(),
                        format!("multipart/form-data; boundary={boundary}"),
                    ),
                ],
                Some(bytes::Bytes::from(body)),
            )
            .await;
        assert_eq!(r.status, 200, "multipart image accepted: {}", r.json());
        assert_eq!(r.json()["delivery_stage"], "direct");
        // Style 2: JSON b64 under the yuuouu `image` key.
        script_media_upload(&fake, 2);
        let r = client
            .post_json(
                "/api/send_image",
                Some(TEST_TOKEN),
                json!({"to": "Alice", "image": b64}),
            )
            .await;
        assert_eq!(r.status, 200, "json b64 image accepted: {}", r.json());
        // Style 3: raw body + ?to=.
        script_media_upload(&fake, 3);
        let r = client
            .send(
                http::Method::POST,
                &format!("/api/send_image?to=Alice&token={TEST_TOKEN}"),
                vec![(
                    "content-type".to_string(),
                    "application/octet-stream".to_string(),
                )],
                Some(bytes::Bytes::from(data.clone())),
            )
            .await;
        assert_eq!(r.status, 200, "raw image accepted: {}", r.json());
        // Too small: the yuuouu 100 B floor.
        let r = client
            .post_json(
                "/api/send_image",
                Some(TEST_TOKEN),
                json!({"to": "Alice", "image": base64::engine::general_purpose::STANDARD.encode([0u8; 10])}),
            )
            .await;
        assert_eq!(r.status, 400);
        assert!(r.json()["error"].as_str().unwrap_or("").contains("too small"));
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn compat_send_video_and_file_caps() {
        let (_state, dir, fake, client) = app_with_contact().await;
        // 50 MiB video cap: reject just over.
        let big = vec![0u8; VIDEO_MAX_BYTES + 1];
        let r = client
            .post_json(
                "/api/send_video",
                Some(TEST_TOKEN),
                json!({"to": "Alice", "video": base64::engine::general_purpose::STANDARD.encode(big)}),
            )
            .await;
        assert_eq!(r.status, 400);
        assert!(r.json()["error"].as_str().unwrap_or("").contains("cap"));
        // File (b64) and raw styles under the 50 MiB compat cap.
        script_media_upload(&fake, 4);
        let r = client
            .post_json(
                "/api/send_file",
                Some(TEST_TOKEN),
                json!({"to": "Alice", "file": base64::engine::general_purpose::STANDARD.encode([7u8; 2048]), "file_name": "a.bin"}),
            )
            .await;
        assert_eq!(r.status, 200, "json b64 file accepted: {}", r.json());
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn compat_typing_and_contacts_shapes() {
        let (_state, dir, fake, client) = app_with_contact().await;
        fake.push_json(200, &json!({"ret":0,"typing_ticket":"tkt-1"}));
        fake.push_json(200, &json!({"ret":0}));
        let r = client
            .post_json("/api/typing", Some(TEST_TOKEN), json!({"to": "Alice"}))
            .await;
        assert_eq!(r.status, 200);
        assert_eq!(r.json()["ok"], true);
        let r = client.get(&format!("/api/contacts?token={TEST_TOKEN}"), None).await;
        assert_eq!(r.status, 200);
        let b = r.json();
        assert_eq!(b["contacts"]["user-1"], "Alice");
        let tok = b["context_tokens"]["user-1"].as_str().expect("token");
        assert!(tok.ends_with("...") && tok.chars().count() == 23, "20 chars + ...: {tok}");
        assert_eq!(b["delivery_states"]["user-1"], "normal");
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn compat_status_is_unauthenticated_and_yuuouu_shaped() {
        let (_state, dir, _fake, client) = app_with_contact().await;
        let r = client.get("/api/status", None).await;
        assert_eq!(r.status, 200, "no token required");
        let body = r.json();
        let mut keys: Vec<&str> = body
            .as_object()
            .expect("object")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            vec![
                "bot_id",
                "buffering_users",
                "contacts_count",
                "contacts_total",
                "logged_in",
                "pending_total",
                "poll_running",
                "version",
            ]
        );
        assert_eq!(r.json()["logged_in"], true);
        // Every other compat route still demands the token.
        let r = client.get("/api/contacts", None).await;
        assert_eq!(r.status, 401);
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn compat_accounts_and_logout() {
        let (state, dir, _fake, client) = app_with_contact().await;
        let r = client.get(&format!("/api/accounts?token={TEST_TOKEN}"), None).await;
        assert_eq!(r.status, 200);
        let b = r.json();
        assert_eq!(b["default_bot_id"], "bot-1");
        assert_eq!(b["accounts"][0]["is_default"], 1);
        assert_eq!(b["accounts"][0]["logged_in"], true);
        let r = client.post_empty("/api/logout", Some(TEST_TOKEN)).await;
        assert_eq!(r.status, 200);
        assert_eq!(r.json()["ok"], true);
        assert!(state.engine().is_none(), "engine removed");
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn compat_events_live_frames_without_replay() {
        let (state, dir, _fake, _client) = app_with_contact().await;
        let addr = spawn_app(state.clone()).await;
        // Seed the journal FIRST (a replay-capable event) then connect: the
        // compat stream must NOT replay it (live only). After connecting,
        // append another message and expect exactly that one frame.
        journal_append(state.engine().as_ref().expect("engine"), "user-1", "old", 1);
        let reader = super::super::testutil::read_sse(
            addr,
            format!("/api/events?token={TEST_TOKEN}"),
            vec![],
            std::time::Duration::from_millis(1500),
        );
        // Give the subscriber a beat to connect, then emit live.
        let engine = state.engine().expect("engine");
        let emitter = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            let seq = journal_append(&engine, "user-1", "fresh", 2);
            let _ = engine.bus.send(crate::engine::Event::MessageReceived {
                seq,
                from: "user-1".into(),
                from_name: Some("Alice".into()),
                text: Some("fresh".into()),
                msg_type: 1,
            });
        });
        let frames = reader.await;
        emitter.await.expect("emit");
        let data_frames: Vec<&String> = frames.iter().filter(|f| f.contains("data:")).collect();
        // Exactly the live event, none of the pre-connect journal entries.
        assert_eq!(data_frames.len(), 1, "live-only frames: {frames:?}");
        let frame = data_frames[0].as_str();
        let payload = frame
            .lines()
            .find(|l| l.starts_with("data:"))
            .map(|l| l["data:".len()..].trim_start())
            .unwrap_or_default();
        let v: Value = serde_json::from_str(payload).expect("frame json");
        assert_eq!(v["event"], "message.received");
        assert_eq!(v["data"]["text"], "fresh");
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn compat_routes_need_the_token() {
        let (_state, dir, _fake, client) = app_with_contact().await;
        for path in [
            "/api/send",
            "/api/push",
            "/api/send_image",
            "/api/send_voice",
            "/api/send_reference",
            "/api/typing",
            "/api/delivery",
            "/api/contacts",
            "/api/events",
            "/api/accounts",
            "/api/accounts/qr",
            "/api/accounts/qr_status",
            "/api/logout",
            "/api/webhook",
            "/api/webhook/grafana",
        ] {
            let r = client.post_empty(path, None).await;
            assert_eq!(r.status, 401, "{path} requires the token");
        }
        let r = client.get("/api/status", None).await;
        assert_eq!(r.status, 200, "status is the documented exception");
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn compat_not_logged_in_is_401_not_logged_in() {
        let (state, dir, _fake) = test_state("");
        let addr = spawn_app(state).await;
        let client = TestClient::new(addr);
        let r = client
            .post_json(
                "/api/send",
                Some(TEST_TOKEN),
                json!({"to": "x", "text": "hi"}),
            )
            .await;
        assert_eq!(r.status, 401);
        assert_eq!(r.json()["error"], "not logged in");
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn canonical_v1_routes_still_win_over_the_compat_nest() {
        let (_state, dir, _fake, client) = app_with_contact().await;
        let r = client.get("/api/v1/status", Some(TEST_TOKEN)).await;
        assert_eq!(r.status, 200);
        assert_eq!(r.json()["ok"], true, "canonical status shape kept");
        let r = client.get("/api/v1/__nope", Some(TEST_TOKEN)).await;
        assert_eq!(r.status, 404);
        assert_eq!(r.json()["error"], "not found");
        std::fs::remove_dir_all(dir).ok();
    }

    /// Locks the qr compat overlay: `qrcode_img_content` alias + the yuuouu
    /// `scaned` spelling and the `logged_in` flag.
    #[tokio::test]
    async fn compat_qr_routes_use_yuuouu_aliases() {
        let (state, dir, fake) = test_state("");
        fake.push_json(200, &json!({"ret":0,"qrcode":"lid-9","qrcode_img_content":"https://liteapp.weixin.qq.com/q/lid-9"}));
        fake.push_json(200, &json!({"status":"scaned"}));
        let addr = spawn_app(state.clone()).await;
        let client = TestClient::new(addr);
        let r = client.post_empty("/api/accounts/qr", Some(TEST_TOKEN)).await;
        assert_eq!(r.status, 200, "{}", r.json());
        assert_eq!(
            r.json()["qrcode_img_content"],
            "https://liteapp.weixin.qq.com/q/lid-9",
            "yuuouu alias for qrcode_url"
        );
        let login_id = r.json()["login_id"].as_str().expect("login_id").to_string();
        let r = client
            .get(
                &format!("/api/accounts/qr_status?login_id={login_id}&token={TEST_TOKEN}"),
                None,
            )
            .await;
        assert_eq!(r.status, 200, "{}", r.json());
        let b = r.json();
        assert_eq!(b["status"], "scaned", "yuuouu one-n spelling");
        assert_eq!(b["logged_in"], false);
        // Missing login_id is the yuuouu 400 (English text).
        let r = client
            .get(&format!("/api/accounts/qr_status?token={TEST_TOKEN}"), None)
            .await;
        assert_eq!(r.status, 400);
        std::fs::remove_dir_all(dir).ok();
    }

    /// qr map prune helper exercise (keeps the state imports honest).
    #[test]
    fn qr_map_is_reachable() {
        let m = qr::qr_map();
        assert!(lock_or_recover(&m).is_empty());
    }
}
