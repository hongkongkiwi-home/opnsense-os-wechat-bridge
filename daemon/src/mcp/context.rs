//! `McpContext` over the Phase 3 API state (§Phase 3b): each tool maps onto
//! the SAME handler cores the REST surface uses — thin adapters, shared
//! semantics. Refusals surface as `Err` (JSON-RPC tool errors); the HTTP
//! status mapping stays in the API layer.

use std::future::Future;
use std::pin::Pin;

use base64::Engine as _;
use serde_json::Value;

use crate::api::messages::{contacts_payload, delivery_payload, messages_payload};
use crate::api::qr::{logout_core, poll_step, qr_start_core};
use crate::api::send::{
    pull_core, send_media_core, send_text_core, typing_core, MediaPayload, PullBody, SendBody,
    TypingBody,
};
use crate::api::status::status_payload;
use crate::api::SharedState;
use crate::ilink::media::MediaKind;

use super::McpContext;

impl McpContext for SharedState {
    fn call(
        &self,
        tool: &str,
        args: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send>> {
        let state = std::sync::Arc::clone(self);
        let tool = tool.to_string();
        Box::pin(async move {
            let (status, value) = run_tool(&state, &tool, args).await?;
            let ok = value.get("ok").and_then(Value::as_bool).unwrap_or(false);
            if (200..300).contains(&status) && ok {
                Ok(value)
            } else {
                Err(value
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("request failed")
                    .to_string())
            }
        })
    }
}

fn status_msg(err: (axum::http::StatusCode, String)) -> String {
    err.1
}

fn arg_str(args: &Value, key: &str) -> Result<String, String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or(format!("{key} is required"))
}

fn opt_str(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|s| !s.is_empty())
}

/// One tool dispatch: the same cores behind the `/api/v1` handlers, their
/// responses normalized to (status, JSON envelope).
async fn run_tool(
    state: &SharedState,
    tool: &str,
    args: Value,
) -> Result<(u16, Value), String> {
    match tool {
        "bridge_status" => Ok((200, status_payload(state))),
        "list_contacts" => Ok((200, contacts_payload(state, None).map_err(status_msg)?)),
        "get_messages" => {
            let before_seq = args.get("before_seq").and_then(Value::as_u64);
            let after_seq = args.get("after_seq").and_then(Value::as_u64);
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(50) as usize;
            let value = messages_payload(state, None, before_seq, after_seq, limit)
                .await
                .map_err(status_msg)?;
            Ok((200, value))
        }
        "get_delivery" => {
            let id = args
                .get("id")
                .and_then(Value::as_str)
                .ok_or("id is required")?;
            Ok((200, delivery_payload(state, None, id).map_err(status_msg)?))
        }
        "send_text" => {
            let body = SendBody {
                to: arg_str(&args, "to")?,
                text: arg_str(&args, "text")?,
                markdown: None,
                request_id: opt_str(&args, "request_id"),
                allow_buffer: args
                    .get("allow_buffer")
                    .and_then(Value::as_bool)
                    .unwrap_or(true),
            };
            Ok(collect(send_text_core(state, body, None).await).await)
        }
        "send_media" => {
            let kind = match args.get("kind").and_then(Value::as_str) {
                Some("image") => MediaKind::Image,
                Some("video") => MediaKind::Video,
                Some("file") => MediaKind::File,
                _ => return Err("kind must be image|video|file".into()),
            };
            let b64 = args
                .get("data_b64")
                .and_then(Value::as_str)
                .ok_or("data_b64 is required")?;
            let data = base64::engine::general_purpose::STANDARD
                .decode(b64.trim())
                .map_err(|e| format!("invalid base64: {e}"))?;
            let payload = MediaPayload {
                to: arg_str(&args, "to")?,
                data,
                file_name: opt_str(&args, "file_name"),
                text: opt_str(&args, "text"),
                request_id: opt_str(&args, "request_id"),
                allow_buffer: args
                    .get("allow_buffer")
                    .and_then(Value::as_bool)
                    .unwrap_or(true),
            };
            Ok(collect(send_media_core(state, kind, payload, None, None).await).await)
        }
        "send_typing" => {
            let resp = typing_core(
                state,
                TypingBody {
                    to: arg_str(&args, "to")?,
                    state: opt_str(&args, "state"),
                },
                None,
            )
            .await;
            Ok(collect(resp).await)
        }
        "flush_pending" => {
            let resp = pull_core(state, PullBody { to: arg_str(&args, "to")? }, None).await;
            Ok(collect(resp).await)
        }
        "qr_login_start" => Ok(collect(qr_start_core(state).await).await),
        "qr_login_status" => {
            let resp = poll_step(std::sync::Arc::clone(state), arg_str(&args, "login_id")?, None).await;
            Ok(collect(resp).await)
        }
        "qr_login_verify" => {
            let resp = poll_step(
                std::sync::Arc::clone(state),
                arg_str(&args, "login_id")?,
                Some(arg_str(&args, "verify_code")?),
            )
            .await;
            Ok(collect(resp).await)
        }
        "logout" => Ok(collect(logout_core(state).await).await),
        other => Err(format!("unknown tool '{other}'")),
    }
}

/// Read an axum Response into (status, JSON envelope value).
async fn collect(resp: axum::response::Response) -> (u16, Value) {
    let status = resp.status().as_u16();
    let bytes = match axum::body::to_bytes(resp.into_body(), 8 * 1024 * 1024).await {
        Ok(bytes) => bytes,
        Err(_) => bytes::Bytes::from_static(b"{\"ok\":false,\"error\":\"unreadable response body\"}"),
    };
    let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

#[cfg(test)]
mod tests {
    use super::super::McpState;
    use super::*;
    use crate::api::testutil::{
        build_engine, journal_append, set_engine, spawn_app, test_state, TestClient, TEST_TOKEN,
    };
    use serde_json::json;
    use std::sync::Arc;

    /// Build the real AppState + MCP state with the given preset and mount
    /// everything through api::router (the production mount path).
    async fn mounted_app(
        preset: &str,
    ) -> (
        SharedState,
        std::path::PathBuf,
        Arc<crate::ilink::testutil::FakeTransport>,
        TestClient,
        String,
    ) {
        let (state, dir, fake) = test_state("");
        let engine = build_engine(&state, "user-9");
        set_engine(&state, engine.clone());
        engine
            .contacts
            .on_inbound("user-1", Some("Alice"), None, Some("ctx-tok"))
            .expect("seed contact");
        // Point the config at the preset under test, then build MCP state.
        let mut cfg = state.cfg.clone();
        cfg.mcp_preset = preset.into();
        cfg.mcp_enabled = true;
        let mcp_state = McpState::from_config(&cfg, Arc::new(std::sync::Arc::clone(&state)))
            .expect("mcp state");
        let mcp_token = mcp_state.token.clone();
        if state.mcp.set(mcp_state).is_err() {
            panic!("mcp state set twice");
        }
        let addr = spawn_app(state.clone()).await;
        (state, dir, fake, TestClient::new(addr), mcp_token)
    }

    async fn rpc(client: &TestClient, token: &str, id: u64, method: &str, params: Value) -> Value {
        let r = client
            .post_json(
                "/mcp",
                Some(token),
                json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}),
            )
            .await;
        assert_eq!(r.status, 200, "rpc {method} failed");
        r.json()
    }

    async fn call_tool(client: &TestClient, token: &str, name: &str, args: Value) -> Value {
        rpc(
            client,
            token,
            10,
            "tools/call",
            json!({"name": name, "arguments": args}),
        )
        .await
    }

    fn result_payload(result: &Value) -> Value {
        let text = result["result"]["content"][0]["text"].as_str().unwrap_or("");
        serde_json::from_str(text).unwrap_or(Value::Null)
    }

    #[tokio::test]
    async fn mcp_mount_reads_bridge_status_send_and_session_tools() {
        let (_state, dir, fake, client, mcp_token) = mounted_app("full").await;

        // initialize negotiates a supported protocol version
        let resp = rpc(
            &client,
            &mcp_token,
            1,
            "initialize",
            json!({"protocolVersion":"2025-06-18"}),
        )
        .await;
        assert_eq!(
            resp["result"]["protocolVersion"].as_str(),
            Some("2025-06-18")
        );

        // bridge_status → same payload as GET /api/v1/status
        let result = call_tool(&client, &mcp_token, "bridge_status", json!({})).await;
        let payload = result_payload(&result);
        assert_eq!(payload["ok"], true);
        assert_eq!(payload["logged_in"], true);
        assert_eq!(payload["account_id"], "user-9");

        // send_text happy path (scripted sendmessage ack)
        fake.push_json(200, &json!({"ret":0, "message_id": 77}));
        let result = call_tool(
            &client,
            &mcp_token,
            "send_text",
            json!({"to":"Alice","text":"mcp hi"}),
        )
        .await;
        let payload = result_payload(&result);
        assert_eq!(payload["ok"], true, "{}", result["result"]["content"][0]["text"]);
        assert_eq!(payload["message_id"], 77);
        assert_eq!(payload["delivery_stage"], "direct");

        // get_delivery sees the send (request_id-less key = out-<id>)
        let result = call_tool(
            &client,
            &mcp_token,
            "get_delivery",
            json!({"id":"out-77"}),
        )
        .await;
        assert_eq!(result_payload(&result)["delivery_stage"], "direct");

        // list_contacts + get_messages shape checks
        let result = call_tool(&client, &mcp_token, "list_contacts", json!({})).await;
        assert!(result["result"]["content"][0]["text"].as_str().unwrap().contains("Alice"));
        let result = call_tool(&client, &mcp_token, "get_messages", json!({"limit": 10})).await;
        assert!(result["result"]["content"][0]["text"].is_string());

        // typing round trip
        fake.push_json(200, &json!({"ret":0,"typing_ticket":"tkt"}));
        fake.push_json(200, &json!({"ret":0}));
        let result = call_tool(&client, &mcp_token, "send_typing", json!({"to":"Alice"})).await;
        assert!(result["result"]["content"][0]["text"].is_string());

        // QR start renders an SVG
        fake.push_json(
            200,
            &json!({"qrcode":"lid-9","qrcode_img_content":"https://liteapp.weixin.qq.com/q/lid-9"}),
        );
        let result = call_tool(&client, &mcp_token, "qr_login_start", json!({})).await;
        assert!(result["result"]["content"][0]["text"].as_str().unwrap().contains("<svg"));

        // logout → ok envelope
        let result = call_tool(&client, &mcp_token, "logout", json!({})).await;
        assert_eq!(result_payload(&result)["logged_in"], false);

        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn mcp_refused_send_is_a_tool_error() {
        let (_state, dir, _fake, client, mcp_token) = mounted_app("full").await;
        let result = call_tool(
            &client,
            &mcp_token,
            "send_text",
            json!({"to":"nobody","text":"hi"}),
        )
        .await;
        assert_eq!(result["result"]["isError"], true, "{result}");
        let text = result["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("contact not found"), "{text}");
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn mcp_readonly_preset_hides_and_gates_send_tools() {
        let (_state, dir, _fake, client, mcp_token) = mounted_app("readonly").await;
        // tools/list hides the send/session groups
        let list = rpc(&client, &mcp_token, 2, "tools/list", json!({})).await;
        let names: Vec<&str> = list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&"bridge_status"));
        assert!(!names.contains(&"send_text"), "{names:?}");
        assert!(!names.contains(&"logout"), "{names:?}");
        // ...and tools/call refuses them before reaching the context
        // (a JSON-RPC error, not a tool result)
        let resp = rpc(
            &client,
            &mcp_token,
            10,
            "tools/call",
            json!({"name": "send_text", "arguments": {"to":"Alice","text":"nope"}}),
        )
        .await;
        assert_eq!(resp["error"]["code"], -32602, "{resp}");
        assert!(
            resp["error"]["message"]
                .as_str()
                .unwrap_or("")
                .to_lowercase()
                .contains("not permitted"),
            "{resp}"
        );
        // reads still work
        let result = call_tool(&client, &mcp_token, "bridge_status", json!({})).await;
        assert!(result["result"]["content"][0]["text"].is_string());
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn mcp_uses_its_own_token_not_the_api_token() {
        let (_state, dir, _fake, client, mcp_token) = mounted_app("full").await;
        assert_ne!(mcp_token, TEST_TOKEN, "MCP token must be a separate secret");
        // API token → 401
        let r = client.post_json("/mcp", Some(TEST_TOKEN), json!({"jsonrpc":"2.0","id":1,"method":"ping"})).await;
        assert_eq!(r.status, 401);
        // No token → 401
        let r = client.post_json("/mcp", None, json!({"jsonrpc":"2.0","id":1,"method":"ping"})).await;
        assert_eq!(r.status, 401);
        // MCP token → 200
        let r = client.post_json("/mcp", Some(&mcp_token), json!({"jsonrpc":"2.0","id":1,"method":"ping"})).await;
        assert_eq!(r.status, 200);
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn mcp_unmounted_when_disabled() {
        let (state, dir, _fake) = test_state("");
        let engine = build_engine(&state, "user-9");
        set_engine(&state, engine);
        // mcp_enabled stays 0 → main never sets the state → no /mcp route.
        let addr = spawn_app(state).await;
        let client = TestClient::new(addr);
        let r = client
            .post_json("/mcp", Some(TEST_TOKEN), json!({"jsonrpc":"2.0","id":1,"method":"ping"}))
            .await;
        assert_eq!(r.status, 404, "MCP disabled → route absent");
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn mcp_context_get_messages_maps_pagination() {
        let (state, dir, _fake, client, mcp_token) = mounted_app("full").await;
        let engine = state.engine().expect("engine");
        for i in 1..=3u64 {
            journal_append(&engine, "user-1", &format!("m{i}"), 7000 + i);
        }
        let result = call_tool(
            &client,
            &mcp_token,
            "get_messages",
            json!({"before_seq": 3, "limit": 2}),
        )
        .await;
        let payload = result_payload(&result);
        let seqs: Vec<u64> = payload["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["seq"].as_u64().unwrap())
            .collect();
        assert_eq!(seqs, vec![2, 1], "before_seq pages newest-first: {payload}");
        // after_seq cursor (parity with /api/v1/messages): entries strictly
        // newer, oldest first.
        let result = call_tool(&client, &mcp_token, "get_messages", json!({"after_seq": 1})).await;
        let payload = result_payload(&result);
        let seqs: Vec<u64> = payload["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["seq"].as_u64().unwrap())
            .collect();
        assert_eq!(seqs, vec![2, 3], "after_seq pages oldest-first: {payload}");
        std::fs::remove_dir_all(dir).ok();
    }
}
