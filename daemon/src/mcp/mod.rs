//! MCP (Model Context Protocol) server for downstream agents — Phase 3b.
//!
//! A hand-rolled JSON-RPC 2.0 surface on the existing axum stack (zero new
//! dependencies, house rule) speaking the MCP Streamable HTTP transport in
//! stateless mode:
//!
//! - `POST /mcp` with a single JSON-RPC message → one `application/json`
//!   response (batches were removed from the spec and are rejected). The
//!   body is capped at the same worst-case `send_media` payload the REST
//!   b64 path accepts (`api::send::B64_BODY_MAX_BYTES`); oversized requests
//!   get a JSON-RPC error envelope, not a bare 413.
//! - Notifications (messages without an id) → `202 Accepted`, no body.
//! - `GET /mcp` → `405` (no server-initiated SSE stream; agents poll
//!   `get_messages` instead). Same for `DELETE` (no sessions to end).
//!
//! Authentication is a dedicated bearer token (`WECHAT_MCP_TOKEN` /
//! `data_dir/mcp-token`, distinct from the REST API token), accepted via
//! `Authorization: Bearer`, `X-Api-Token` or `?token=` and compared in
//! constant time. Access is further narrowed by an optional CIDR list and
//! the [`perm::Permissions`] gate, which hides tools from `tools/list` and
//! rejects calls to anything not exposed.
//!
//! Mounting (Phase 3): serve with
//! `axum::serve(listener.into_make_service_with_connect_info::<SocketAddr>())`
//! and merge this router into the API router — the CIDR check reads the
//! peer address from `ConnectInfo`.

pub mod context;
pub mod perm;
pub mod tools;

use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;

use axum::Json;
use axum::extract::{ConnectInfo, RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::Sha256;

use crate::config::Config;
use perm::Permissions;

/// MCP protocol versions this server negotiates (newest last). `initialize`
/// echoes the client's requested version when we support it, otherwise the
/// newest entry.
pub const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-11-25"];

/// JSON-RPC error codes used here.
const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

/// What the MCP layer needs from the rest of the daemon. Implemented by the
/// Phase 3 `AppState` (backed by the engine, iLink login flows and stores);
/// tests inject a recording fake. Only permitted tool names ever reach
/// `call` — implementors need no permission checks of their own.
pub trait McpContext: Send + Sync + 'static {
    fn call(
        &self,
        tool: &str,
        args: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send>>;
}

/// Shared MCP state: resolved token, permission set and CIDR list.
pub struct McpState<C: McpContext> {
    pub ctx: Arc<C>,
    pub token: String,
    pub perms: Permissions,
    /// CIDR allow-list pre-resolved from the config (MCP-specific list,
    /// falling back to the global API list); empty = unrestricted.
    pub cidrs: Vec<(IpAddr, u8)>,
}

impl<C: McpContext> Clone for McpState<C> {
    fn clone(&self) -> Self {
        Self {
            ctx: self.ctx.clone(),
            token: self.token.clone(),
            perms: self.perms.clone(),
            cidrs: self.cidrs.clone(),
        }
    }
}

impl<C: McpContext> McpState<C> {
    /// Builds the state from config: token via `resolve_mcp_token`,
    /// permissions from preset/allow-list, CIDRs via `mcp_allowed_cidrs`.
    pub fn from_config(cfg: &Config, ctx: Arc<C>) -> Result<Self, String> {
        Ok(Self {
            ctx,
            token: cfg.resolve_mcp_token()?,
            perms: Permissions::from_config(&cfg.mcp_preset, &cfg.mcp_tools)?,
            cidrs: if cfg.mcp_allowed_cidrs.is_empty() {
                cfg.allowed_cidrs.clone()
            } else {
                cfg.mcp_allowed_cidrs.clone()
            },
        })
    }
}

/// The MCP router (`POST /mcp`, plus 405s for GET/DELETE). Merge into the
/// Phase 3 API router; serve with connect info so the CIDR gate sees the
/// peer address.
pub fn router<C: McpContext>(state: McpState<C>) -> axum::Router {
    axum::Router::new()
        .route("/mcp", post(handle_post::<C>).get(mcp_get).delete(mcp_get))
        .with_state(state)
}

/// 405: stateless server — no SSE stream to subscribe to, no sessions to
/// end. Agents poll `get_messages` for new journal entries.
async fn mcp_get() -> StatusCode {
    StatusCode::METHOD_NOT_ALLOWED
}

/// Constant-time token comparison: HMAC both sides under a fixed key and
/// `verify_slice` the fixed-length digests (input length never leaks; the
/// comparison inside verify_slice is constant-time).
fn ct_eq(a: &str, b: &str) -> bool {
    const KEY: &[u8] = b"wechatbridge-mcp-ct-eq";
    let mut mac = Hmac::<Sha256>::new_from_slice(KEY).expect("fixed key");
    mac.update(a.as_bytes());
    let tag = mac.finalize().into_bytes();
    let mut mac = Hmac::<Sha256>::new_from_slice(KEY).expect("fixed key");
    mac.update(b.as_bytes());
    mac.verify_slice(&tag).is_ok()
}

/// Bearer token from `Authorization`, `X-Api-Token` or `?token=` — the same
/// three locations and the same case-insensitive `bearer ` prefix the REST
/// API accepts (shared helper; constant-time compare unchanged).
fn supplied_token(headers: &HeaderMap, query: Option<&str>) -> Option<String> {
    if let Some(v) = headers.get("authorization").and_then(|v| v.to_str().ok())
        && let Some(token) = crate::api::auth::bearer_token(v)
    {
        return Some(token.trim().to_string());
    }
    if let Some(v) = headers.get("x-api-token").and_then(|v| v.to_str().ok()) {
        return Some(v.trim().to_string());
    }
    query.and_then(|q| {
        q.split('&').find_map(|pair| {
            let (k, v) = pair.split_once('=')?;
            (k == "token" && !v.is_empty()).then(|| v.to_string())
        })
    })
}

fn cidr_ok(cidrs: &[(IpAddr, u8)], ip: IpAddr) -> bool {
    if cidrs.is_empty() {
        return true;
    }
    cidrs.iter().any(|(base, bits)| match (base, ip) {
        (IpAddr::V4(b), IpAddr::V4(i)) => {
            let b = u32::from(*b);
            let i = u32::from(i);
            let mask = if *bits == 0 { 0 } else { u32::MAX << (32 - *bits) };
            b & mask == i & mask
        }
        (IpAddr::V6(b), IpAddr::V6(i)) => {
            let b = u128::from(*b);
            let i = u128::from(i);
            let mask = if *bits == 0 { 0 } else { u128::MAX << (128 - *bits) };
            b & mask == i & mask
        }
        _ => false,
    })
}

/// A JSON-RPC id: string, number or null — anything else is malformed.
fn valid_id(v: &Value) -> bool {
    v.is_string() || v.is_number() || v.is_null()
}

fn error_response(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {"code": code, "message": message}
    })
}

fn result_response(id: Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

/// MCP CallToolResult wrapping plain text content.
fn tool_result(text: String, is_error: bool) -> Value {
    json!({"content": [{"type": "text", "text": text}], "isError": is_error})
}

/// Outcome of routing one parsed JSON-RPC message.
enum Action {
    /// Send this response with 200.
    Respond(Value),
    /// Notification (or unanswerable message): 202, no body.
    Accepted,
    /// `tools/call` to run through the context (permission gate passed).
    /// `notify` = the call arrived without an id: execute, then 202.
    ToolCall {
        id: Value,
        name: String,
        args: Value,
        notify: bool,
    },
}

/// Routes one parsed JSON-RPC message to its [`Action`]. The async tool
/// execution happens in [`handle_post`] so this stays synchronous.
fn route_message<C: McpContext>(state: &McpState<C>, msg: &Value) -> Action {
    let id_field = msg.get("id").cloned();
    let id_ok = id_field.as_ref().is_none_or(valid_id);

    if msg.get("jsonrpc").and_then(Value::as_str) != Some("2.0") || !id_ok {
        // Malformed envelope: answer with id null when the caller sent an
        // id-shaped message, otherwise it is a notification → 202.
        let looks_like_request =
            id_field.as_ref().is_some_and(valid_id) && msg.get("method").is_some();
        if looks_like_request {
            return Action::Respond(error_response(
                Value::Null,
                INVALID_REQUEST,
                "jsonrpc must be \"2.0\" and id must be a string, number or null",
            ));
        }
        return Action::Accepted;
    }

    let id = id_field.unwrap_or(Value::Null);
    let has_id = msg.get("id").is_some();
    let Some(method) = msg.get("method").and_then(Value::as_str) else {
        if has_id {
            return Action::Respond(error_response(id, INVALID_REQUEST, "missing method"));
        }
        return Action::Accepted;
    };
    let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));

    // Notifications (no id): JSON-RPC semantics — run side effects, never
    // respond. `initialize` without an id is meaningless; ignore it.
    if !has_id {
        if method == "tools/call" {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            if state.perms.allows(name) {
                let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
                return Action::ToolCall {
                    id: Value::Null,
                    name: name.to_string(),
                    args,
                    notify: true,
                };
            }
        }
        return Action::Accepted;
    }

    match method {
        "initialize" => {
            let requested = params.get("protocolVersion").and_then(Value::as_str);
            let version = requested
                .and_then(|v| SUPPORTED_PROTOCOL_VERSIONS.iter().find(|s| **s == v).copied())
                .unwrap_or_else(|| SUPPORTED_PROTOCOL_VERSIONS[SUPPORTED_PROTOCOL_VERSIONS.len() - 1]);
            Action::Respond(result_response(
                id,
                json!({
                    "protocolVersion": version,
                    "capabilities": {"tools": {"listChanged": false}},
                    "serverInfo": {
                        "name": "wechatbridge",
                        "title": "os-wechat-bridge MCP",
                        "version": env!("CARGO_PKG_VERSION")
                    },
                    "instructions": "WeChat bridge: read status/contacts/history, send \
                                     messages, and (if permitted) drive QR login. \
                                     Delivery honours the 10-message reply limit."
                }),
            ))
        }
        "ping" => Action::Respond(result_response(id, json!({}))),
        "tools/list" => {
            let list: Vec<Value> = state
                .perms
                .visible_tools()
                .iter()
                .map(|t| {
                    json!({
                        "name": t.name,
                        "description": t.description,
                        "inputSchema": t.input_schema,
                    })
                })
                .collect();
            Action::Respond(result_response(id, json!({"tools": list})))
        }
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            if !state.perms.allows(name) {
                // Deliberately vague: hidden tools must be indistinguishable
                // from typos (nothing here reveals what *is* exposed).
                return Action::Respond(error_response(
                    id,
                    INVALID_PARAMS,
                    "unknown or not permitted tool",
                ));
            }
            let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            Action::ToolCall { id, name: name.to_string(), args, notify: false }
        }
        _ => Action::Respond(error_response(id, METHOD_NOT_FOUND, "method not found")),
    }
}

/// JSON-RPC-shaped 413: `INVALID_REQUEST` (-32600) — the request object
/// itself is oversized; `PARSE_ERROR` stays reserved for malformed JSON.
fn body_too_large(limit: usize) -> Response {
    (
        StatusCode::PAYLOAD_TOO_LARGE,
        Json(error_response(
            Value::Null,
            INVALID_REQUEST,
            &format!("request body exceeds the {} MiB limit", limit / (1024 * 1024)),
        )),
    )
        .into_response()
}

async fn handle_post<C: McpContext>(
    State(state): State<McpState<C>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
    body: axum::body::Body,
) -> Response {
    // Auth first: CIDR, then token.
    if !cidr_ok(&state.cidrs, peer.ip()) {
        return (StatusCode::FORBIDDEN, Json(json!({"error": "forbidden"}))).into_response();
    }
    match supplied_token(&headers, query.as_deref()) {
        Some(t) if ct_eq(&t, &state.token) => {}
        _ => {
            let mut resp =
                (StatusCode::UNAUTHORIZED, Json(json!({"error": "unauthorized"}))).into_response();
            resp.headers_mut().insert(
                http::header::WWW_AUTHENTICATE,
                http::HeaderValue::from_static("Bearer"),
            );
            return resp;
        }
    }

    // Body cap, shared with the REST b64 media path
    // (crate::api::send::B64_BODY_MAX_BYTES: 100 MiB media + base64
    // expansion + JSON overhead — axum's 2 MB default would reject any
    // real media send). Enforced here instead of a DefaultBodyLimit layer:
    // a layer rejects inside the body extractor with a plain-text 413, so
    // the handler does the check to keep the error JSON-RPC shaped.
    let limit = crate::api::send::B64_BODY_MAX_BYTES;
    if headers
        .get(http::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<usize>().ok())
        .is_some_and(|len| len > limit)
    {
        return body_too_large(limit);
    }
    let body = match axum::body::to_bytes(body, limit).await {
        Ok(b) => b,
        Err(_) => return body_too_large(limit),
    };

    let msg: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(error_response(Value::Null, PARSE_ERROR, &format!("parse error: {e}"))),
            )
                .into_response();
        }
    };
    // Batches were removed from the Streamable HTTP spec (2025-06-18): one
    // message per POST.
    if msg.is_array() {
        return (
            StatusCode::BAD_REQUEST,
            Json(error_response(Value::Null, INVALID_REQUEST, "batched requests are not supported")),
        )
            .into_response();
    }
    if !msg.is_object() {
        return (
            StatusCode::BAD_REQUEST,
            Json(error_response(Value::Null, INVALID_REQUEST, "expected a JSON-RPC message object")),
        )
            .into_response();
    }

    match route_message(&state, &msg) {
        Action::Respond(resp) => (StatusCode::OK, Json(resp)).into_response(),
        Action::Accepted => StatusCode::ACCEPTED.into_response(),
        Action::ToolCall { id, name, args, notify } => {
            let outcome = state.ctx.call(&name, args).await;
            if notify {
                return StatusCode::ACCEPTED.into_response();
            }
            let resp = match outcome {
                Ok(v) => {
                    let text = serde_json::to_string_pretty(&v)
                        .unwrap_or_else(|e| format!("{{\"error\":\"unserializable result: {e}\"}}"));
                    result_response(id, tool_result(text, false))
                }
                Err(e) => result_response(id, tool_result(e, true)),
            };
            (StatusCode::OK, Json(resp)).into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use perm::Permissions;
    use std::sync::Mutex;
    use tower::ServiceExt;

    const TOKEN: &str = "test-token-0123456789abcdef";

    #[derive(Default)]
    struct TestCtx {
        calls: Mutex<Vec<(String, Value)>>,
        fail: bool,
    }

    impl McpContext for TestCtx {
        fn call(
            &self,
            tool: &str,
            args: Value,
        ) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send>> {
            self.calls.lock().unwrap().push((tool.to_string(), args.clone()));
            let fail = self.fail;
            let tool = tool.to_string();
            Box::pin(async move {
                if fail {
                    Err("upstream said no".into())
                } else {
                    Ok(json!({"ok": true, "tool": tool, "args": args}))
                }
            })
        }
    }

    fn state_with(perms: Permissions, cidrs: Vec<(IpAddr, u8)>, fail: bool) -> McpState<TestCtx> {
        McpState {
            ctx: Arc::new(TestCtx { calls: Mutex::new(Vec::new()), fail }),
            token: TOKEN.into(),
            perms,
            cidrs,
        }
    }

    fn full_state() -> McpState<TestCtx> {
        state_with(Permissions::from_config("full", &[]).unwrap(), Vec::new(), false)
    }

    fn loopback_peer() -> ConnectInfo<SocketAddr> {
        ConnectInfo("127.0.0.1:5000".parse().unwrap())
    }

    async fn post_json<C: McpContext>(
        state: &McpState<C>,
        headers: &[(&str, &str)],
        query: Option<&str>,
        body: &str,
        peer: Option<ConnectInfo<SocketAddr>>,
    ) -> Response {
        let app = router(state.clone());
        let mut builder = Request::builder()
            .method("POST")
            .uri(match query {
                Some(q) => format!("/mcp?{q}"),
                None => "/mcp".to_string(),
            })
            .header("content-type", "application/json");
        for (k, v) in headers {
            builder = builder.header(*k, *v);
        }
        let mut req = builder.body(Body::from(body.to_string())).unwrap();
        req.extensions_mut().insert(peer.unwrap_or_else(loopback_peer));
        app.oneshot(req).await.unwrap()
    }

    async fn post_authorized<C: McpContext>(
        state: &McpState<C>,
        body: &str,
    ) -> Response {
        post_json(
            state,
            &[("authorization", &format!("Bearer {TOKEN}"))],
            None,
            body,
            None,
        )
        .await
    }

    async fn body_value(resp: Response) -> Value {
        let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    }

    fn initialize_msg(version: Option<&str>) -> String {
        let v = version.map(|v| json!({ "protocolVersion": v })).unwrap_or(json!({}));
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": v
        })
        .to_string()
    }

    #[tokio::test]
    async fn send_media_b64_within_body_limit_succeeds() {
        use base64::Engine as _;
        // 12 MiB of base64 (9 MiB binary): far above axum's 2 MB default
        // body limit, well inside the shared 100 MiB + b64 cap. The mock
        // context proves the happy path runs.
        let b64 = base64::engine::general_purpose::STANDARD.encode(vec![0u8; 9 * 1024 * 1024]);
        let msg = json!({
            "jsonrpc": "2.0", "id": 5, "method": "tools/call",
            "params": {"name": "send_media", "arguments": {
                "kind": "image", "to": "user-1", "data_b64": b64
            }}
        })
        .to_string();
        let resp = post_authorized(&full_state(), &msg).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_value(resp).await;
        assert_eq!(body["result"]["isError"], false);
        assert_eq!(body["result"]["content"][0]["text"].as_str().map(|t| t.contains("send_media")), Some(true));
    }

    #[tokio::test]
    async fn oversized_body_content_length_gets_jsonrpc_envelope() {
        // Content-Length over the shared cap → JSON-RPC error envelope
        // (413, INVALID_REQUEST), not axum's plain-text 413.
        let limit = crate::api::send::B64_BODY_MAX_BYTES;
        let resp = post_json(
            &full_state(),
            &[
                ("authorization", &format!("Bearer {TOKEN}")),
                ("content-length", &(limit + 1).to_string()),
            ],
            None,
            &initialize_msg(None),
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
        let body = body_value(resp).await;
        assert_eq!(body["error"]["code"], -32600);
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap_or("")
                .contains("limit"),
            "{}",
            body
        );
    }

    #[tokio::test]
    async fn initialize_negotiates_supported_version() {
        let resp = post_authorized(&full_state(), &initialize_msg(Some("2025-06-18"))).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_value(resp).await;
        assert_eq!(body["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(body["result"]["serverInfo"]["name"], "wechatbridge");
        assert_eq!(body["result"]["capabilities"]["tools"]["listChanged"], false);
    }

    #[tokio::test]
    async fn initialize_falls_back_to_newest_version() {
        let resp = post_authorized(&full_state(), &initialize_msg(Some("1999-01-01"))).await;
        let body = body_value(resp).await;
        assert_eq!(
            body["result"]["protocolVersion"],
            SUPPORTED_PROTOCOL_VERSIONS[SUPPORTED_PROTOCOL_VERSIONS.len() - 1]
        );
    }

    #[tokio::test]
    async fn ping_answers_empty_result() {
        let body = json!({"jsonrpc":"2.0","id":"p","method":"ping"}).to_string();
        let resp = post_authorized(&full_state(), &body).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(body_value(resp).await["result"], json!({}));
    }

    #[tokio::test]
    async fn tools_list_reflects_permissions() {
        let state = state_with(Permissions::from_config("readonly", &[]).unwrap(), Vec::new(), false);
        let body = json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}).to_string();
        let resp = post_authorized(&state, &body).await;
        let body = body_value(resp).await;
        let tools = body["result"]["tools"].as_array().unwrap();
        let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["bridge_status", "list_contacts", "get_messages", "get_delivery"]);
        assert!(tools[0]["inputSchema"].is_object());
    }

    #[tokio::test]
    async fn tools_call_reaches_context_and_wraps_result() {
        let state = full_state();
        let body = json!({
            "jsonrpc":"2.0","id":3,"method":"tools/call",
            "params":{"name":"send_text","arguments":{"to":"Alice","text":"hi"}}
        })
        .to_string();
        let resp = post_authorized(&state, &body).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_value(resp).await;
        assert_eq!(body["result"]["isError"], false);
        let text = body["result"]["content"][0]["text"].as_str().unwrap();
        let inner: Value = serde_json::from_str(text).unwrap();
        assert_eq!(inner["ok"], true);
        assert_eq!(inner["args"]["to"], "Alice");
        let calls = state.ctx.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "send_text");
    }

    #[tokio::test]
    async fn tools_call_context_error_is_tool_error() {
        let state = state_with(Permissions::from_config("full", &[]).unwrap(), Vec::new(), true);
        let body = json!({
            "jsonrpc":"2.0","id":4,"method":"tools/call",
            "params":{"name":"send_text","arguments":{"to":"Alice","text":"hi"}}
        })
        .to_string();
        let resp = post_authorized(&state, &body).await;
        let body = body_value(resp).await;
        assert_eq!(body["result"]["isError"], true);
        assert_eq!(body["result"]["content"][0]["text"], "upstream said no");
    }

    #[tokio::test]
    async fn disallowed_tool_is_gated_and_hidden() {
        let state = state_with(Permissions::from_config("agent", &[]).unwrap(), Vec::new(), false);
        // Hidden from tools/list.
        let resp = post_authorized(&state, &json!({"jsonrpc":"2.0","id":5,"method":"tools/list"}).to_string()).await;
        let body = body_value(resp).await;
        let names: Vec<&str> = body["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert!(!names.contains(&"logout"));
        assert!(!names.contains(&"qr_login_start"));
        assert!(names.contains(&"send_text"));

        // And gated on call — with a vague error, and the context untouched.
        let resp = post_authorized(
            &state,
            &json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"logout"}}).to_string(),
        )
        .await;
        let body = body_value(resp).await;
        assert_eq!(body["error"]["code"], INVALID_PARAMS);
        assert_eq!(body["error"]["message"], "unknown or not permitted tool");
        assert!(state.ctx.calls.lock().unwrap().is_empty());

        // A total typo gets the identical error (no existence oracle).
        let resp = post_authorized(
            &state,
            &json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"nope"}}).to_string(),
        )
        .await;
        let body = body_value(resp).await;
        assert_eq!(body["error"]["message"], "unknown or not permitted tool");
    }

    #[tokio::test]
    async fn notifications_get_202_no_body() {
        let resp = post_authorized(
            &full_state(),
            &json!({"jsonrpc":"2.0","method":"notifications/initialized"}).to_string(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::ACCEPTED);
        let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        assert!(bytes.is_empty());
    }

    #[tokio::test]
    async fn unknown_method_is_32601() {
        let resp = post_authorized(
            &full_state(),
            &json!({"jsonrpc":"2.0","id":8,"method":"resources/list"}).to_string(),
        )
        .await;
        assert_eq!(body_value(resp).await["error"]["code"], METHOD_NOT_FOUND);
    }

    #[tokio::test]
    async fn parse_error_is_400_32700() {
        let resp = post_authorized(&full_state(), "{not json").await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(body_value(resp).await["error"]["code"], PARSE_ERROR);
    }

    #[tokio::test]
    async fn batch_is_rejected() {
        let resp = post_authorized(&full_state(), "[{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}]").await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(body_value(resp).await["error"]["code"], INVALID_REQUEST);
    }

    #[tokio::test]
    async fn bad_envelope_is_rejected() {
        let resp = post_authorized(
            &full_state(),
            &json!({"jsonrpc":"1.0","id":9,"method":"ping"}).to_string(),
        )
        .await;
        assert_eq!(body_value(resp).await["error"]["code"], INVALID_REQUEST);
    }

    #[tokio::test]
    async fn auth_requires_matching_token() {
        let state = full_state();
        let msg = initialize_msg(None);
        // Missing header.
        let resp = post_json(&state, &[], None, &msg, None).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            resp.headers().get(http::header::WWW_AUTHENTICATE).unwrap(),
            "Bearer"
        );
        // Wrong token.
        let resp = post_json(&state, &[("authorization", "Bearer wrong-wrong-wrong")], None, &msg, None).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        // X-Api-Token accepted.
        let resp = post_json(&state, &[("x-api-token", TOKEN)], None, &msg, None).await;
        assert_eq!(resp.status(), StatusCode::OK);
        // Query param accepted.
        let resp = post_json(&state, &[], Some(&format!("token={TOKEN}")), &msg, None).await;
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn cidr_gate_applies_before_auth() {
        let cidrs = vec![(IpAddr::V4(std::net::Ipv4Addr::new(127, 0, 0, 0)), 8)];
        let state = state_with(Permissions::from_config("full", &[]).unwrap(), cidrs, false);
        let msg = initialize_msg(None);
        let remote = ConnectInfo("192.168.1.10:1234".parse().unwrap());
        let resp = post_json(
            &state,
            &[("authorization", &format!("Bearer {TOKEN}"))],
            None,
            &msg,
            Some(remote),
        )
        .await;
        // Right token, wrong network → 403 before anything else matters.
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        // Same network works.
        let resp = post_json(
            &state,
            &[("authorization", &format!("Bearer {TOKEN}"))],
            None,
            &msg,
            Some(loopback_peer()),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn get_and_delete_are_405() {
        let app = router(full_state());
        for method in ["GET", "DELETE"] {
            let req = Request::builder()
                .method(method)
                .uri("/mcp")
                .body(Body::empty())
                .unwrap();
            let resp = app.clone().oneshot(req).await.unwrap();
            assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED, "{method}");
        }
    }

    #[tokio::test]
    async fn tools_call_notification_runs_without_response() {
        let state = full_state();
        let resp = post_authorized(
            &state,
            &json!({
                "jsonrpc":"2.0","method":"tools/call",
                "params":{"name":"send_text","arguments":{"to":"Bob","text":"fire and forget"}}
            })
            .to_string(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::ACCEPTED);
        assert_eq!(state.ctx.calls.lock().unwrap().len(), 1);
    }

    #[test]
    fn ct_eq_rejects_wrong_and_accepts_right() {
        assert!(ct_eq(TOKEN, TOKEN));
        assert!(!ct_eq(TOKEN, "totally-different-token-value"));
        assert!(!ct_eq("", TOKEN));
        assert!(!ct_eq("short", "shortx"));
    }

    #[test]
    fn supplied_token_locations() {
        let mut headers = HeaderMap::new();
        headers.insert("authorization", "Bearer abc".parse().unwrap());
        assert_eq!(supplied_token(&headers, None).as_deref(), Some("abc"));
        // Case-insensitive scheme (unified with the REST gate).
        headers.remove("authorization");
        headers.insert("authorization", "bearer abc".parse().unwrap());
        assert_eq!(supplied_token(&headers, None).as_deref(), Some("abc"));
        headers.insert("authorization", "BEARER abc".parse().unwrap());
        assert_eq!(supplied_token(&headers, None).as_deref(), Some("abc"));
        headers.remove("authorization");
        headers.insert("x-api-token", " xyz ".parse().unwrap());
        assert_eq!(supplied_token(&headers, None).as_deref(), Some("xyz"));
        assert_eq!(supplied_token(&HeaderMap::new(), Some("a=1&token=q7")).as_deref(), Some("q7"));
        // A bare flag before token= must not abort the query scan.
        assert_eq!(supplied_token(&HeaderMap::new(), Some("flag&token=q7")).as_deref(), Some("q7"));
        assert_eq!(supplied_token(&HeaderMap::new(), Some("a=1")), None);
    }

    #[test]
    fn state_from_config_respects_permissions() {
        let mut cfg = crate::config::Config::from_lookup(|_| None).unwrap();
        cfg.mcp_enabled = true;
        cfg.mcp_preset = "agent".into();
        let dir = std::env::temp_dir().join(format!("wechatbridge-mcp-{}", uuid::Uuid::new_v4()));
        cfg.data_dir = dir.clone();
        let state = McpState::from_config(&cfg, Arc::new(TestCtx::default())).unwrap();
        assert!(state.perms.allows("send_text"));
        assert!(!state.perms.allows("logout"));
        assert!(state.cidrs.is_empty());
        assert!(state.token.len() >= 16);
        std::fs::remove_dir_all(&dir).ok();
    }
}
