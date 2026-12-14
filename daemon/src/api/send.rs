//! Canonical send surface (§Canonical API): `POST /api/v1/send`,
//! `/send/image|video|file` (multipart OR JSON b64), `/send/voice` (static
//! 400 — upstream drops voice), `/typing`, `/pull`. All engine results map
//! onto HTTP in ONE place (`map_send_response`) so engine signature drift
//! stays local (§Task 3.3).

use axum::extract::{FromRequest, Multipart, Path, State};
use axum::http::{header, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::Engine as _;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::engine::delivery::{DeliveryStage, FlushStop};
use crate::engine::outbound::{MediaSendRequest, SendRequest, SendResponse};
use crate::ilink::media::MediaKind;
use crate::ilink::typing::{send_typing, TypingState};
use crate::store::pending::BlockedReason;

use super::{err_resp, SharedState};

/// §API size caps (image 10 MiB, video 50 MiB; files ride the 100 MiB
/// single-POST upload cap).
pub const IMAGE_MAX_BYTES: usize = 10 * 1024 * 1024;
pub const VIDEO_MAX_BYTES: usize = 50 * 1024 * 1024;
pub const FILE_MAX_BYTES: usize = 100 * 1024 * 1024;
/// yuuouu voice caps (app/webapp/api_handlers.py:1380-1385).
pub const VOICE_MAX_BYTES: usize = 10 * 1024 * 1024;
pub const VOICE_MIN_BYTES: usize = 64;

/// JSON b64 media bodies carry the binary cap plus base64 expansion plus
/// JSON overhead: `FILE_MAX_BYTES * 4/3 + 1024` (replaces the loose
/// `* 4 + 1024`). The MCP body limit shares this constant so both surfaces
/// accept the same worst-case `send_media` payload (review findings 4+10).
pub(crate) const B64_BODY_MAX_BYTES: usize = FILE_MAX_BYTES * 4 / 3 + 1024;

#[derive(Deserialize)]
pub struct SendBody {
    pub to: String,
    #[serde(default)]
    pub text: String,
    /// "raw"|"strip" (§API). strip is a Phase 8 concern; accepted today and
    /// handled as raw.
    #[serde(default)]
    pub markdown: Option<String>,
    #[serde(default)]
    pub request_id: Option<String>,
    #[serde(default = "default_true")]
    pub allow_buffer: bool,
}

fn default_true() -> bool {
    true
}

/// DeliveryStage → the §API snake_case stage string.
pub(crate) fn stage_code(stage: &DeliveryStage) -> String {
    match stage {
        DeliveryStage::Direct { .. } => "direct",
        DeliveryStage::Confirmed { .. } => "confirmed",
        DeliveryStage::AcceptedUnconfirmed => "accepted_unconfirmed",
        DeliveryStage::Buffered { .. } => "buffered",
        DeliveryStage::Pulled { .. } => "pulled",
        DeliveryStage::Uncertain => "uncertain",
        DeliveryStage::Discarded => "discarded",
        DeliveryStage::Failed { .. } => "failed",
    }
    .to_string()
}

/// DeliveryStage → its §API detail object (`/api/v1/delivery`).
pub(crate) fn stage_detail(stage: &DeliveryStage) -> Value {
    serde_json::to_value(stage).unwrap_or(Value::Null)
}

/// BlockedReason → the §State spelling (quota_10 / api_limit / muted / send_error).
pub(crate) fn blocked_reason_code(reason: &BlockedReason) -> String {
    serde_json::to_value(reason)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| format!("{reason:?}"))
}

fn refused_envelope(status: StatusCode, error: String, blocked_reason: Option<String>) -> Response {
    let mut v = json!({"ok": false, "error": error});
    if let Some(reason) = blocked_reason {
        v["blocked_reason"] = Value::String(reason);
    }
    (status, Json(v)).into_response()
}

/// THE mapping from engine send results onto HTTP (§Delivery contract).
/// Refused sends — and replays of refused sends — are `400 {"ok":false}`:
/// never a success payload with a discarded stage.
pub(crate) fn map_send_response(resp: SendResponse) -> Response {
    match resp {
        SendResponse::Direct { message_id, stage } => Json(json!({
            "ok": true,
            "message_id": message_id,
            "delivery_stage": stage_code(&stage),
            "stage": stage_detail(&stage),
        }))
        .into_response(),
        SendResponse::AcceptedUnconfirmed => Json(json!({
            "ok": true,
            "message_id": Value::Null,
            "delivery_stage": "accepted_unconfirmed",
            "stage": {"accepted_unconfirmed": {}},
        }))
        .into_response(),
        SendResponse::Buffered {
            entry_id,
            blocked_reason,
        } => Json(json!({
            "ok": true,
            "buffered": true,
            "entry_id": entry_id,
            "blocked_reason": blocked_reason_code(&blocked_reason),
            "delivery_stage": "buffered",
        }))
        .into_response(),
        SendResponse::Refused { blocked_reason } => refused_envelope(
            StatusCode::BAD_REQUEST,
            format!(
                "send refused (allow_buffer=false): {}",
                blocked_reason_code(&blocked_reason)
            ),
            Some(blocked_reason_code(&blocked_reason)),
        ),
        // A replayed request that was REFUSED or later swept: surface the
        // refusal, not a synthetic success (Phase 2 review finding).
        SendResponse::Replayed {
            stage: DeliveryStage::Discarded,
            buffered: false,
        } => (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "error": "request was previously refused or discarded",
                "deduplicated": true,
                "delivery_stage": "discarded",
            })),
        )
            .into_response(),
        SendResponse::Replayed { stage, buffered } => {
            let message_id = match &stage {
                DeliveryStage::Direct { message_id }
                | DeliveryStage::Confirmed { message_id }
                | DeliveryStage::Pulled { message_id } => Some(*message_id),
                _ => None,
            };
            Json(json!({
                "ok": true,
                "message_id": message_id,
                "deduplicated": true,
                "buffered": buffered,
                "delivery_stage": stage_code(&stage),
                "stage": stage_detail(&stage),
            }))
            .into_response()
        }
        SendResponse::Failed { error } => err_resp(StatusCode::BAD_GATEWAY, error),
        SendResponse::IdempotencyConflict => err_resp(
            StatusCode::CONFLICT,
            "request_id was already used with a different payload",
        ),
    }
}

/// POST /api/v1/send — single target or comma list (multicast → results[]).
pub async fn send(
    State(state): State<SharedState>,
    scope: super::accounts::AccountScope,
    Json(body): Json<SendBody>,
) -> Response {
    send_text_core(&state, body, scope.0.as_deref()).await
}

/// Send core (shared with the MCP `send_text` tool, which passes no
/// account → default account).
pub(crate) async fn send_text_core(
    state: &SharedState,
    body: SendBody,
    account: Option<&str>,
) -> Response {
    let engine = match state.engine_or_resp(account) {
        Ok(e) => e,
        Err(resp) => return resp,
    };
    if body.text.is_empty() {
        return err_resp(StatusCode::BAD_REQUEST, "text is required");
    }
    if let Some(md) = body.markdown.as_deref()
        && md != "raw"
        && md != "strip"
    {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "markdown must be \"raw\" or \"strip\"",
        );
    }
    let targets = split_targets(&body.to);
    if targets.is_empty() {
        return err_resp(StatusCode::BAD_REQUEST, "to is required");
    }
    let mut last = None;
    let mut results = Vec::new();
    for to in &targets {
        let resp = engine
            .send_text(SendRequest {
                to_query: to,
                text: &body.text,
                source: "api",
                request_id: body.request_id.as_deref(),
                allow_buffer: body.allow_buffer,
            })
            .await;
        last = Some(resp.clone());
        results.push(send_result_json(resp, to));
    }
    if targets.len() == 1 {
        map_send_response(last.expect("at least one target"))
    } else {
        Json(json!({"ok": true, "results": results})).into_response()
    }
}

/// One multicast result entry (single targets use the full response shape).
pub(crate) fn send_result_json(resp: SendResponse, to: &str) -> Value {
    match &resp {
        SendResponse::Direct { message_id, stage } => json!({
            "ok": true,
            "to": to,
            "message_id": message_id,
            "delivery_stage": stage_code(stage),
        }),
        SendResponse::AcceptedUnconfirmed => json!({
            "ok": true,
            "to": to,
            "message_id": Value::Null,
            "delivery_stage": "accepted_unconfirmed",
        }),
        SendResponse::Buffered {
            entry_id,
            blocked_reason,
        } => json!({
            "ok": true,
            "to": to,
            "buffered": true,
            "entry_id": entry_id,
            "blocked_reason": blocked_reason_code(blocked_reason),
            "delivery_stage": "buffered",
        }),
        SendResponse::Refused { blocked_reason } => json!({
            "ok": false,
            "to": to,
            "error": "send refused (allow_buffer=false)",
            "blocked_reason": blocked_reason_code(blocked_reason),
        }),
        SendResponse::Replayed {
            stage: DeliveryStage::Discarded,
            buffered: false,
        } => json!({
            "ok": false,
            "to": to,
            "error": "request was previously refused or discarded",
            "deduplicated": true,
            "delivery_stage": "discarded",
        }),
        SendResponse::Replayed { stage, buffered } => json!({
            "ok": true,
            "to": to,
            "deduplicated": true,
            "buffered": buffered,
            "delivery_stage": stage_code(stage),
        }),
        SendResponse::Failed { error } => json!({
            "ok": false,
            "to": to,
            "error": error,
        }),
        SendResponse::IdempotencyConflict => json!({
            "ok": false,
            "to": to,
            "error": "request_id was already used with a different payload",
        }),
    }
}

fn split_targets(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// POST /api/v1/send/{image|video|file} — multipart OR JSON b64 body.
pub async fn send_media(
    State(state): State<SharedState>,
    scope: super::accounts::AccountScope,
    Path(kind): Path<String>,
    body: MediaBody,
) -> Response {
    let kind = match kind.as_str() {
        "image" => MediaKind::Image,
        "video" => MediaKind::Video,
        "file" => MediaKind::File,
        other => {
            return err_resp(StatusCode::NOT_FOUND, format!("no media kind '{other}'"));
        }
    };
    let payload = match body.0 {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    send_media_core(&state, kind, payload, None, scope.0.as_deref()).await
}

/// Media send core (shared with the MCP `send_media` tool, which passes no
/// account → default account). `voice` carries the yuuouu `/api/send_voice`
/// extras when `kind` is `Voice`; canonical media routes never set it.
pub(crate) async fn send_media_core(
    state: &SharedState,
    kind: MediaKind,
    payload: MediaPayload,
    voice: Option<super::super::engine::outbound::VoiceExtras>,
    account: Option<&str>,
) -> Response {
    let engine = match state.engine_or_resp(account) {
        Ok(e) => e,
        Err(resp) => return resp,
    };
    let cap = match kind {
        MediaKind::Image => IMAGE_MAX_BYTES,
        MediaKind::Video => VIDEO_MAX_BYTES,
        MediaKind::File => FILE_MAX_BYTES,
        // yuuouu voice caps: 64 B minimum, 10 MiB maximum.
        MediaKind::Voice => VOICE_MAX_BYTES,
    };
    if kind == MediaKind::Voice && payload.data.len() < VOICE_MIN_BYTES {
        return err_resp(
            StatusCode::BAD_REQUEST,
            "voice data too small (minimum 64 bytes)",
        );
    }
    if payload.data.len() > cap {
        return err_resp(
            StatusCode::BAD_REQUEST,
            format!(
                "{} exceeds the {} MiB cap",
                kind_word(kind),
                cap / (1024 * 1024)
            ),
        );
    }
    let targets = split_targets(&payload.to);
    if targets.is_empty() {
        return err_resp(StatusCode::BAD_REQUEST, "to is required");
    }
    let caption_rid = payload.request_id.as_ref().map(|r| format!("{r}-caption"));
    let mut results = Vec::new();
    let mut last = None;
    for target in &targets {
        let resp = engine
            .send_media(MediaSendRequest {
                to_query: target,
                source: "api",
                kind,
                data: &payload.data,
                file_name: payload.file_name.as_deref(),
                request_id: payload.request_id.as_deref(),
                allow_buffer: payload.allow_buffer,
                voice_extras: voice.clone(),
            })
            .await;
        last = Some(resp.clone());
        results.push(send_result_json(resp, target));
    }
    // An optional caption (files) rides as a separate text send.
    if let Some(text) = payload.text.filter(|t| !t.is_empty()) {
        for target in &targets {
            let _ = engine
                .send_text(SendRequest {
                    to_query: target,
                    text: &text,
                    source: "api",
                    request_id: caption_rid.as_deref(),
                    allow_buffer: payload.allow_buffer,
                })
                .await;
        }
    }
    if targets.len() == 1 {
        map_send_response(last.expect("at least one target"))
    } else {
        Json(json!({"ok": true, "results": results})).into_response()
    }
}

fn kind_word(kind: MediaKind) -> &'static str {
    match kind {
        MediaKind::Image => "image",
        MediaKind::Video => "video",
        MediaKind::File => "file",
        MediaKind::Voice => "voice",
    }
}

/// Either a multipart form or a JSON b64 body, normalized. `Err` carries the
/// ready-made error response.
pub struct MediaBody(Result<MediaPayload, Response>);

/// The normalized body fields.
pub(crate) struct MediaPayload {
    pub(crate) to: String,
    pub(crate) data: Vec<u8>,
    pub(crate) file_name: Option<String>,
    pub(crate) text: Option<String>,
    pub(crate) request_id: Option<String>,
    pub(crate) allow_buffer: bool,
}

impl<S: Send + Sync> FromRequest<S> for MediaBody {
    type Rejection = Response;

    async fn from_request(req: Request<axum::body::Body>, state: &S) -> Result<Self, Self::Rejection> {
        let content_type = req
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        if content_type.starts_with("multipart/form-data") {
            return multipart_body(req, state, String::new())
                .await
                .map(|p| MediaBody(Ok(p)));
        }
        json_body(req).await.map(|p| MediaBody(Ok(p)))
    }
}

/// JSON b64 shape: `{to, image_b64|video_b64|file_b64, file_name?, text?,
/// request_id?, allow_buffer?}` (compat also accepts the yuuouu
/// `image`/`video`/`file` keys).
pub(crate) async fn json_body(req: Request<axum::body::Body>) -> Result<MediaPayload, Response> {
    // Read at most the media cap + base64 expansion + JSON overhead
    // (B64_BODY_MAX_BYTES, shared with the MCP body limit).
    let bytes = match axum::body::to_bytes(req.into_body(), B64_BODY_MAX_BYTES).await {
        Ok(b) => b,
        Err(e) => return Err(err_resp(StatusCode::BAD_REQUEST, format!("unreadable body: {e}"))),
    };
    #[derive(Deserialize)]
    struct JsonMedia {
        #[serde(default)]
        to: String,
        #[serde(
            default,
            alias = "image_b64",
            alias = "video_b64",
            alias = "file_b64",
            // yuuouu compat keys (`/api/send_image` JSON style).
            alias = "image",
            alias = "video",
            alias = "file",
            alias = "b64"
        )]
        data_b64: Option<String>,
        #[serde(default, alias = "filename")]
        file_name: Option<String>,
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        request_id: Option<String>,
        #[serde(default = "default_true")]
        allow_buffer: bool,
    }
    let body: JsonMedia = match serde_json::from_slice(&bytes) {
        Ok(b) => b,
        Err(e) => return Err(err_resp(StatusCode::BAD_REQUEST, format!("invalid JSON: {e}"))),
    };
    let data = match body.data_b64.as_deref() {
        Some(b64) => match base64::engine::general_purpose::STANDARD.decode(b64.trim()) {
            Ok(d) => d,
            Err(e) => return Err(err_resp(StatusCode::BAD_REQUEST, format!("invalid base64: {e}"))),
        },
        None => {
            return Err(err_resp(
                StatusCode::BAD_REQUEST,
                "data_b64 (or image_b64/video_b64/file_b64) is required",
            ));
        }
    };
    Ok(MediaPayload {
        to: body.to,
        data,
        file_name: body.file_name,
        text: body.text,
        request_id: body.request_id,
        allow_buffer: body.allow_buffer,
    })
}

/// Streaming cap guard: append `chunk` unless it would push `buf` past
/// `cap` — an oversized upload is rejected BEFORE it is fully buffered.
fn push_capped(buf: &mut Vec<u8>, chunk: &[u8], cap: usize) -> Result<(), String> {
    if buf.len() + chunk.len() > cap {
        return Err(format!(
            "multipart media field exceeds the {} MiB cap",
            cap / (1024 * 1024)
        ));
    }
    buf.extend_from_slice(chunk);
    Ok(())
}

/// multipart `to`, `<kind>` (binary), optional `file_name`, `text`,
/// `request_id`, `allow_buffer` (§API). `to_fallback` covers the compat
/// raw/query style where the target rides on `?to=`; an empty result still
/// errors.
pub(crate) async fn multipart_body<S: Send + Sync>(
    req: Request<axum::body::Body>,
    state: &S,
    to_fallback: String,
) -> Result<MediaPayload, Response> {
    let mut multipart = match Multipart::from_request(req, state).await {
        Ok(m) => m,
        Err(e) => return Err(err_resp(StatusCode::BAD_REQUEST, format!("bad multipart: {e}"))),
    };
    let mut to = String::new();
    let mut data: Option<Vec<u8>> = None;
    let mut file_name: Option<String> = None;
    let mut text: Option<String> = None;
    let mut request_id: Option<String> = None;
    let mut allow_buffer = true;
    loop {
        let mut field = match multipart.next_field().await {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(e) => {
                return Err(err_resp(
                    StatusCode::BAD_REQUEST,
                    format!("bad multipart field: {e}"),
                ));
            }
        };
        let name = field.name().unwrap_or("").to_string();
        match name.as_str() {
            "to" => {
                to = field
                    .text()
                    .await
                    .map_err(|e| err_resp(StatusCode::BAD_REQUEST, format!("bad to field: {e}")))?;
            }
            "text" => {
                text = Some(field.text().await.unwrap_or_default());
            }
            "file_name" => {
                file_name = field.text().await.ok().filter(|s| !s.is_empty()).or(file_name);
            }
            "request_id" => {
                request_id = field.text().await.ok().filter(|s| !s.is_empty()).or(request_id);
            }
            "allow_buffer" => {
                allow_buffer = field.text().await.unwrap_or_default() != "false";
            }
            "image" | "video" | "file" | "data" => {
                if let Some(fname) = field.file_name() {
                    file_name = file_name.or_else(|| Some(fname.to_string()));
                }
                let mut buf = Vec::new();
                loop {
                    match field.chunk().await {
                        Ok(Some(chunk)) => {
                            // Cap while streaming at the binary media cap:
                            // reject BEFORE an oversized upload is fully
                            // buffered.
                            if let Err(e) = push_capped(&mut buf, &chunk, FILE_MAX_BYTES) {
                                return Err(err_resp(StatusCode::BAD_REQUEST, e));
                            }
                        }
                        Ok(None) => break,
                        Err(e) => {
                            return Err(err_resp(
                                StatusCode::BAD_REQUEST,
                                format!("bad multipart data: {e}"),
                            ));
                        }
                    }
                }
                data = Some(buf);
            }
            _ => {} // unknown fields ignored (tolerant parsing)
        }
    }
    if to.is_empty() {
        to = to_fallback;
    }
    if to.is_empty() {
        return Err(err_resp(StatusCode::BAD_REQUEST, "to is required"));
    }
    match data {
        Some(data) => Ok(MediaPayload {
            to,
            data,
            file_name,
            text,
            request_id,
            allow_buffer,
        }),
        None => Err(err_resp(
            StatusCode::BAD_REQUEST,
            "a binary field (image|video|file) is required",
        )),
    }
}

/// POST /api/v1/send/voice — the documented reality (§API): static 400.
pub async fn voice_dropped() -> Response {
    err_resp(
        StatusCode::BAD_REQUEST,
        "outbound voice is dropped by iLink upstream",
    )
}

#[derive(Deserialize)]
pub struct TypingBody {
    pub to: String,
    /// "start" (default) | "stop".
    #[serde(default)]
    pub state: Option<String>,
}

/// POST /api/v1/typing — best-effort indicator (failures surface, no retry).
pub async fn typing(
    State(state): State<SharedState>,
    scope: super::accounts::AccountScope,
    Json(body): Json<TypingBody>,
) -> Response {
    typing_core(&state, body, scope.0.as_deref()).await
}

/// Typing core (shared with the MCP `send_typing` tool, which passes no
/// account → default account).
pub(crate) async fn typing_core(
    state: &SharedState,
    body: TypingBody,
    account: Option<&str>,
) -> Response {
    let engine = match state.engine_or_resp(account) {
        Ok(e) => e,
        Err(resp) => return resp,
    };
    let typing_state = match body.state.as_deref().unwrap_or("start") {
        "start" => TypingState::Start,
        "stop" => TypingState::Stop,
        other => {
            return err_resp(
                StatusCode::BAD_REQUEST,
                format!("invalid state '{other}' (want start|stop)"),
            );
        }
    };
    let user_id = match engine.contacts.find_to(&body.to) {
        Ok(id) => id,
        Err(e) => return err_resp(StatusCode::BAD_REQUEST, e),
    };
    let ctx = engine
        .contacts
        .get(&user_id)
        .and_then(|c| c.last_context_token);
    match send_typing(
        &*engine.transport,
        &engine.headers,
        &engine.typing,
        &user_id,
        ctx.as_deref(),
        typing_state,
    )
    .await
    {
        Ok(()) => Json(json!({
            "ok": true,
            "to": user_id,
            "state": body.state.as_deref().unwrap_or("start"),
        }))
        .into_response(),
        Err(e) => err_resp(StatusCode::BAD_GATEWAY, e),
    }
}

#[derive(Deserialize)]
pub struct PullBody {
    pub to: String,
}

/// POST /api/v1/pull — flush one contact's buffered queue now; every flushed
/// message reports its per-entry delivery stage (§Delivery).
/// Core shared with the MCP `flush_pending` tool.
pub async fn pull(
    State(state): State<SharedState>,
    scope: super::accounts::AccountScope,
    Json(body): Json<PullBody>,
) -> Response {
    pull_core(&state, body, scope.0.as_deref()).await
}

pub(crate) async fn pull_core(state: &SharedState, body: PullBody, account: Option<&str>) -> Response {
    let engine = match state.engine_or_resp(account) {
        Ok(e) => e,
        Err(resp) => return resp,
    };
    let user_id = match engine.contacts.find_to(&body.to) {
        Ok(id) => id,
        Err(e) => return err_resp(StatusCode::BAD_REQUEST, e),
    };
    let report = engine.flush_contact(&user_id).await;
    let flushed: Vec<Value> = report
        .flushed
        .iter()
        .map(|(entry_id, message_id)| {
            json!({
                "entry_id": entry_id,
                "message_id": message_id,
                "delivery_stage": engine.gate.stage_of(entry_id).as_ref().map(stage_code).unwrap_or_else(|| "pulled".into()),
                "stage": engine.gate.stage_of(entry_id).as_ref().map(stage_detail).unwrap_or(Value::Null),
            })
        })
        .collect();
    Json(json!({
        "ok": true,
        "to": user_id,
        "flushed": flushed,
        "stopped_reason": report.stopped_reason.as_ref().map(stop_reason_code),
    }))
    .into_response()
}

fn stop_reason_code(stop: &FlushStop) -> String {
    match stop {
        FlushStop::Budget => "budget",
        FlushStop::Uncertain => "uncertain",
        FlushStop::ApiLimit => "api_limit",
        FlushStop::Quota10 => "quota_10",
        FlushStop::Failed(_) => "failed",
        FlushStop::QueueEmpty => "queue_empty",
    }
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::super::testutil::{
        bearer, build_engine, set_engine, spawn_app, test_state, TestClient, TEST_TOKEN,
    };
    use super::*;
    use bytes::Bytes;
    use serde_json::json;

    /// Engine + a contact ("Alice" → user-1) ready to send. No poll loop
    /// spawned (scripts cannot be raced by a background getupdates).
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
            .on_inbound("user-1", Some("Alice"), None, Some("ctx-tok"))
            .expect("seed contact");
        let addr = spawn_app(state.clone()).await;
        (state, dir, fake, TestClient::new(addr))
    }

    fn sendmessage_ok(id: u64) -> serde_json::Value {
        json!({"ret":0, "message_id": id})
    }

    #[tokio::test]
    async fn send_direct_ok_maps_stage() {
        let (_state, dir, fake, client) = app_with_contact().await;
        fake.push_json(200, &sendmessage_ok(42));
        let r = client
            .post_json("/api/v1/send", Some(TEST_TOKEN), json!({"to":"Alice","text":"hi"}))
            .await;
        assert_eq!(r.status, 200);
        let b = r.json();
        assert_eq!(b["ok"], true);
        assert_eq!(b["message_id"], 42);
        assert_eq!(b["delivery_stage"], "direct");
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn send_unknown_contact_is_502() {
        let (_state, dir, _fake, client) = app_with_contact().await;
        let r = client
            .post_json(
                "/api/v1/send",
                Some(TEST_TOKEN),
                json!({"to":"nobody","text":"hi"}),
            )
            .await;
        assert_eq!(r.status, 502);
        assert_eq!(r.json()["ok"], false);
        assert!(r.json()["error"].as_str().unwrap_or("").contains("contact not found"));
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn buffered_send_is_http_200() {
        let (state, dir, _fake, client) = app_with_contact().await;
        let engine = state.engine().expect("engine");
        engine
            .contacts
            .record_sends("user-1", crate::store::contacts::DeliveryStatus::Normal, 10)
            .expect("counter");
        let r = client
            .post_json("/api/v1/send", Some(TEST_TOKEN), json!({"to":"user-1","text":"hi"}))
            .await;
        assert_eq!(r.status, 200);
        let b = r.json();
        assert_eq!(b["ok"], true);
        assert_eq!(b["buffered"], true);
        assert_eq!(b["blocked_reason"], "quota_10");
        assert_eq!(b["delivery_stage"], "buffered");
        assert!(b["entry_id"].is_string());
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn allow_buffer_false_is_http_400() {
        let (state, dir, _fake, client) = app_with_contact().await;
        let engine = state.engine().expect("engine");
        engine
            .contacts
            .record_sends("user-1", crate::store::contacts::DeliveryStatus::Normal, 10)
            .expect("counter");
        let r = client
            .post_json(
                "/api/v1/send",
                Some(TEST_TOKEN),
                json!({"to":"user-1","text":"hi","allow_buffer":false}),
            )
            .await;
        assert_eq!(r.status, 400);
        let b = r.json();
        assert_eq!(b["ok"], false);
        assert_eq!(b["blocked_reason"], "quota_10");
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn replayed_refused_request_stays_400() {
        let (state, dir, _fake, client) = app_with_contact().await;
        let engine = state.engine().expect("engine");
        engine
            .contacts
            .record_sends("user-1", crate::store::contacts::DeliveryStatus::Normal, 10)
            .expect("counter");
        let body = json!({"to":"user-1","text":"hi","allow_buffer":false,"request_id":"r-refused"});
        let first = client.post_json("/api/v1/send", Some(TEST_TOKEN), body.clone()).await;
        assert_eq!(first.status, 400);
        // The replay must NOT present as ok:true with a discarded stage.
        let replay = client.post_json("/api/v1/send", Some(TEST_TOKEN), body).await;
        assert_eq!(replay.status, 400);
        let b = replay.json();
        assert_eq!(b["ok"], false);
        assert_eq!(b["deduplicated"], true);
        assert_eq!(b["delivery_stage"], "discarded");
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn request_id_replay_and_conflict() {
        let (_state, dir, fake, client) = app_with_contact().await;
        fake.push_json(200, &sendmessage_ok(7));
        let body = json!({"to":"user-1","text":"again","request_id":"r1"});
        let first = client.post_json("/api/v1/send", Some(TEST_TOKEN), body.clone()).await;
        assert_eq!(first.status, 200);
        assert_eq!(first.json()["message_id"], 7);
        // Same request_id + same payload → replayed, no upstream call.
        let replay = client.post_json("/api/v1/send", Some(TEST_TOKEN), body).await;
        assert_eq!(replay.status, 200);
        let b = replay.json();
        assert_eq!(b["ok"], true);
        assert_eq!(b["deduplicated"], true);
        assert_eq!(b["message_id"], 7);
        // Same request_id + different payload → conflict.
        let r = client
            .post_json(
                "/api/v1/send",
                Some(TEST_TOKEN),
                json!({"to":"user-1","text":"DIFFERENT","request_id":"r1"}),
            )
            .await;
        assert_eq!(r.status, 409);
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn multicast_comma_list_returns_results_array() {
        let (_state, dir, fake, client) = app_with_contact().await;
        {
            let engine = _state.engine().expect("engine");
            engine
                .contacts
                .on_inbound("user-2", Some("Bob"), None, Some("ctx-2"))
                .expect("seed");
        }
        fake.push_json(200, &sendmessage_ok(1));
        fake.push_json(200, &sendmessage_ok(2));
        let r = client
            .post_json(
                "/api/v1/send",
                Some(TEST_TOKEN),
                json!({"to":"Alice, Bob","text":"hello both"}),
            )
            .await;
        assert_eq!(r.status, 200);
        let b = r.json();
        assert_eq!(b["ok"], true);
        let results = b["results"].as_array().expect("results array");
        assert_eq!(results.len(), 2);
        assert_eq!(results[0]["to"], "Alice");
        assert_eq!(results[1]["to"], "Bob");
        assert_eq!(results[0]["message_id"], 1);
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn typing_start_then_stop() {
        let (_state, dir, fake, client) = app_with_contact().await;
        fake.push_json(200, &json!({"ret":0,"typing_ticket":"tkt-1"}));
        fake.push_json(200, &json!({"ret":0}));
        fake.push_json(200, &json!({"ret":0}));
        let r = client
            .post_json("/api/v1/typing", Some(TEST_TOKEN), json!({"to":"Alice"}))
            .await;
        assert_eq!(r.status, 200);
        assert_eq!(r.json()["state"], "start");
        let r = client
            .post_json(
                "/api/v1/typing",
                Some(TEST_TOKEN),
                json!({"to":"user-1","state":"stop"}),
            )
            .await;
        assert_eq!(r.status, 200);
        let bad = client
            .post_json(
                "/api/v1/typing",
                Some(TEST_TOKEN),
                json!({"to":"user-1","state":"wiggle"}),
            )
            .await;
        assert_eq!(bad.status, 400);
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn pull_flushes_buffered_and_reports_stages() {
        let (_state, dir, fake, client) = app_with_contact().await;
        let state = _state;
        let engine = state.engine().expect("engine");
        engine
            .contacts
            .record_sends("user-1", crate::store::contacts::DeliveryStatus::Normal, 10)
            .expect("counter");
        let r = client
            .post_json("/api/v1/send", Some(TEST_TOKEN), json!({"to":"user-1","text":"queued"}))
            .await;
        assert_eq!(r.json()["buffered"], true);
        // An inbound reply resets the counter, then pull flushes.
        engine
            .contacts
            .on_inbound("user-1", Some("Alice"), None, Some("ctx-2"))
            .expect("inbound");
        fake.push_json(200, &sendmessage_ok(99));
        let r = client
            .post_json("/api/v1/pull", Some(TEST_TOKEN), json!({"to":"user-1"}))
            .await;
        assert_eq!(r.status, 200);
        let b = r.json();
        assert_eq!(b["ok"], true);
        assert_eq!(b["to"], "user-1");
        let flushed = b["flushed"].as_array().expect("flushed");
        assert_eq!(flushed.len(), 1);
        assert_eq!(flushed[0]["message_id"], 99);
        assert_eq!(flushed[0]["delivery_stage"], "pulled");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn multipart_streaming_guard_caps_before_full_buffer() {
        // The guard mechanics with a small stand-in cap (production passes
        // FILE_MAX_BYTES): the offending chunk is rejected before it is
        // buffered.
        let mut buf = Vec::new();
        let cap = 16;
        assert!(push_capped(&mut buf, &[7u8; 10], cap).is_ok());
        assert_eq!(buf.len(), 10);
        assert!(push_capped(&mut buf, &[0u8; 7], cap).is_err());
        assert_eq!(buf.len(), 10, "nothing past the cap was buffered");
        assert!(push_capped(&mut buf, &[1u8; 6], cap).is_ok());
        assert_eq!(buf.len(), 16);
    }

    #[tokio::test]
    async fn buffered_media_fails_honestly_and_queues_nothing() {
        let (state, dir, _fake, client) = app_with_contact().await;
        let engine = state.engine().expect("engine");
        engine
            .contacts
            .record_sends("user-1", crate::store::contacts::DeliveryStatus::Normal, 10)
            .expect("counter");
        // Quota exhausted (Buffer decision): the media send fails with 502
        // even with allow_buffer on — bytes-less media pendings would wedge
        // the flush queue.
        let b64 = base64::engine::general_purpose::STANDARD.encode(b"tiny");
        let r = client
            .post_json(
                "/api/v1/send/image",
                Some(TEST_TOKEN),
                json!({"to":"user-1","image_b64": b64, "file_name":"a.png"}),
            )
            .await;
        assert_eq!(r.status, 502);
        assert_eq!(r.json()["ok"], false);
        assert!(
            r.json()["error"]
                .as_str()
                .unwrap_or("")
                .contains("media cannot be buffered"),
            "{}",
            r.json()["error"]
        );
        // allow_buffer=false gets the same honest 502 (not a 400 refusal).
        let r = client
            .post_json(
                "/api/v1/send/image",
                Some(TEST_TOKEN),
                json!({"to":"user-1","image_b64": b64, "allow_buffer": false}),
            )
            .await;
        assert_eq!(r.status, 502);
        assert_eq!(r.json()["ok"], false);
        // The pending queue has no entry: pull reports an empty queue.
        let r = client
            .post_json("/api/v1/pull", Some(TEST_TOKEN), json!({"to":"Alice"}))
            .await;
        assert_eq!(r.status, 200);
        assert_eq!(r.json()["stopped_reason"], "queue_empty");
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn pull_unknown_contact_400_and_empty_queue() {
        let (_state, dir, _fake, client) = app_with_contact().await;
        let r = client
            .post_json("/api/v1/pull", Some(TEST_TOKEN), json!({"to":"ghost"}))
            .await;
        assert_eq!(r.status, 400);
        let r = client
            .post_json("/api/v1/pull", Some(TEST_TOKEN), json!({"to":"Alice"}))
            .await;
        assert_eq!(r.status, 200);
        let b = r.json();
        assert_eq!(b["flushed"].as_array().unwrap().len(), 0);
        assert_eq!(b["stopped_reason"], "queue_empty");
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn voice_is_a_static_400() {
        let (_state, dir, _fake, client) = app_with_contact().await;
        let r = client
            .send(
                axum::http::Method::POST,
                "/api/v1/send/voice",
                bearer(),
                Some(Bytes::from_static(b"{}")),
            )
            .await;
        assert_eq!(r.status, 400);
        assert_eq!(
            r.json()["error"],
            "outbound voice is dropped by iLink upstream"
        );
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn send_without_engine_is_503() {
        let (state, dir, _fake) = test_state("");
        let addr = spawn_app(state).await;
        let client = TestClient::new(addr);
        let r = client
            .post_json("/api/v1/send", Some(TEST_TOKEN), json!({"to":"x","text":"y"}))
            .await;
        assert_eq!(r.status, 503);
        assert_eq!(r.json()["error"], "not logged in");
        std::fs::remove_dir_all(dir).ok();
    }

    // ---- media endpoints ----

    fn script_media_upload(fake: &std::sync::Arc<crate::ilink::testutil::FakeTransport>, message_id: u64) {
        fake.push_json(
            200,
            &json!({"ret":0, "upload_param":"up-1", "thumb_upload_param":"th-1"}),
        );
        fake.push_response(
            200,
            vec![("x-encrypted-param".to_string(), "dl-1".to_string())],
            b"cdn-ack",
        );
        fake.push_json(200, &sendmessage_ok(message_id));
    }

    #[tokio::test]
    async fn media_json_b64_direct_send() {
        let (_state, dir, fake, client) = app_with_contact().await;
        script_media_upload(&fake, 55);
        let png = vec![0x89u8, b'P', b'N', b'G', 1, 2, 3, 4];
        let r = client
            .post_json(
                "/api/v1/send/image",
                Some(TEST_TOKEN),
                json!({
                    "to": "user-1",
                    "image_b64": base64_png(&png),
                    "file_name": "pic.png",
                }),
            )
            .await;
        assert_eq!(r.status, 200);
        let b = r.json();
        assert_eq!(b["ok"], true, "body: {b}");
        assert_eq!(b["message_id"], 55);
        assert_eq!(b["delivery_stage"], "direct");
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn media_over_cap_is_400() {
        let (_state, dir, _fake, client) = app_with_contact().await;
        let big = vec![0u8; 10 * 1024 * 1024 + 1];
        let r = client
            .post_json(
                "/api/v1/send/image",
                Some(TEST_TOKEN),
                json!({"to":"user-1","image_b64": base64_png(&big)}),
            )
            .await;
        assert_eq!(r.status, 400);
        assert!(r.json()["error"].as_str().unwrap_or("").contains("10 MiB"));
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn media_multipart_direct_send_with_filename() {
        let (_state, dir, fake, client) = app_with_contact().await;
        script_media_upload(&fake, 66);
        let boundary = "wxbrboundary42";
        let mut body: Vec<u8> = Vec::new();
        body.extend_from_slice(
            format!(
                "--{boundary}\r\ncontent-disposition: form-data; name=\"to\"\r\n\r\nAlice\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(
            format!(
                "--{boundary}\r\ncontent-disposition: form-data; name=\"image\"; filename=\"cat.jpg\"\r\ncontent-type: image/jpeg\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(b"jpegbytes");
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let r = client
            .send(
                axum::http::Method::POST,
                "/api/v1/send/image",
                vec![
                    (
                        "content-type".to_string(),
                        format!("multipart/form-data; boundary={boundary}"),
                    ),
                    ("authorization".to_string(), format!("Bearer {TEST_TOKEN}")),
                ],
                Some(Bytes::from(body)),
            )
            .await;
        assert_eq!(r.status, 200);
        let b = r.json();
        assert_eq!(b["ok"], true, "body: {b}");
        assert_eq!(b["message_id"], 66);
        std::fs::remove_dir_all(dir).ok();
    }

    fn base64_png(data: &[u8]) -> String {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(data)
    }
}

