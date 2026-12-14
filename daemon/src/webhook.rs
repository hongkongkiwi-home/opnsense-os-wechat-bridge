//! Signed webhook fan-out (§Canonical API webhook outbound): `POST` JSON
//! with `X-WB-Signature: sha256=<hex hmac(body)>`, `X-WB-Event`, and
//! `X-WB-Message-Id`. Retries: 5 attempts, 1 s→60 s exponential backoff
//! (+ ±20 % jitter), then the event is dropped with a logged error (the
//! SSE bus still has it). WECHAT_ALLOWED_SENDERS gates user-scoped events.

use std::sync::Arc;
use std::time::Duration;

use hmac::{Hmac, Mac};
use sha2::Sha256;
use tokio::sync::mpsc;

use crate::ilink::media::hex_encode;
use crate::net::client::Transport;
use crate::net::headers::rand_u32;

/// Total delivery attempts per event (§Canonical webhook spec).
pub const WEBHOOK_ATTEMPTS: u32 = 5;
/// First retry delay; doubles per attempt, capped at WEBHOOK_BACKOFF_MAX.
pub const WEBHOOK_BACKOFF_BASE: Duration = Duration::from_secs(1);
pub const WEBHOOK_BACKOFF_MAX: Duration = Duration::from_secs(60);
/// Per-attempt POST timeout.
pub const WEBHOOK_TIMEOUT: Duration = Duration::from_secs(15);

/// HMAC-SHA256 body signature in the wire format
/// `X-WB-Signature: sha256=<hex>`.
pub fn sign_body(secret: &str, body: &[u8]) -> String {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(secret.as_bytes())
        .expect("hmac accepts any key length");
    mac.update(body);
    format!("sha256={}", hex_encode(&mac.finalize().into_bytes()))
}

/// Exponential backoff with ±20 % jitter (attempt 0 = the delay before the
/// SECOND attempt). Zero base collapses to zero (tests).
pub fn backoff_delay(base: Duration, attempt: u32) -> Duration {
    if base.is_zero() {
        return Duration::ZERO;
    }
    let exp = base.saturating_mul(2u32.saturating_pow(attempt.min(16)));
    let capped = exp.min(WEBHOOK_BACKOFF_MAX);
    // 0.80..1.20 factor from the OS entropy helper.
    let jitter = 800 + (rand_u32() % 401) as u64;
    capped.mul_f64(jitter as f64 / 1000.0)
}

/// One queued webhook delivery.
#[derive(Debug, Clone)]
pub struct WebhookEvent {
    pub event: String,
    pub message_id: Option<u64>,
    pub body: serde_json::Value,
}

/// Dispatch handle: `emit`/`emit_alert` enqueue, the worker signs and POSTs.
/// Dropping the dispatcher closes the queue; the worker drains and exits.
/// Clones share the same queue and worker (re-login hands a fresh handle to
/// each rebuilt engine).
#[derive(Clone)]
pub struct WebhookDispatcher {
    url: Option<String>,
    secret: String,
    /// User ids allowed to trigger webhook fan-out (empty = all). Alerts
    /// (no user) always fan out.
    allowed_senders: Arc<Vec<String>>,
    tx: mpsc::UnboundedSender<WebhookEvent>,
}

impl WebhookDispatcher {
    /// Start the delivery worker. A `None` url returns a null dispatcher
    /// that drops events without spawning anything.
    pub fn start(
        transport: Arc<dyn Transport>,
        url: Option<String>,
        secret: String,
        allowed_senders: Arc<Vec<String>>,
        backoff_base: Duration,
        attempts: u32,
    ) -> (Self, tokio::task::JoinHandle<()>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let this = Self {
            url: url.clone(),
            secret: secret.clone(),
            allowed_senders: allowed_senders.clone(),
            tx,
        };
        let handle = match url {
            Some(url) => tokio::spawn(worker(
                rx,
                transport,
                url,
                secret,
                allowed_senders,
                backoff_base,
                attempts,
            )),
            None => {
                // Nothing configured: drain the queue so senders never fail.
                tokio::spawn(async move {
                    let mut rx = rx;
                    while rx.recv().await.is_some() {}
                })
            }
        };
        (this, handle)
    }

    /// User-scoped event (message.received / message.sent): subject to the
    /// WECHAT_ALLOWED_SENDERS gate.
    pub fn emit_user(&self, event: &str, from_user: &str, message_id: Option<u64>, body: serde_json::Value) {
        if !self.allowed_senders.is_empty() && !self.allowed_senders.iter().any(|a| a == from_user) {
            return;
        }
        self.emit(event, message_id, body);
    }

    /// Alert-class event (login, logout, session.expired, delivery.*):
    /// always fanned out.
    pub fn emit(&self, event: &str, message_id: Option<u64>, body: serde_json::Value) {
        let _ = self.tx.send(WebhookEvent {
            event: event.to_string(),
            message_id,
            body,
        });
    }

    /// True when a webhook endpoint is configured (events are delivered,
    /// not just dropped by the null dispatcher).
    pub fn configured(&self) -> bool {
        self.url.is_some()
    }
}

async fn worker(
    mut rx: mpsc::UnboundedReceiver<WebhookEvent>,
    transport: Arc<dyn Transport>,
    url: String,
    secret: String,
    _allowed_senders: Arc<Vec<String>>,
    backoff_base: Duration,
    attempts: u32,
) {
    while let Some(ev) = rx.recv().await {
        let body = match serde_json::to_vec(&ev.body) {
            Ok(body) => body,
            Err(e) => {
                log::error!("webhook event {} not serializable: {e}", ev.event);
                continue;
            }
        };
        let signature = sign_body(&secret, &body);
        let mut headers = vec![
            ("content-type".to_string(), "application/json".to_string()),
            ("x-wb-signature".to_string(), signature),
            ("x-wb-event".to_string(), ev.event.clone()),
        ];
        if let Some(id) = ev.message_id {
            headers.push(("x-wb-message-id".to_string(), id.to_string()));
        }
        let mut delivered = false;
        for attempt in 0..attempts.max(1) {
            if attempt > 0 {
                tokio::time::sleep(backoff_delay(backoff_base, attempt - 1)).await;
            }
            let outcome = transport
                .request(
                    http::Method::POST,
                    &url,
                    &headers,
                    Some(bytes::Bytes::from(body.clone())),
                    WEBHOOK_TIMEOUT,
                    None,
                )
                .await;
            match outcome {
                Ok(resp) if (200..300).contains(&resp.status) => {
                    delivered = true;
                    break;
                }
                Ok(resp) => {
                    log::warn!(
                        "webhook {} attempt {}/{}: http {}",
                        ev.event,
                        attempt + 1,
                        attempts.max(1),
                        resp.status
                    );
                }
                Err(e) => {
                    log::warn!("webhook {} attempt {}/{}: {e}", ev.event, attempt + 1, attempts.max(1));
                }
            }
        }
        if !delivered {
            log::error!("webhook {} dropped after {} attempts", ev.event, attempts.max(1));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ilink::testutil::FakeTransport;
        use std::time::Instant;

    fn dispatcher(
        fake: &Arc<FakeTransport>,
        secret: &str,
        allowed: &[&str],
        backoff: Duration,
    ) -> WebhookDispatcher {
        let (d, _h) = WebhookDispatcher::start(
            fake.clone(),
            Some("http://127.0.0.1:9123/hook".into()),
            secret.to_string(),
            Arc::new(allowed.iter().map(|s| s.to_string()).collect()),
            backoff,
            WEBHOOK_ATTEMPTS,
        );
        d
    }

    async fn wait_for_requests(fake: &Arc<FakeTransport>, n: usize) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while fake.request_count() < n {
            assert!(Instant::now() < deadline, "timed out waiting for {n} webhook posts");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    #[tokio::test]
    async fn posts_are_signed_with_hmac_headers() {
        let fake = Arc::new(FakeTransport::new_looping(vec![]));
        fake.push_ok(&serde_json::json!({"ok": true}));
        let d = dispatcher(&fake, "sekret", &[], Duration::ZERO);
        d.emit_user(
            "message.received",
            "u@im.wechat",
            Some(4242),
            serde_json::json!({
                "source": "wechat-bridge",
                "event": "message.received",
                "text": "hello",
            }),
        );
        wait_for_requests(&fake, 1).await;
        let req = fake.request(0);
        assert_eq!(req.method, "POST");
        assert!(req.url.contains("127.0.0.1:9123/hook"));
        let sig = req.header("x-wb-signature").expect("signature header");
        let expected = sign_body("sekret", req.body.as_deref().unwrap_or(&[]));
        assert_eq!(sig, expected);
        assert!(sig.starts_with("sha256="));
        assert_eq!(req.header("x-wb-event"), Some("message.received"));
        assert_eq!(req.header("x-wb-message-id"), Some("4242"));
        assert_eq!(req.header("content-type"), Some("application/json"));
        let body: serde_json::Value = serde_json::from_slice(req.body.as_deref().unwrap()).unwrap();
        assert_eq!(body["source"], "wechat-bridge");
        assert_eq!(body["text"], "hello");
    }

    #[tokio::test]
    async fn retries_on_5xx_then_delivers() {
        let fake = Arc::new(FakeTransport::new(vec![]));
        // Two failures, then success: 3 attempts total.
        fake.push_json(500, &serde_json::json!({"error": "boom"}));
        fake.push_json(503, &serde_json::json!({"error": "busy"}));
        fake.push_ok(&serde_json::json!({"ok": true}));
        let d = dispatcher(&fake, "s", &[], Duration::ZERO);
        d.emit("delivery.buffered", None, serde_json::json!({"event": "delivery.buffered"}));
        wait_for_requests(&fake, 3).await;
        assert_eq!(fake.request_count(), 3, "stopped at first success");
    }

    #[tokio::test]
    async fn drops_after_five_attempts() {
        let fake = Arc::new(FakeTransport::new_looping(vec![]));
        for _ in 0..WEBHOOK_ATTEMPTS {
            fake.push_json(500, &serde_json::json!({"error": "down"}));
        }
        let d = dispatcher(&fake, "s", &[], Duration::ZERO);
        d.emit("message.sent", None, serde_json::json!({"event": "message.sent"}));
        wait_for_requests(&fake, WEBHOOK_ATTEMPTS as usize).await;
        // Give a failing extra attempt time to show up if the retry bound
        // were wrong; the count must stay at exactly 5.
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(fake.request_count(), WEBHOOK_ATTEMPTS as usize);
    }

    #[tokio::test]
    async fn allowed_senders_gates_user_events_but_not_alerts() {
        let fake = Arc::new(FakeTransport::new_looping(vec![]));
        fake.push_ok(&serde_json::json!({"ok": true}));
        let d = dispatcher(&fake, "s", &["allowed@im.wechat"], Duration::ZERO);
        // Gated user event: no POST.
        d.emit_user("message.received", "stranger@im.wechat", None, serde_json::json!({}));
        // Alert event: always fanned out.
        d.emit("session.expired", None, serde_json::json!({"event": "session.expired"}));
        // Allowed sender passes the gate.
        d.emit_user("message.received", "allowed@im.wechat", None, serde_json::json!({}));
        wait_for_requests(&fake, 2).await;
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(fake.request_count(), 2, "stranger's message.received was gated");
        assert_eq!(fake.request(0).header("x-wb-event"), Some("session.expired"));
        assert_eq!(fake.request(1).header("x-wb-event"), Some("message.received"));
    }

    #[test]
    fn signature_is_a_correct_hmac_sha256() {
        // Cross-check against an independent HMAC-SHA256 computation.
        let body = br#"{"event":"message.received"}"#;
        let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(b"k").unwrap();
        mac.update(body);
        let expect = format!("sha256={}", hex_encode(&mac.finalize().into_bytes()));
        assert_eq!(sign_body("k", body), expect);
        // Different secret → different signature.
        assert_ne!(sign_body("k", body), sign_body("other", body));
    }

    #[test]
    fn backoff_doubles_caps_and_jitters() {
        let base = Duration::from_secs(1);
        for attempt in 0..4u32 {
            let d = backoff_delay(base, attempt);
            let target = base.as_millis() as u64 * (1u64 << attempt);
            assert!(
                d.as_millis() as i64 >= (target as f64 * 0.75) as i64
                    && d.as_millis() as i64 <= (target as f64 * 1.25) as i64,
                "attempt {attempt}: {d:?} vs target {target}ms"
            );
        }
        // Cap: base 60 s at attempt 3 (8×) never exceeds 60 s ±20 %.
        let d = backoff_delay(Duration::from_secs(60), 3);
        assert!(d <= Duration::from_secs(72), "cap + jitter bound");
        assert_eq!(backoff_delay(Duration::ZERO, 3), Duration::ZERO, "tests collapse the waits");
    }

    #[tokio::test]
    async fn url_none_is_a_null_dispatcher() {
        let fake = Arc::new(FakeTransport::new(vec![]));
        let (d, _h) = WebhookDispatcher::start(
            fake.clone(),
            None,
            "s".into(),
            Arc::new(Vec::new()),
            Duration::ZERO,
            WEBHOOK_ATTEMPTS,
        );
        // Must not panic with a closed queue; events are just dropped.
        for i in 0..10 {
            d.emit("message.received", Some(i), serde_json::json!({}));
        }
        assert_eq!(fake.request_count(), 0);
    }
}
