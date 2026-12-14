//! `POST /api/v1/webhook/test` (§Task 3.5): emits a synthetic signed event
//! with the exact §API payload shape so consumers can verify their endpoint
//! wiring (signature, headers, field set) without a live WeChat message.

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};

use crate::store::unix_now;

use super::SharedState;

/// POST /api/v1/webhook/test — the §API webhook payload, all fields exactly:
/// source, event, account_id, from_user, from_name, text, msg_type,
/// message_id, reference, media{path,mime,size}, timestamp, is_command.
pub async fn webhook_test(State(state): State<SharedState>) -> Response {
    let account_id = state
        .engine()
        .map(|e| Value::String(e.account_id.clone()))
        .unwrap_or(Value::Null);
    state.webhook.emit(
        "webhook.test",
        None,
        json!({
            "source": "wechat-bridge",
            "event": "webhook.test",
            "account_id": account_id,
            "from_user": "webhook-test",
            "from_name": "Webhook Test",
            "text": "wechat-bridge webhook test event",
            "msg_type": 1,
            "message_id": Value::Null,
            "reference": Value::Null,
            "media": {
                "path": "/media/webhook-test.txt",
                "mime": "text/plain",
                "size": 30,
            },
            "timestamp": unix_now(),
            "is_command": false,
        }),
    );
    Json(json!({
        "ok": true,
        "event": "webhook.test",
        "queued": true,
        "webhook_configured": state.webhook.configured(),
    }))
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::super::testutil::{spawn_app, test_config, TestClient, TEST_TOKEN};
    use super::super::{AppState, SharedState};
    use super::*;
    use crate::net::client::{HttpResponse, Transport};
    use bytes::Bytes;
    use futures_util::future::BoxFuture;
    use serde_json::json;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    /// Records every webhook POST: (x-wb-event, x-wb-signature, body).
    struct CaptureTransport {
        requests: Mutex<Vec<(String, String, Bytes)>>,
        first: tokio::sync::Notify,
    }

    impl CaptureTransport {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                requests: Mutex::new(Vec::new()),
                first: tokio::sync::Notify::new(),
            })
        }

        async fn wait_for(&self, n: usize) -> Vec<(String, String, Bytes)> {
            for _ in 0..100 {
                let snapshot = self.snapshot();
                if snapshot.len() >= n {
                    return snapshot;
                }
                tokio::time::timeout(Duration::from_millis(100), self.first.notified())
                    .await
                    .ok();
            }
            self.snapshot()
        }

        fn snapshot(&self) -> Vec<(String, String, Bytes)> {
            self.requests.lock().unwrap_or_else(|e| e.into_inner()).clone()
        }
    }

    impl Transport for CaptureTransport {
        fn request(
            &self,
            _method: http::Method,
            _url: &str,
            headers: &[(String, String)],
            body: Option<Bytes>,
            _timeout: Duration,
            _max_body: Option<usize>,
        ) -> BoxFuture<'_, Result<HttpResponse, crate::net::client::NetError>> {
            let header = |name: &str| {
                headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(name))
                    .map(|(_, v)| v.clone())
                    .unwrap_or_default()
            };
            self.requests
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((header("x-wb-event"), header("x-wb-signature"), body.unwrap_or_default()));
            self.first.notify_one();
            Box::pin(async move {
                Ok(HttpResponse {
                    status: 200,
                    headers: Vec::new(),
                    body: Bytes::from_static(b"ok"),
                })
            })
        }
    }

    async fn app_with_capture() -> (
        SharedState,
        std::path::PathBuf,
        Arc<CaptureTransport>,
        TestClient,
        String,
    ) {
        let (cfg, dir) = test_config("");
        let ilink: Arc<dyn Transport> = Arc::new(crate::ilink::testutil::FakeTransport::new(
            Vec::new(),
        ));
        let capture = CaptureTransport::new();
        let webhook_transport: Arc<dyn Transport> = capture.clone();
        let (webhook, _worker) = crate::webhook::WebhookDispatcher::start(
            webhook_transport,
            Some("http://capture.test/hook".into()),
            "webhook-secret-0123456789".into(),
            Arc::new(Vec::new()),
            Duration::ZERO,
            1,
        );
        let token = cfg.resolve_token().expect("token");
        let state = Arc::new(AppState::new(cfg, token, ilink, webhook)) as SharedState;
        let addr = spawn_app(state.clone()).await;
        (state, dir, capture, TestClient::new(addr), format!("http://{addr}"))
    }

    /// Real key bytes matching the item's plain-hex aeskey.
    fn hex_lit() -> [u8; 16] {
        let mut key = [0u8; 16];
        for (i, b) in "00112233445566778899aabbccddeeff".as_bytes().chunks(2).enumerate() {
            key[i] = u8::from_str_radix(std::str::from_utf8(b).expect("hex"), 16).expect("hex byte");
        }
        key
    }

    #[tokio::test]
    async fn webhook_test_emits_exact_signed_envelope() {
        let (_state, dir, capture, client, _addr) = app_with_capture().await;
        let r = client
            .post_empty("/api/v1/webhook/test", Some(TEST_TOKEN))
            .await;
        assert_eq!(r.status, 200);
        let b = r.json();
        assert_eq!(b["ok"], true);
        assert_eq!(b["webhook_configured"], true);

        let captured = capture.wait_for(1).await;
        assert_eq!(captured.len(), 1, "one webhook POST");
        let (event, signature, body) = &captured[0];
        assert_eq!(event, "webhook.test");

        // Signature is a valid HMAC-SHA256 over the body.
        assert!(signature.starts_with("sha256="));
        let expected = crate::webhook::sign_body("webhook-secret-0123456789", body);
        assert_eq!(signature, &expected);

        // Field set matches §API exactly.
        let payload: Value = serde_json::from_slice(body).expect("json body");
        for key in [
            "source",
            "event",
            "account_id",
            "from_user",
            "from_name",
            "text",
            "msg_type",
            "message_id",
            "reference",
            "media",
            "timestamp",
            "is_command",
        ] {
            assert!(payload.get(key).is_some(), "missing §API field '{key}'");
        }
        assert_eq!(payload["source"], "wechat-bridge");
        assert_eq!(payload["from_user"], "webhook-test");
        assert_eq!(payload["msg_type"], 1);
        assert_eq!(payload["is_command"], false);
        assert_eq!(payload["media"]["path"], "/media/webhook-test.txt");
        assert_eq!(payload["media"]["mime"], "text/plain");
        assert!(payload["media"]["size"].is_u64());
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn webhook_test_without_url_reports_unconfigured() {
        let (state, dir, _fake) = super::super::testutil::test_state("");
        let addr = spawn_app(state).await;
        let client = TestClient::new(addr);
        let r = client
            .post_empty("/api/v1/webhook/test", Some(TEST_TOKEN))
            .await;
        assert_eq!(r.status, 200);
        assert_eq!(r.json()["webhook_configured"], false);
        std::fs::remove_dir_all(dir).ok();
    }

    /// Inbound media: engine downloads + decrypts, webhook carries
    /// {path,mime,size}, the file lands under <data_dir>/media and is
    /// served via /media/<name>.
    #[tokio::test]
    async fn inbound_image_downloaded_and_webhook_media_populated() {
        let ilink = Arc::new(crate::ilink::testutil::FakeTransport::new(Vec::new()));
        let transport: Arc<dyn Transport> = ilink.clone();
        let capture = CaptureTransport::new();
        let webhook_transport: Arc<dyn Transport> = capture.clone();
        let (webhook, _worker) = crate::webhook::WebhookDispatcher::start(
            webhook_transport,
            Some("http://capture.test/hook".into()),
            "webhook-secret-0123456789".into(),
            Arc::new(Vec::new()),
            Duration::ZERO,
            1,
        );
        let (cfg, dir) = test_config("");
        let token = cfg.resolve_token().expect("token");
        let state = Arc::new(AppState::new(cfg, token, transport, webhook));
        let addr = spawn_app(state.clone()).await;
        let engine = super::super::testutil::build_engine(&state, "user-9");
        super::super::testutil::set_engine(&state, engine.clone());

        // Real AES-128-ECB+PKCS7 ciphertext under the item's key; the
        // engine must store the decrypted plaintext.
        let key: [u8; 16] = hex_lit();
        let plain = b"hello-image-data".to_vec();
        let cipher = crate::ilink::media::encrypt_ecb_pkcs7(&key, &plain);
        // (The poller is bypassed: the message is driven straight through
        // handle_poll_event, so the fake only serves the CDN download.)
        // CDN download response.
        ilink.push_response(
            200,
            vec![("content-type".to_string(), "image/jpeg".to_string())],
            &cipher,
        );

        engine
            .handle_poll_event(crate::ilink::poll::PollEvent::Messages(vec![
                serde_json::from_value(json!({
                    "message_id": 9001,
                    "from_user_id": "user-1",
                    "message_type": 1,
                    "item_list": [{
                        "type": 2,
                        "image_item": {
                            "aeskey": "00112233445566778899aabbccddeeff",
                            "media": {"encrypt_query_param": "dl-param-1"}
                        }
                    }],
                    "context_token": "ctx-1"
                }))
                .expect("message"),
            ]))
            .await;

        let captured = capture.wait_for(1).await;
        assert_eq!(captured.len(), 1, "message.received webhook fanned out");
        let (event, _sig, body) = &captured[0];
        assert_eq!(event, "message.received");
        let payload: Value = serde_json::from_slice(body).expect("json");
        assert_eq!(payload["source"], "wechat-bridge");
        let media = &payload["media"];
        assert_eq!(media["mime"], "image/jpeg");
        assert_eq!(media["size"], plain.len());
        let path = media["path"].as_str().expect("media path");
        assert!(path.starts_with("/media/1-"));

        // The file exists on disk (under the account's namespaced dir),
        // decrypted, and is served unauthenticated.
        let file = engine
            .data_dir
            .join("media")
            .join(path.trim_start_matches("/media/"));
        assert_eq!(std::fs::read(&file).expect("media file"), plain);
        let client = TestClient::new(addr);
        let r = client.get(path, None).await;
        assert_eq!(r.status, 200);
        assert_eq!(&r.body[..], &plain[..]);
        std::fs::remove_dir_all(dir).ok();
    }
}
