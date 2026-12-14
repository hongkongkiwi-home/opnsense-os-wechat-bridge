//! sendmessage (§sendmessage): idempotency via client_id, 4000-char chunk
//! limit, success-requires-message_id, stale-session tokenless single retry,
//! and the muse double-send rule — never auto-retry an ambiguous send.

use std::time::Duration;

use crate::ilink::errors::{classify_fields, IlinkError};
use crate::ilink::types::{
    message_state, message_type, BaseInfo, Item, MsgEnvelope, SendReq, SendResp,
};
use crate::net::client::Transport;
use crate::net::headers::{build_with_body, IlinkHeaders};

/// Hard outbound chunk limit (chars; §sendmessage text rules).
pub const TEXT_CHUNK_LIMIT: usize = 4000;
/// Warn threshold (chars) — long messages risk truncation upstream.
pub const TEXT_CHUNK_WARN: usize = 1800;
/// sendmessage holds longer than a normal API call (muse timeout=40 s).
pub const SEND_TIMEOUT: Duration = Duration::from_secs(40);
/// Pause between chunk sends of one batch (WECHAT_SEND_SPACING_MS, default
/// 300 ms) so bursts do not trip the upstream rate limit.
pub const SEND_SPACING: Duration = Duration::from_millis(300);

/// Outcome of one logical send (one text, possibly several chunks).
#[derive(Debug)]
pub enum SendOutcome {
    /// Every chunk acked with a server message_id (last chunk's id).
    /// `chunks` is how many upstream MESSAGES the logical send consumed —
    /// the reply-limit counter tracks messages, not API calls.
    Sent { message_id: u64, chunks: u32 },
    /// Acked without message_id, or timed out — the server may have
    /// delivered; NEVER retry automatically (muse double-send rule).
    /// `chunks` is the conservative delivered-assumption: the WHOLE batch
    /// counts against the reply limit, keeping the Warn footer
    /// once-per-window even for chunked sends.
    Uncertain { chunks: u32 },
    Failed(IlinkError),
}

/// `client_id` idempotency key (`wechat-acp` shape: prefix + uuid).
pub fn new_client_id() -> String {
    format!("wechatbridge-{}", uuid::Uuid::new_v4())
}

/// Split text into ≤limit chunks on char boundaries (CJK-safe).
pub fn chunk_text(text: &str, limit: usize) -> Vec<String> {
    if text.is_empty() {
        return vec![String::new()];
    }
    let limit = limit.max(1);
    let mut out = Vec::new();
    let mut current = String::new();
    let mut len = 0usize;
    for ch in text.chars() {
        if len == limit {
            out.push(std::mem::take(&mut current));
            len = 0;
        }
        current.push(ch);
        len += 1;
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

/// Send a (possibly chunked) text message. Reuses one `client_id` per batch
/// (`<id>-n` per chunk) so server-side dedupe covers retries of the same
/// logical send. Chunks are spaced `spacing` apart (WECHAT_SEND_SPACING_MS).
/// `chunk_limit` is the per-chunk char cap (WECHAT_TEXT_CHUNK_LIMIT; the
/// compiled default is [`TEXT_CHUNK_LIMIT`]).
#[allow(clippy::too_many_arguments)] // explicit §sendmessage params; internal send path
pub async fn send_text(
    t: &dyn Transport,
    headers: &IlinkHeaders,
    to: &str,
    text: &str,
    ctx: Option<&str>,
    client_id: &str,
    spacing: Duration,
    chunk_limit: usize,
) -> SendOutcome {
    let chunks = chunk_text(text, chunk_limit);
    let batch = chunks.len() as u32;
    if text.chars().count() > TEXT_CHUNK_WARN {
        log::warn!(
            "outbound text to {} is {} chars (warn threshold {TEXT_CHUNK_WARN})",
            to,
            text.chars().count()
        );
    }
    let mut last_id: Option<u64> = None;
    for (i, chunk) in chunks.iter().enumerate() {
        if i > 0 && !spacing.is_zero() {
            tokio::time::sleep(spacing).await;
        }
        let chunk_id = if chunks.len() == 1 {
            client_id.to_string()
        } else {
            format!("{client_id}-{}", i + 1)
        };
        match send_chunk(t, headers, to, chunk, ctx, &chunk_id).await {
            SendOutcome::Sent { message_id, .. } => last_id = Some(message_id),
            // Ambiguous mid-batch: the delivered-assumption counts the
            // whole batch, not just the chunks acked so far.
            SendOutcome::Uncertain { .. } => return SendOutcome::Uncertain { chunks: batch },
            other => return other,
        }
    }
    match last_id {
        Some(id) => SendOutcome::Sent { message_id: id, chunks: batch },
        None => SendOutcome::Uncertain { chunks: batch },
    }
}

/// Send one text chunk. Implements §sendmessage: success requires message_id;
/// stale-session (-14, -2 stale variants, or a "prepare failed" errmsg even
/// with code == 0) retries once without context_token (same client_id);
/// timeouts are Uncertain with no retry.
pub async fn send_chunk(
    t: &dyn Transport,
    headers: &IlinkHeaders,
    to: &str,
    text: &str,
    ctx: Option<&str>,
    client_id: &str,
) -> SendOutcome {
    send_envelope(t, headers, to, vec![Item::text(text)], ctx, client_id).await
}

/// Send one envelope with caller-built items (text today, media via
/// `media::outbound_item` later). Same §sendmessage semantics as
/// [`send_chunk`], which delegates here.
pub async fn send_envelope(
    t: &dyn Transport,
    headers: &IlinkHeaders,
    to: &str,
    items: Vec<Item>,
    ctx: Option<&str>,
    client_id: &str,
) -> SendOutcome {
    let mut current_ctx = ctx;
    for attempt in 0..2 {
        let envelope = MsgEnvelope {
            from_user_id: String::new(),
            to_user_id: to.to_string(),
            client_id: client_id.to_string(),
            message_type: message_type::BOT,
            message_state: message_state::FINISH,
            item_list: items.clone(),
            context_token: current_ctx.map(str::to_string),
        };
        let req = SendReq {
            msg: envelope,
            base_info: BaseInfo::new(),
        };
        let http = match serde_json::to_value(&req) {
            Ok(v) => build_with_body(headers, "/ilink/bot/sendmessage", None, &v),
            Err(e) => return SendOutcome::Failed(e.into()),
        };
        let resp = match super::send(t, http, SEND_TIMEOUT).await {
            Ok(r) => r,
            // Ambiguous outcome — never auto-retry (muse rule).
            Err(IlinkError::Timeout) => return SendOutcome::Uncertain { chunks: 1 },
            Err(e) => return SendOutcome::Failed(e),
        };
        let body: SendResp = match serde_json::from_slice(&resp.body) {
            Ok(b) => b,
            Err(e) => return SendOutcome::Failed(e.into()),
        };
        // errmsg spellings vary: errmsg, or the `msg` fallback field.
        let errmsg = body
            .errmsg
            .as_deref()
            .or(body.msg.as_deref())
            .unwrap_or("");
        let err = classify_fields(body.ret, body.errcode, body.code, errmsg);
        // "prepare failed" is the stale-context_token signature: muse
        // retries tokenless even when the code is 0 — so this is checked
        // BEFORE the success branch.
        let prepare_failed = errmsg.to_lowercase().contains("prepare failed");
        let stale = prepare_failed
            || matches!(
                err,
                Some(IlinkError::StaleSession)
                    | Some(IlinkError::RateLimited { stale_variant: true })
            );
        if stale && attempt == 0 && current_ctx.is_some() {
            // Degraded proactive send: drop the context_token once and
            // reuse the SAME client_id (server dedupe still applies).
            log::warn!("stale-session response for {to}; retrying once without context_token");
            current_ctx = None;
            continue;
        }
        if let Some(err) = err {
            return SendOutcome::Failed(err);
        }
        return match body.message_id {
            Some(id) => SendOutcome::Sent { message_id: id.0, chunks: 1 },
            // ret == 0 without message_id: silent server drop → uncertain.
            None => {
                log::warn!("sendmessage acked without message_id (client_id {client_id})");
                SendOutcome::Uncertain { chunks: 1 }
            }
        };
    }
    unreachable!("retry loop returns on every path")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ilink::testutil::{block_on, FakeTransport, Scripted};
    use crate::net::client::HttpResponse;
    use bytes::Bytes;

    fn json_resp(v: &serde_json::Value) -> Scripted {
        Scripted::Resp(HttpResponse {
            status: 200,
            headers: vec![("content-type".into(), "application/json".into())],
            body: Bytes::from(v.to_string()),
        })
    }

    fn headers() -> IlinkHeaders {
        IlinkHeaders {
            base_url: "https://ilinkai.weixin.qq.com".into(),
            token: Some("tok".into()),
            channel_version: crate::net::headers::CHANNEL_VERSION.into(),
        }
    }

    #[test]
    fn envelope_golden_exact_keys() {
        let req = SendReq {
            msg: MsgEnvelope {
                from_user_id: String::new(),
                to_user_id: "peer".into(),
                client_id: "c1".into(),
                message_type: message_type::BOT,
                message_state: message_state::FINISH,
                item_list: vec![Item::text("hi")],
                context_token: Some("tk".into()),
            },
            base_info: BaseInfo::new(),
        };
        let v = serde_json::to_value(&req).unwrap();
        let expected = serde_json::json!({
            "msg": {
                "from_user_id": "",
                "to_user_id": "peer",
                "client_id": "c1",
                "message_type": 2,
                "message_state": 2,
                "item_list": [{"type": 1, "text_item": {"text": "hi"}}],
                "context_token": "tk"
            },
            "base_info": {"channel_version": "2.2.0"}
        });
        assert_eq!(v, expected);
        // Absent context_token is omitted entirely — never null.
        let mut req2 = req;
        req2.msg.context_token = None;
        let v2 = serde_json::to_value(&req2).unwrap();
        assert!(!v2["msg"].as_object().unwrap().contains_key("context_token"));
    }

    #[test]
    fn chunk_splits_on_char_boundaries() {
        // Exactly at limit → one chunk.
        assert_eq!(chunk_text("a".repeat(4000).as_str(), 4000).len(), 1);
        // One over → two.
        let chunks = chunk_text("a".repeat(4001).as_str(), 4000);
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].chars().count(), 4000);
        assert_eq!(chunks[1].chars().count(), 1);
        // CJK text splits without panicking / loss.
        let cjk = "好".repeat(5000);
        let joined: String = chunk_text(&cjk, 4000).concat();
        assert_eq!(joined, cjk);
        assert_eq!(chunk_text("", 4000), vec![String::new()]);
    }

    #[test]
    fn send_ok_returns_message_id() {
        let t = FakeTransport::new(vec![json_resp(&serde_json::json!(
            {"ret":0,"errmsg":"","message_id":18446744073709551500u64}
        ))]);
        let h = headers();
        let out = block_on(send_chunk(&t, &h, "peer", "hello", Some("ctx"), "cid-1"));
        match out {
            SendOutcome::Sent { message_id, .. } => assert_eq!(message_id, 18_446_744_073_709_551_500),
            other => panic!("want Sent, got {other:?}"),
        }
        // Envelope on the wire carries the context token.
        let body = t.last_request().body_json();
        assert_eq!(body["msg"]["context_token"], serde_json::json!("ctx"));
        assert_eq!(body["msg"]["client_id"], serde_json::json!("cid-1"));
    }

    #[test]
    fn ret_zero_without_message_id_is_uncertain() {
        let t = FakeTransport::new(vec![json_resp(&serde_json::json!({"ret":0,"errmsg":""}))]);
        let h = headers();
        let out = block_on(send_chunk(&t, &h, "peer", "hello", Some("ctx"), "cid-1"));
        assert!(matches!(out, SendOutcome::Uncertain { .. }));
        assert_eq!(t.request_count(), 1);
    }

    #[test]
    fn timeout_is_uncertain_and_never_retried() {
        let t = FakeTransport::new(vec![Scripted::Timeout]);
        let h = headers();
        let out = block_on(send_chunk(&t, &h, "peer", "hello", Some("ctx"), "cid-1"));
        assert!(matches!(out, SendOutcome::Uncertain { .. }));
        // Exactly one request: no auto-retry on ambiguous outcome.
        assert_eq!(t.request_count(), 1);
    }

    #[test]
    fn stale_variant_retries_once_without_context_token() {
        let t = FakeTransport::new(vec![
            json_resp(&serde_json::json!({"ret":-2,"errmsg":"prepare failed"})),
            json_resp(&serde_json::json!({"ret":-2,"errmsg":"prepare failed"})),
        ]);
        let h = headers();
        let out = block_on(send_chunk(&t, &h, "peer", "hello", Some("ctx"), "cid-1"));
        match out {
            SendOutcome::Failed(IlinkError::RateLimited { stale_variant: true }) => {}
            other => panic!("want RateLimited(stale), got {other:?}"),
        }
        // Both attempts used the SAME client_id; only the first had ctx.
        let r0 = t.request(0).body_json();
        let r1 = t.request(1).body_json();
        assert_eq!(r0["msg"]["client_id"], serde_json::json!("cid-1"));
        assert_eq!(r1["msg"]["client_id"], serde_json::json!("cid-1"));
        assert_eq!(r0["msg"]["context_token"], serde_json::json!("ctx"));
        assert!(!r1["msg"].as_object().unwrap().contains_key("context_token"));
        assert_eq!(t.request_count(), 2);
    }

    #[test]
    fn stale_variant_without_token_fails_immediately() {
        let t = FakeTransport::new(vec![json_resp(&serde_json::json!(
            {"ret":-2,"errmsg":"unknown error"}
        ))]);
        let h = headers();
        // No context_token to drop → single attempt.
        let out = block_on(send_chunk(&t, &h, "peer", "hello", None, "cid-1"));
        match out {
            SendOutcome::Failed(IlinkError::RateLimited { stale_variant: true }) => {}
            other => panic!("want RateLimited(stale), got {other:?}"),
        }
        assert_eq!(t.request_count(), 1);
    }

    #[test]
    fn stale_14_retries_once_then_fails_as_stale_session() {
        let t = FakeTransport::new(vec![
            json_resp(&serde_json::json!({"ret":-14,"errmsg":"session expired"})),
            json_resp(&serde_json::json!({"ret":-14,"errmsg":"session expired"})),
        ]);
        let h = headers();
        let out = block_on(send_chunk(&t, &h, "peer", "hello", Some("ctx"), "cid-1"));
        assert!(matches!(out, SendOutcome::Failed(IlinkError::StaleSession)));
        assert_eq!(t.request_count(), 2);
    }

    #[test]
    fn real_rate_limit_is_not_tokenless_retried() {
        let t = FakeTransport::new(vec![json_resp(&serde_json::json!(
            {"ret":-2,"errmsg":"too many requests"}
        ))]);
        let h = headers();
        let out = block_on(send_chunk(&t, &h, "peer", "hello", Some("ctx"), "cid-1"));
        match out {
            SendOutcome::Failed(IlinkError::RateLimited { stale_variant: false }) => {}
            other => panic!("want plain RateLimited, got {other:?}"),
        }
        assert_eq!(t.request_count(), 1);
    }

    #[test]
    fn batch_chunks_get_numbered_client_ids_and_stop_on_failure() {
        let text = "a".repeat(4001);
        let t = FakeTransport::new(vec![
            json_resp(&serde_json::json!({"ret":0,"errmsg":"","message_id":11})),
            json_resp(&serde_json::json!({"ret":0,"errmsg":"","message_id":22})),
        ]);
        let h = headers();
        let out = block_on(send_text(&t, &h, "peer", &text, Some("ctx"), "batch-1", Duration::ZERO, 4000));
        match out {
            SendOutcome::Sent { message_id, chunks } => {
                assert_eq!(message_id, 22);
                assert_eq!(chunks, 2, "the batch counts both upstream messages");
            }
            other => panic!("want Sent, got {other:?}"),
        }
        assert_eq!(t.request(0).body_json()["msg"]["client_id"], serde_json::json!("batch-1-1"));
        assert_eq!(t.request(1).body_json()["msg"]["client_id"], serde_json::json!("batch-1-2"));

        // Second chunk failing → batch returns Failed (no third request).
        let t2 = FakeTransport::new(vec![
            json_resp(&serde_json::json!({"ret":0,"errmsg":"","message_id":11})),
            json_resp(&serde_json::json!({"ret":-1,"errmsg":"boom"})),
        ]);
        let out2 = block_on(send_text(&t2, &h, "peer", &text, Some("ctx"), "batch-2", Duration::ZERO, 4000));
        assert!(matches!(out2, SendOutcome::Failed(_)));
        assert_eq!(t2.request_count(), 2);
    }

    #[test]
    fn msg_field_prepare_failed_retries_even_with_code_zero() {
        // muse _proactive_needs_tokenless_retry: "prepare failed" is the
        // stale-context_token signature even when ret/code == 0.
        let t = FakeTransport::new(vec![
            json_resp(&serde_json::json!({"ret":0,"msg":"prepare failed"})),
            json_resp(&serde_json::json!({"ret":0,"errmsg":"","message_id":5})),
        ]);
        let h = headers();
        let out = block_on(send_chunk(&t, &h, "peer", "hello", Some("ctx"), "cid-1"));
        match out {
            SendOutcome::Sent { message_id, .. } => assert_eq!(message_id, 5),
            other => panic!("want Sent after tokenless retry, got {other:?}"),
        }
        // First attempt carried the ctx; the retry dropped it (same client_id).
        let r0 = t.request(0).body_json();
        let r1 = t.request(1).body_json();
        assert_eq!(r0["msg"]["context_token"], serde_json::json!("ctx"));
        assert!(!r1["msg"].as_object().unwrap().contains_key("context_token"));
        assert_eq!(r1["msg"]["client_id"], serde_json::json!("cid-1"));
        assert_eq!(t.request_count(), 2);
    }

    #[test]
    fn errcode_field_is_checked_for_stale_retry() {
        // A deployment that reports the error in `errcode` instead of `ret`.
        let t = FakeTransport::new(vec![
            json_resp(&serde_json::json!({"errcode":-14,"msg":"session expired"})),
            json_resp(&serde_json::json!({"errcode":-14,"msg":"session expired"})),
        ]);
        let h = headers();
        let out = block_on(send_chunk(&t, &h, "peer", "hello", Some("ctx"), "cid-1"));
        match out {
            SendOutcome::Failed(IlinkError::StaleSession) => {}
            other => panic!("want StaleSession via errcode/msg, got {other:?}"),
        }
        assert_eq!(t.request_count(), 2, "stale → one tokenless retry");
    }

    #[test]
    fn chunks_are_spaced_apart() {
        let text = "a".repeat(4001); // two chunks
        let spacing = Duration::from_millis(80);
        let t = FakeTransport::new(vec![
            json_resp(&serde_json::json!({"ret":0,"message_id":1})),
            json_resp(&serde_json::json!({"ret":0,"message_id":2})),
        ]);
        let h = headers();
        let out = block_on(send_text(&t, &h, "peer", &text, None, "batch", spacing, 4000));
        assert!(matches!(out, SendOutcome::Sent { .. }));
        let gap = t.request(1).sent_at - t.request(0).sent_at;
        assert!(
            gap >= spacing - Duration::from_millis(20),
            "second chunk must wait ~spacing ({spacing:#?}), gap was {gap:#?}"
        );
        // Single-chunk sends never sleep.
        let t2 = FakeTransport::new(vec![json_resp(&serde_json::json!({"ret":0,"message_id":3}))]);
        let started = std::time::Instant::now();
        let out2 = block_on(send_text(&t2, &h, "peer", "short", None, "batch", spacing, 4000));
        assert!(matches!(out2, SendOutcome::Sent { .. }));
        assert!(started.elapsed() < spacing, "single chunk must not sleep");
    }

    #[test]
    fn long_text_logs_warning_threshold() {
        // No panic; warn path is exercised (TEXT_CHUNK_WARN).
        let t = FakeTransport::new(vec![json_resp(&serde_json::json!(
            {"ret":0,"errmsg":"","message_id":1}
        ))]);
        let h = headers();
        let text = "x".repeat(2000);
        let out = block_on(send_text(&t, &h, "peer", &text, None, "cid", Duration::ZERO, 4000));
        assert!(matches!(out, SendOutcome::Sent { .. }));
    }

    #[test]
    fn chunk_limit_knob_chunks_below_the_default() {
        // A configured limit of 50 chunks a 120-char text into 3 messages.
        let text = "a".repeat(120);
        let t = FakeTransport::new(vec![
            json_resp(&serde_json::json!({"ret":0,"message_id":1})),
            json_resp(&serde_json::json!({"ret":0,"message_id":2})),
            json_resp(&serde_json::json!({"ret":0,"message_id":3})),
        ]);
        let h = headers();
        let out = block_on(send_text(&t, &h, "peer", &text, None, "cid", Duration::ZERO, 50));
        match out {
            SendOutcome::Sent { chunks, .. } => assert_eq!(chunks, 3),
            other => panic!("want Sent, got {other:?}"),
        }
        assert_eq!(t.request_count(), 3);
        let lens: Vec<usize> = (0..3)
            .map(|i| {
                t.request(i).body_json()["msg"]["item_list"][0]["text_item"]["text"]
                    .as_str()
                    .unwrap()
                    .chars()
                    .count()
            })
            .collect();
        assert_eq!(lens, vec![50, 50, 20]);
    }

    #[test]
    fn uncertain_mid_batch_counts_the_whole_batch() {
        // Chunk 2 of 3 times out: the delivered-assumption counts all 3.
        let text = "a".repeat(8001);
        let t = FakeTransport::new(vec![
            json_resp(&serde_json::json!({"ret":0,"message_id":1})),
            Scripted::Timeout,
        ]);
        let h = headers();
        let out = block_on(send_text(&t, &h, "peer", &text, None, "cid", Duration::ZERO, 4000));
        match out {
            SendOutcome::Uncertain { chunks } => assert_eq!(chunks, 3, "whole batch counts"),
            other => panic!("want Uncertain, got {other:?}"),
        }
        assert_eq!(t.request_count(), 2, "no auto-retry after the ambiguous chunk");
    }

    #[test]
    fn transport_error_is_failed_net() {
        let t = FakeTransport::new(vec![Scripted::Io("reset by peer".into())]);
        let h = headers();
        let out = block_on(send_chunk(&t, &h, "peer", "hello", Some("ctx"), "cid-1"));
        assert!(matches!(out, SendOutcome::Failed(IlinkError::Net(_))));
    }
}
