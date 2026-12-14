//! Signed webhook fan-out (§Canonical API webhook outbound): `POST` JSON
//! with `X-WB-Signature: sha256=<hex hmac(body)>`, `X-WB-Event`, and
//! `X-WB-Message-Id`. Concurrency model: events are delivered by one
//! spawned task each behind an in-flight cap (WEBHOOK_MAX_INFLIGHT), so a
//! slow endpoint cannot head-of-line block later events; delivery order
//! is therefore NOT FIFO. The queue is bounded at WEBHOOK_QUEUE_CAP:
//! when full the OLDEST queued event is dropped with a logged error
//! (newest kept — the receiver most needs current state). Retries: 5
//! attempts, 1 s→60 s exponential backoff (+ ±20 % jitter), then the
//! event is dropped with a logged error (the SSE bus still has it).
//! WECHAT_ALLOWED_SENDERS gates user-scoped events.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use hmac::{Hmac, Mac};
use sha2::Sha256;
use tokio::sync::{Notify, Semaphore};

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
/// Concurrent in-flight deliveries (a slow endpoint blocks its own
/// retries, never the events queued behind it).
pub const WEBHOOK_MAX_INFLIGHT: usize = 8;
/// Queued-event bound; overflow drops the OLDEST queued event (logged).
pub const WEBHOOK_QUEUE_CAP: usize = 256;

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

/// Bounded drop-oldest queue shared by emitters and the worker.
struct Queue {
    inner: std::sync::Mutex<VecDeque<WebhookEvent>>,
    notify: Notify,
    closed: AtomicBool,
    cap: usize,
}

/// Dispatch handle: `emit`/`emit_alert` enqueue, the worker signs and POSTs.
/// Dropping the dispatcher closes the queue; the worker drains in-flight
/// deliveries and exits. Clones share the same queue and worker (re-login
/// hands a fresh handle to each rebuilt engine).
#[derive(Clone)]
pub struct WebhookDispatcher {
    url: Option<String>,
    secret: String,
    /// User ids allowed to trigger webhook fan-out (empty = all). Alerts
    /// (no user) always fan out.
    allowed_senders: Arc<Vec<String>>,
    queue: Arc<Queue>,
}

impl Drop for WebhookDispatcher {
    fn drop(&mut self) {
        self.queue.closed.store(true, Ordering::SeqCst);
        self.queue.notify.notify_one();
    }
}

impl WebhookDispatcher {
    /// Start the delivery worker with the default bounds. A `None` url
    /// returns a null dispatcher that drops events without spawning
    /// anything.
    pub fn start(
        transport: Arc<dyn Transport>,
        url: Option<String>,
        secret: String,
        allowed_senders: Arc<Vec<String>>,
        backoff_base: Duration,
        attempts: u32,
    ) -> (Self, tokio::task::JoinHandle<()>) {
        Self::start_bounded(
            transport,
            url,
            secret,
            allowed_senders,
            backoff_base,
            attempts,
            WEBHOOK_QUEUE_CAP,
            WEBHOOK_MAX_INFLIGHT,
        )
    }

    /// As `start`, with explicit queue / in-flight bounds (tests use tiny
    /// bounds to exercise overflow and head-of-line behavior).
    #[allow(clippy::too_many_arguments)] // mirrors `start` + the two bounds
    pub fn start_bounded(
        transport: Arc<dyn Transport>,
        url: Option<String>,
        secret: String,
        allowed_senders: Arc<Vec<String>>,
        backoff_base: Duration,
        attempts: u32,
        queue_cap: usize,
        max_inflight: usize,
    ) -> (Self, tokio::task::JoinHandle<()>) {
        let queue = Arc::new(Queue {
            inner: std::sync::Mutex::new(VecDeque::new()),
            notify: Notify::new(),
            closed: AtomicBool::new(false),
            cap: queue_cap.max(1),
        });
        let this = Self {
            url: url.clone(),
            secret: secret.clone(),
            allowed_senders: allowed_senders.clone(),
            queue: queue.clone(),
        };
        let handle = match url {
            Some(url) => tokio::spawn(worker(
                queue,
                transport,
                url,
                secret,
                allowed_senders,
                backoff_base,
                attempts,
                max_inflight,
            )),
            None => {
                // Nothing configured: hold the handle until the dispatcher
                // is dropped (events emitted before that are dropped).
                tokio::spawn(async move {
                    loop {
                        if queue.closed.load(Ordering::SeqCst) {
                            break;
                        }
                        queue.notify.notified().await;
                    }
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
        let ev = WebhookEvent {
            event: event.to_string(),
            message_id,
            body,
        };
        {
            let mut q = self.queue.inner.lock().unwrap_or_else(|e| e.into_inner());
            if q.len() >= self.queue.cap {
                // Bounded queue, drop-OLDEST: the newest event is the one
                // the receiver most needs; the loss is loud.
                if let Some(dropped) = q.pop_front() {
                    log::error!(
                        "webhook queue overflow: dropped oldest event '{}' (cap {})",
                        dropped.event,
                        self.queue.cap
                    );
                }
            }
            q.push_back(ev);
        }
        self.queue.notify.notify_one();
    }

    /// True when a webhook endpoint is configured (events are delivered,
    /// not just dropped by the null dispatcher).
    pub fn configured(&self) -> bool {
        self.url.is_some()
    }
}

#[allow(clippy::too_many_arguments)] // queue + transport + signing + retry knobs
async fn worker(
    queue: Arc<Queue>,
    transport: Arc<dyn Transport>,
    url: String,
    secret: String,
    _allowed_senders: Arc<Vec<String>>,
    backoff_base: Duration,
    attempts: u32,
    max_inflight: usize,
) {
    let inflight = Arc::new(Semaphore::new(max_inflight.max(1)));
    loop {
        // Acquire the permit BEFORE popping: the cap applies to taken
        // events, so an event dropped from the queue by overflow can
        // never deliver late, and a slow endpoint blocks only its own
        // retries — later events spawn their own tasks.
        let permit = inflight
            .clone()
            .acquire_owned()
            .await
            .expect("semaphore is never closed");
        let ev = {
            let mut q = queue.inner.lock().unwrap_or_else(|e| e.into_inner());
            q.pop_front()
        };
        let Some(ev) = ev else {
            if queue.closed.load(Ordering::SeqCst) {
                break;
            }
            queue.notify.notified().await;
            continue; // permit drops with the iteration
        };
        // One task per event: delivery (and its retries) never blocks the
        // events queued behind it.
        let transport = transport.clone();
        let url = url.clone();
        let secret = secret.clone();
        tokio::spawn(async move {
            deliver_event(&*transport, &url, &secret, ev, backoff_base, attempts).await;
            drop(permit);
        });
    }
}

/// Sign and POST one event with the retry/backoff loop (§Canonical
/// webhook outbound). Dropped with a logged error after `attempts`.
async fn deliver_event(
    transport: &dyn Transport,
    url: &str,
    secret: &str,
    ev: WebhookEvent,
    backoff_base: Duration,
    attempts: u32,
) {
    let body = match serde_json::to_vec(&ev.body) {
        Ok(body) => body,
        Err(e) => {
            log::error!("webhook event {} not serializable: {e}", ev.event);
            return;
        }
    };
    let signature = sign_body(secret, &body);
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
                url,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ilink::testutil::{FakeTransport, RecordedRequest};
        use std::time::Instant;
    use bytes::Bytes;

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
        // Delivery is concurrent, so only membership is asserted, not order.
        let events: Vec<String> = (0..fake.request_count())
            .filter_map(|i| fake.request(i).header("x-wb-event").map(str::to_string))
            .collect();
        assert!(events.contains(&"session.expired".to_string()), "alert fanned out: {events:?}");
        assert!(events.contains(&"message.received".to_string()), "allowed sender fanned out: {events:?}");
    }

    /// Transport whose FIRST request parks until released — models a slow
    /// endpoint so tests can observe head-of-line / queue behavior.
    struct GatedTransport {
        state: Arc<GatedState>,
    }

    struct GatedState {
        requests: std::sync::Mutex<Vec<RecordedRequest>>,
        first_seen: Notify,
        release: Notify,
    }

    impl GatedTransport {
        fn new() -> Self {
            Self {
                state: Arc::new(GatedState {
                    requests: std::sync::Mutex::new(Vec::new()),
                    first_seen: Notify::new(),
                    release: Notify::new(),
                }),
            }
        }

        fn release(&self) {
            self.state.release.notify_one();
        }

        fn count(&self) -> usize {
            self.state.requests.lock().unwrap().len()
        }

        fn events(&self) -> Vec<String> {
            (0..self.count())
                .filter_map(|i| {
                    self.state.requests.lock().unwrap()[i]
                        .header("x-wb-event")
                        .map(str::to_string)
                })
                .collect()
        }
    }

    impl Transport for GatedTransport {
        fn request(
            &self,
            method: http::Method,
            url: &str,
            headers: &[(String, String)],
            body: Option<Bytes>,
            _timeout: std::time::Duration,
            _max_body: Option<usize>,
        ) -> futures_util::future::BoxFuture<'_, Result<crate::net::client::HttpResponse, crate::net::client::NetError>> {
            let n = {
                let mut reqs = self.state.requests.lock().unwrap();
                reqs.push(RecordedRequest {
                    method: method.to_string(),
                    url: url.to_string(),
                    headers: headers.to_vec(),
                    body: body.as_deref().map(<[u8]>::to_vec),
                    timeout: _timeout,
                    sent_at: std::time::Instant::now(),
                });
                reqs.len() - 1
            };
            let state = self.state.clone();
            Box::pin(async move {
                if n == 0 {
                    state.first_seen.notify_one();
                    state.release.notified().await;
                }
                Ok(crate::net::client::HttpResponse {
                    status: 200,
                    headers: vec![("content-type".into(), "application/json".into())],
                    body: Bytes::from_static(b"{\"ok\":true}"),
                })
            })
        }
    }

    #[tokio::test]
    async fn slow_endpoint_does_not_delay_subsequent_events() {
        let gated = Arc::new(GatedTransport::new());
        let (d, _h) = WebhookDispatcher::start_bounded(
            gated.clone(),
            Some("http://127.0.0.1:9123/hook".into()),
            "s".into(),
            Arc::new(Vec::new()),
            Duration::ZERO,
            1,
            4, // in-flight cap ≥ 2: a blocked delivery leaves room for others
            8,
        );
        d.emit("first.slow", None, serde_json::json!({}));
        // Wait until the slow request is in flight.
        let deadline = Instant::now() + Duration::from_secs(2);
        while gated.count() == 0 {
            assert!(Instant::now() < deadline, "first request never started");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // The second event must be delivered while the first is stuck.
        d.emit("second.fast", None, serde_json::json!({}));
        let deadline = Instant::now() + Duration::from_secs(2);
        while gated.count() < 2 {
            assert!(Instant::now() < deadline, "second event was head-of-line blocked");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(gated.events(), vec!["first.slow", "second.fast"]);
        gated.release();
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(gated.count(), 2, "no retry storm after release");
    }

    #[tokio::test]
    async fn queue_overflow_drops_the_oldest_with_log() {
        let gated = Arc::new(GatedTransport::new());
        // Queue cap 1 + in-flight 1: e1 blocks in flight, e2 queues, e3
        // overflows → e2 (oldest queued) is dropped and e3 is delivered.
        let (d, _h) = WebhookDispatcher::start_bounded(
            gated.clone(),
            Some("http://127.0.0.1:9123/hook".into()),
            "s".into(),
            Arc::new(Vec::new()),
            Duration::ZERO,
            1,
            1, // queue cap
            1, // in-flight cap
        );
        d.emit("keep.first", None, serde_json::json!({}));
        let deadline = Instant::now() + Duration::from_secs(2);
        while gated.count() == 0 {
            assert!(Instant::now() < deadline, "first request never started");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        d.emit("drop.oldest", None, serde_json::json!({})); // queued
        tokio::time::sleep(Duration::from_millis(20)).await;
        d.emit("keep.third", None, serde_json::json!({})); // overflows → drops drop.oldest
        gated.release();
        let deadline = Instant::now() + Duration::from_secs(2);
        while gated.count() < 2 {
            assert!(Instant::now() < deadline, "third event never delivered");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
        let events = gated.events();
        assert!(events.contains(&"keep.first".to_string()));
        assert!(events.contains(&"keep.third".to_string()), "{events:?}");
        assert!(!events.contains(&"drop.oldest".to_string()), "oldest queued event dropped: {events:?}");
        assert_eq!(gated.count(), 2, "exactly the kept pair was delivered");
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
