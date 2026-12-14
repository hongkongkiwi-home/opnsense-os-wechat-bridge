//! getupdates long-poll loop (§getupdates). One poller = one cursor.
//! Cursor is persisted only on change (fan-out goes first, hermes rule); the
//! server-suggested `longpolling_timeout_ms` is adopted for the next request
//! timeout; the retry ladder is failure → 2 s, 3 consecutive failures → 30 s
//! then the streak resets (2 s, 2 s, 30 s, 2 s, …); `-14` pauses the poller
//! and emits `session.expired`.

use std::collections::{HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, watch};

use crate::ilink::errors::{classify_fields, IlinkError};
use crate::ilink::types::{message_type, BaseInfo, Message, UpdatesReq, UpdatesResp};
use crate::net::client::Transport;
use crate::net::headers::{build_with_body, IlinkHeaders};
use crate::store::cursor::CursorStore;

/// Server-held long poll window when the response does not suggest one.
pub const DEFAULT_LONGPOLL_MS: u64 = 35_000;
/// Slack over the long-poll window so a normal server hold never client-
/// times out.
const TIMEOUT_SLACK_MS: u64 = 2_000;
/// §getupdates retry ladder (hermes/openclaw): 2 s per failure, 30 s after
/// 3 consecutive failures.
pub const RETRY_DELAY: Duration = Duration::from_secs(2);
pub const BACKOFF_DELAY: Duration = Duration::from_secs(30);
pub const MAX_CONSECUTIVE_FAILURES: u32 = 3;
/// Failed rounds before the poller flags `Unreachable` (wx-bot alerts.ts;
/// ~10 rounds ≈ 30–60 s of ladder backoff).
pub const UNREACHABLE_AFTER_FAILURES: u32 = 10;

/// Fan-out events from the poll loop.
#[derive(Debug)]
pub enum PollEvent {
    /// Deduplicated user messages (message_type 1) in server order.
    Messages(Vec<Message>),
    /// Deduplicated bot-echo (message_type 2) message_ids from the round:
    /// the delivery-confirmation feed for Phase 2. Never fanned out inbound.
    Echoes(Vec<u64>),
    /// `-14`: the session is gone; the engine emits `session.expired` and
    /// the poller pauses (stale_retry) or stops (restart on re-login).
    SessionExpired,
    /// Repeated getupdates transport failures crossed the threshold
    /// (wx-bot `ilink_unreachable`, packages/core/src/alerts.ts) — emitted
    /// once per streak.
    Unreachable,
    /// First successful round after [`PollEvent::Unreachable`] (wx-bot
    /// `recovered`).
    Recovered,
}

/// Upstream redelivers messages (§getupdates): drop by message_id against a
/// bounded set (the journal's last-500 ids once Phase 2 wires it; this
/// in-memory set is the Phase 1 deduper with the same 500-entry bound).
pub struct DedupeSet {
    cap: usize,
    seen: HashSet<u64>,
    order: VecDeque<u64>,
}

impl DedupeSet {
    pub fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            seen: HashSet::new(),
            order: VecDeque::new(),
        }
    }

    /// True (and recorded) when this id was not seen before.
    pub fn check_and_record(&mut self, id: u64) -> bool {
        if !self.seen.insert(id) {
            return false;
        }
        self.order.push_back(id);
        while self.order.len() > self.cap {
            let evicted = self.order.pop_front().expect("non-empty");
            self.seen.remove(&evicted);
        }
        true
    }

    pub fn len(&self) -> usize {
        self.seen.len()
    }

    pub fn is_empty(&self) -> bool {
        self.seen.is_empty()
    }
}

/// Long-poll loop owner. Spawn `run` as a tokio task after QR login.
pub struct Poller {
    pub t: Arc<dyn Transport>,
    pub headers: IlinkHeaders,
    pub cursor: Arc<CursorStore>,
    pub events: mpsc::UnboundedSender<PollEvent>,
    pub shutdown: watch::Receiver<bool>,
    /// Pause after a stale session before probing again (0 = stop until
    /// re-login; WECHAT_STALE_RETRY_HOURS).
    pub stale_retry: Duration,
    /// Ladder tunables (shortened in tests).
    pub retry_delay: Duration,
    pub backoff_delay: Duration,
    /// Pause after a round that returned no messages (the real long poll
    /// holds ~35 s server-side; this only prevents spin on instant fakes).
    pub empty_round_delay: Duration,
    /// In-memory dedupe bound (journal-backed from Phase 2).
    pub dedupe: DedupeSet,
    /// Adopted long-poll window (ms), server-suggested or default.
    longpoll_ms: u64,
    /// Total failed rounds since the last success (unlike the ladder's
    /// streak, never reset by it).
    failures_since_success: u32,
    /// Set when [`PollEvent::Unreachable`] fired; the next success sends
    /// [`PollEvent::Recovered`] and clears it.
    flagged_unreachable: bool,
}

impl Poller {
    pub fn new(
        t: Arc<dyn Transport>,
        headers: IlinkHeaders,
        cursor: Arc<CursorStore>,
        events: mpsc::UnboundedSender<PollEvent>,
        shutdown: watch::Receiver<bool>,
        stale_retry: Duration,
    ) -> Self {
        Self {
            t,
            headers,
            cursor,
            events,
            shutdown,
            stale_retry,
            retry_delay: RETRY_DELAY,
            backoff_delay: BACKOFF_DELAY,
            empty_round_delay: Duration::from_millis(50),
            dedupe: DedupeSet::new(500),
            longpoll_ms: DEFAULT_LONGPOLL_MS,
            failures_since_success: 0,
            flagged_unreachable: false,
        }
    }

    /// Current client timeout for getupdates (adopted window + slack).
    pub fn request_timeout(&self) -> Duration {
        Duration::from_millis(self.longpoll_ms + TIMEOUT_SLACK_MS)
    }

    /// One getupdates round trip. Ok(None) = empty/timeout round, Ok(Some)
    /// = a parsed success response.
    async fn poll_once(&self) -> Result<Option<UpdatesResp>, IlinkError> {
        let req = UpdatesReq {
            get_updates_buf: self.cursor.get(),
            base_info: BaseInfo::new(),
        };
        let http = build_with_body(
            &self.headers,
            "/ilink/bot/getupdates",
            None,
            &serde_json::to_value(&req)?,
        );
        let timeout = self.request_timeout();
        let resp = super::send(&*self.t, http, timeout).await?;
        let body: UpdatesResp = serde_json::from_slice(&resp.body)?;
        Ok(Some(body))
    }

    /// Sleep `d`, returning early (false) when shutdown fires.
    async fn sleep_or_shutdown(&self, d: Duration) -> bool {
        // watch::Receiver::changed needs &mut; a clone inherits the seen-mark
        // so it only wakes on a real change.
        let mut rx = self.shutdown.clone();
        tokio::select! {
            changed = rx.changed() => changed.is_ok() && !*rx.borrow_and_update(),
            _ = tokio::time::sleep(d) => true,
        }
    }

    /// The main loop. Returns when shutdown fires (including mid-poll: the
    /// in-flight request is cancelled — connect + handshake + body read are
    /// otherwise bounded only by the client timeout) or the session expired
    /// with stale_retry == 0 (restart happens on re-login).
    pub async fn run(mut self) {
        let mut consecutive_failures: u32 = 0;
        loop {
            if *self.shutdown.borrow() {
                return;
            }
            let sent_buf = self.cursor.get();
            let mut shutdown_rx = self.shutdown.clone();
            let outcome = tokio::select! {
                // A shutdown must cancel an in-flight poll, not wait out the
                // (up to ~37 s) client timeout.
                _ = shutdown_rx.changed() => return,
                outcome = self.poll_once() => outcome,
            };
            let resp = match outcome {
                Ok(resp) => resp,
                Err(IlinkError::Timeout) => {
                    // A timed-out long poll kept the cursor (§getupdates);
                    // climb the ladder like any other failure.
                    log::debug!("getupdates client timeout; keeping cursor");
                    self.note_failure();
                    if !self.ladder(&mut consecutive_failures).await {
                        return;
                    }
                    continue;
                }
                Err(IlinkError::StaleSession) => {
                    log::warn!("getupdates ret=-14: session expired; pausing poller");
                    let _ = self.events.send(PollEvent::SessionExpired);
                    if self.stale_retry.is_zero() || !self.sleep_or_shutdown(self.stale_retry).await
                    {
                        return;
                    }
                    continue;
                }
                Err(e) => {
                    log::warn!("getupdates failed: {e}");
                    self.note_failure();
                    if !self.ladder(&mut consecutive_failures).await {
                        return;
                    }
                    continue;
                }
            };
            let resp = match resp {
                Some(resp) => resp,
                None => continue,
            };
            // Error field varies by deployment: ret | errcode | code.
            if let Some(err) =
                classify_fields(resp.ret, resp.errcode, resp.code, resp.errmsg.as_deref().unwrap_or(""))
            {
                if matches!(err, IlinkError::StaleSession) {
                    log::warn!("getupdates ret=-14: session expired; pausing poller");
                    let _ = self.events.send(PollEvent::SessionExpired);
                    if self.stale_retry.is_zero()
                        || !self.sleep_or_shutdown(self.stale_retry).await
                    {
                        return;
                    }
                } else {
                    log::warn!("getupdates error: {err}");
                    self.note_failure();
                    if !self.ladder(&mut consecutive_failures).await {
                        return;
                    }
                }
                continue;
            }

            self.note_success();
            consecutive_failures = 0;
            // Adopt the server-suggested long-poll window for the next round.
            if let Some(ms) = resp.longpolling_timeout_ms.filter(|ms| *ms > 0) {
                self.longpoll_ms = ms;
            }
            // Fan out FIRST (hermes: dispatch before persisting the cursor —
            // "must not leave the advanced cursor on disk with this batch
            // undelivered"). Fan-out and persist are synchronous, so a crash
            // between them cannot strike mid-pair; if the persist fails or
            // the process dies before it, the next poll replays the batch
            // and the dedupe set drops already-delivered ids.
            let mut batch: Vec<Message> = Vec::new();
            let mut echoes: Vec<u64> = Vec::new();
            for m in resp.msgs.unwrap_or_default() {
                let Some(id) = m.message_id else {
                    log::warn!(
                        "getupdates message without message_id (seq {:?}); skipped",
                        m.seq
                    );
                    continue;
                };
                if m.is_user_message() {
                    if self.dedupe.check_and_record(id.0) {
                        batch.push(m);
                    }
                } else if m.message_type == Some(message_type::BOT) {
                    // Bot echo (type 2): delivery-confirmation feed only,
                    // never fanned out inbound.
                    if self.dedupe.check_and_record(id.0) {
                        echoes.push(id.0);
                    }
                }
            }
            let delivered = !batch.is_empty() || !echoes.is_empty();
            if !batch.is_empty() {
                let _ = self.events.send(PollEvent::Messages(batch));
            }
            if !echoes.is_empty() {
                let _ = self.events.send(PollEvent::Echoes(echoes));
            }
            // Cursor rule: persist only when it is non-empty AND differs from
            // what we sent (an empty long poll echoes the same buf; an
            // explicit "" must never wipe the cursor — muse `or buf`,
            // hermes truthiness guard).
            if let Some(new_buf) = resp
                .get_updates_buf
                .as_deref()
                .filter(|b| !b.is_empty() && *b != sent_buf)
            {
                match self.cursor.update_if_changed(new_buf) {
                    Ok(true) => log::debug!("cursor advanced"),
                    Ok(false) => {}
                    Err(e) => log::error!("cursor persist failed: {e}"),
                }
            }
            if !delivered && !self.sleep_or_shutdown(self.empty_round_delay).await {
                return;
            }
        }
    }

    /// Failure ladder: sleep retry_delay; every 3rd consecutive failure
    /// sleeps backoff_delay AND resets the streak (hermes: 2 s, 2 s, 30 s,
    /// 2 s, 2 s, 30 s, …). Returns false when shutdown fired.
    async fn ladder(&self, consecutive_failures: &mut u32) -> bool {
        *consecutive_failures += 1;
        let full_streak = *consecutive_failures >= MAX_CONSECUTIVE_FAILURES;
        let delay = if full_streak {
            self.backoff_delay
        } else {
            self.retry_delay
        };
        let awake = self.sleep_or_shutdown(delay).await;
        if full_streak {
            *consecutive_failures = 0;
        }
        awake
    }

    /// Total-failure counter for the unreachable/recovered alert pair
    /// (wx-bot alerts.ts). Emits `Unreachable` once per streak after
    /// UNREACHABLE_AFTER_FAILURES failed rounds.
    fn note_failure(&mut self) {
        self.failures_since_success += 1;
        if self.failures_since_success >= UNREACHABLE_AFTER_FAILURES
            && !self.flagged_unreachable
        {
            self.flagged_unreachable = true;
            log::warn!(
                "getupdates unreachable after {0} failed rounds",
                self.failures_since_success
            );
            let _ = self.events.send(PollEvent::Unreachable);
        }
    }

    /// First success after an `Unreachable` flag emits `Recovered`.
    fn note_success(&mut self) {
        self.failures_since_success = 0;
        if self.flagged_unreachable {
            self.flagged_unreachable = false;
            log::info!("getupdates recovered");
            let _ = self.events.send(PollEvent::Recovered);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ilink::testutil::{FakeTransport, Scripted};
    use crate::net::client::HttpResponse;
    use bytes::Bytes;
    use std::path::PathBuf;

    fn tempdir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "wxbr-poll-{name}-{}-{}",
            std::process::id(),
            crate::net::headers::rand_u32()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn json_resp(v: &serde_json::Value) -> Scripted {
        Scripted::Resp(HttpResponse {
            status: 200,
            headers: vec![("content-type".into(), "application/json".into())],
            body: Bytes::from(v.to_string()),
        })
    }

    const BASE: &str = "https://ilinkai.weixin.qq.com";

    fn user_msg(id: u64) -> serde_json::Value {
        serde_json::json!({
            "seq": id,
            "message_id": id,
            "from_user_id": "peer-a",
            "message_type": 1,
            "message_state": 2,
            "item_list": [{"type": 1, "text_item": {"text": "hi"}}],
            "context_token": "ctx-peer-a"
        })
    }

    fn bot_msg(id: u64) -> serde_json::Value {
        let mut v = user_msg(id);
        v["from_user_id"] = serde_json::json!("bot-10001");
        v["message_type"] = serde_json::json!(2);
        v
    }

    /// Shorten ladder delays, share one Arc'd transport, and let the loop run.
    fn start(name: &str, script: Vec<Scripted>) -> (PathBuf, watch::Sender<bool>, mpsc::UnboundedReceiver<PollEvent>, Arc<FakeTransport>) {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (tx, rx) = mpsc::unbounded_channel();
        let dir = tempdir(name);
        let cursor = Arc::new(CursorStore::load(&dir).unwrap());
        let t = Arc::new(FakeTransport::new_looping(script));
        let mut poller = Poller::new(
            t.clone(),
            IlinkHeaders {
                base_url: BASE.into(),
                token: Some("tok".into()),
                channel_version: crate::net::headers::CHANNEL_VERSION.into(),
            },
            cursor,
            tx,
            shutdown_rx,
            Duration::from_millis(30),
        );
        poller.retry_delay = Duration::from_millis(20);
        poller.backoff_delay = Duration::from_millis(60);
        poller.empty_round_delay = Duration::from_millis(5);
        tokio::spawn(poller.run());
        (dir, shutdown_tx, rx, t)
    }

    async fn next_event(rx: &mut mpsc::UnboundedReceiver<PollEvent>) -> PollEvent {
        rx.recv().await.expect("poller dropped the event channel")
    }

    /// Wait until the transport has recorded at least `n` requests.
    async fn until_requests(t: &FakeTransport, n: usize) {
        for _ in 0..500 {
            if t.request_count() >= n {
                return;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        panic!("transport never saw {n} requests (saw {})", t.request_count());
    }

    #[tokio::test]
    async fn cursor_persisted_only_on_change_and_echo_keeps_cursor() {
        let (dir, shutdown_tx, mut rx, t) = start("cursor", vec![
            // R1: empty echo of the initial "" cursor → not persisted.
            json_resp(&serde_json::json!({"ret":0,"get_updates_buf":"","msgs":[]})),
            // R2: real batch with a new cursor → persisted.
            json_resp(&serde_json::json!({"ret":0,"get_updates_buf":"buf-two","msgs":[user_msg(101)]})),
            // R3: server echoes an explicit "" (not the sent buf) — must NOT
            // wipe the persisted cursor (muse `or buf` guard).
            json_resp(&serde_json::json!({"ret":0,"get_updates_buf":"","msgs":[]})),
            // R4+: empty poll echoing buf-two → stays buf-two (looping tail).
            json_resp(&serde_json::json!({"ret":0,"get_updates_buf":"buf-two","msgs":[]})),
        ]);

        let ev = next_event(&mut rx).await;
        match ev {
            PollEvent::Messages(m) => assert_eq!(m[0].message_id.unwrap().0, 101),
            other => panic!("want messages, got {other:?}"),
        }
        // Let the loop advance past the echo rounds before asserting.
        tokio::time::sleep(Duration::from_millis(40)).await;

        // R1 carried the initial empty buf, R2 also (cursor not yet updated),
        // R3 the new one.
        assert_eq!(t.request(0).body_json()["get_updates_buf"], serde_json::json!(""));
        assert_eq!(t.request(1).body_json()["get_updates_buf"], serde_json::json!(""));
        assert_eq!(t.request(2).body_json()["get_updates_buf"], serde_json::json!("buf-two"));
        // Cursor file holds buf-two, written once (echo rounds — including
        // the explicit "" echo — never rewrite).
        let path = crate::store::cursor::cursor_path(&dir);
        let first = std::fs::read(&path).unwrap();
        tokio::time::sleep(Duration::from_millis(40)).await;
        let second = std::fs::read(&path).unwrap();
        assert_eq!(first, second);
        let state: serde_json::Value = serde_json::from_slice(&first).unwrap();
        assert_eq!(state["get_updates_buf"], serde_json::json!("buf-two"));
        // And the empty-echo round really happened after the persist.
        assert_eq!(t.request(3).body_json()["get_updates_buf"], serde_json::json!("buf-two"));

        shutdown_tx.send(true).unwrap();
    }

    #[tokio::test]
    async fn adopts_server_suggested_timeout() {
        let (_dir, shutdown_tx, mut rx, t) = start("timeout-adopt", vec![
            json_resp(&serde_json::json!({"ret":0,"get_updates_buf":"b","longpolling_timeout_ms":9000})),
            json_resp(&serde_json::json!({"ret":0,"get_updates_buf":"b"})),
        ]);
        // Default client timeout: 35 s window + 2 s slack.
        until_requests(&t, 1).await;
        assert_eq!(t.request(0).timeout, Duration::from_millis(35_000 + 2_000));
        // After the suggestion is adopted: 9 s + slack.
        until_requests(&t, 2).await;
        assert_eq!(t.request(1).timeout, Duration::from_millis(9_000 + 2_000));
        shutdown_tx.send(true).unwrap();
        let _ = rx.recv().await;
    }

    #[tokio::test]
    async fn dedupe_drops_replayed_message_ids() {
        let (_dir, shutdown_tx, mut rx, _t) = start("dedupe", vec![
            json_resp(&serde_json::json!({"ret":0,"get_updates_buf":"b1","msgs":[user_msg(101)]})),
            // Same message redelivered under a new cursor → dropped.
            json_resp(&serde_json::json!({"ret":0,"get_updates_buf":"b2","msgs":[user_msg(101)]})),
            // A fresh message → delivered.
            json_resp(&serde_json::json!({"ret":0,"get_updates_buf":"b3","msgs":[user_msg(102)]})),
            json_resp(&serde_json::json!({"ret":0,"get_updates_buf":"b3"})),
        ]);
        match next_event(&mut rx).await {
            PollEvent::Messages(m) => assert_eq!(m[0].message_id.unwrap().0, 101),
            other => panic!("want messages, got {other:?}"),
        }
        // The only following event is message 102 — 101 was replayed & dropped.
        match next_event(&mut rx).await {
            PollEvent::Messages(m) => assert_eq!(m[0].message_id.unwrap().0, 102),
            other => panic!("want messages, got {other:?}"),
        }
        assert!(rx.try_recv().is_err(), "no further fan-out expected");
        shutdown_tx.send(true).unwrap();
    }

    #[tokio::test]
    async fn bot_echoes_are_never_fanned_out() {
        let (_dir, shutdown_tx, mut rx, _t) = start("echo", vec![
            json_resp(&serde_json::json!({"ret":0,"get_updates_buf":"b1","msgs":[bot_msg(201), user_msg(202)]})),
            json_resp(&serde_json::json!({"ret":0,"get_updates_buf":"b1"})),
        ]);
        // Inbound fan-out carries ONLY the type-1 message.
        match next_event(&mut rx).await {
            PollEvent::Messages(m) => {
                assert_eq!(m.len(), 1);
                assert_eq!(m[0].message_id.unwrap().0, 202);
            }
            other => panic!("want messages, got {other:?}"),
        }
        // Bot echoes (type 2) ride their own event as bare message_ids.
        match next_event(&mut rx).await {
            PollEvent::Echoes(ids) => assert_eq!(ids, vec![201]),
            other => panic!("want echoes, got {other:?}"),
        }
        assert!(rx.try_recv().is_err(), "nothing else expected");
        shutdown_tx.send(true).unwrap();
    }

    #[tokio::test]
    async fn backoff_ladder_times_are_applied() {
        let (_dir, shutdown_tx, _rx, t) = start("ladder", vec![
            Scripted::Timeout,
            Scripted::Timeout,
            // 3rd consecutive failure → full backoff (60 ms) + streak reset.
            Scripted::Timeout,
            // 4th failure starts a FRESH streak → short retry (20 ms), not
            // another backoff (hermes pattern 2 s, 2 s, 30 s, 2 s, …).
            Scripted::Timeout,
            json_resp(&serde_json::json!({"ret":0,"get_updates_buf":"b","msgs":[]})),
        ]);
        until_requests(&t, 5).await;
        // Gaps between consecutive requests are the ladder sleeps (+ noise).
        let gap = |a: usize, b: usize| t.request(b).sent_at - t.request(a).sent_at;
        assert!(gap(0, 1) >= Duration::from_millis(15), "1st failure → retry");
        assert!(gap(1, 2) >= Duration::from_millis(15), "2nd failure → retry");
        assert!(
            gap(2, 3) >= Duration::from_millis(55),
            "3rd failure → 60 ms backoff, got {:#?}",
            gap(2, 3)
        );
        assert!(
            gap(3, 4) < Duration::from_millis(45),
            "streak must reset after a full backoff (4th gap ≈ retry, got {:#?})",
            gap(3, 4)
        );
        shutdown_tx.send(true).unwrap();
    }

    #[test]
    fn unreachable_and_recovered_fire_once_per_streak() {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let dir = tempdir("alert-pair");
        let t = Arc::new(FakeTransport::new_looping(vec![]));
        let mut poller = Poller::new(
            t.clone(),
            IlinkHeaders {
                base_url: BASE.into(),
                token: Some("tok".into()),
                channel_version: crate::net::headers::CHANNEL_VERSION.into(),
            },
            Arc::new(CursorStore::load(&dir).unwrap()),
            tx,
            shutdown_rx,
            Duration::from_secs(1),
        );
        for _ in 0..UNREACHABLE_AFTER_FAILURES {
            poller.note_failure();
        }
        assert!(matches!(rx.try_recv(), Ok(PollEvent::Unreachable)));
        assert!(rx.try_recv().is_err(), "Unreachable fires once per streak");
        poller.note_success();
        assert!(matches!(rx.try_recv(), Ok(PollEvent::Recovered)));
        assert!(rx.try_recv().is_err());
        // A fresh streak fires again; a success mid-streak never does.
        for _ in 0..(UNREACHABLE_AFTER_FAILURES - 1) {
            poller.note_failure();
        }
        assert!(rx.try_recv().is_err(), "no early fire below the threshold");
        poller.note_success();
        assert!(rx.try_recv().is_err(), "success without flag sends nothing");
        for _ in 0..UNREACHABLE_AFTER_FAILURES {
            poller.note_failure();
        }
        assert!(matches!(rx.try_recv(), Ok(PollEvent::Unreachable)));
        let _ = shutdown_tx.send(true);
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[tokio::test]
    async fn stale_session_emits_event_then_pauses_or_stops() {
        // stale_retry = 30 ms: event fires, poller resumes probing.
        let (_dir, shutdown_tx, mut rx, _t) = start("stale-retry", vec![
            json_resp(&serde_json::json!({"ret":-14,"errmsg":"session expired"})),
            json_resp(&serde_json::json!({"ret":0,"get_updates_buf":"b"})),
        ]);
        let ev = next_event(&mut rx).await;
        assert!(matches!(ev, PollEvent::SessionExpired));
        tokio::time::sleep(Duration::from_millis(80)).await;
        shutdown_tx.send(true).unwrap();

        // stale_retry = 0: poller stops after the event (restart on re-login).
        let (shutdown_tx2, shutdown_rx2) = watch::channel(false);
        let (tx2, mut rx2) = mpsc::unbounded_channel();
        let dir = tempdir("stale-stop");
        let cursor = Arc::new(CursorStore::load(&dir).unwrap());
        let mut poller2 = Poller::new(
            Arc::new(FakeTransport::new(vec![json_resp(
                &serde_json::json!({"ret":-14,"errmsg":"session expired"}),
            )])),
            IlinkHeaders {
                base_url: BASE.into(),
                token: Some("tok".into()),
                channel_version: crate::net::headers::CHANNEL_VERSION.into(),
            },
            cursor,
            tx2,
            shutdown_rx2,
            Duration::ZERO,
        );
        poller2.retry_delay = Duration::from_millis(1);
        poller2.backoff_delay = Duration::from_millis(2);
        let handle2 = tokio::spawn(poller2.run());
        let ev2 = next_event(&mut rx2).await;
        assert!(matches!(ev2, PollEvent::SessionExpired));
        let finished = tokio::time::timeout(Duration::from_millis(500), handle2).await;
        assert!(finished.is_ok(), "poller must stop on stale session when stale_retry=0");
        drop(shutdown_tx2);
    }

    #[tokio::test]
    async fn muse_style_code_field_stale_is_recognized() {
        let (_dir, shutdown_tx, mut rx, _t) = start("code-field", vec![
            json_resp(&serde_json::json!({"code":-14,"errmsg":"session expired"})),
            json_resp(&serde_json::json!({"ret":0,"get_updates_buf":"b"})),
        ]);
        let ev = next_event(&mut rx).await;
        assert!(matches!(ev, PollEvent::SessionExpired));
        shutdown_tx.send(true).unwrap();
    }

    #[tokio::test]
    async fn shutdown_cancels_an_in_flight_poll() {
        // The scripted request never resolves: the poller is parked inside
        // poll_once when the shutdown fires. run() must still exit promptly
        // (select! on the shutdown watcher), not wait out the client timeout.
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let dir = tempdir("shutdown-hang");
        let cursor = Arc::new(CursorStore::load(&dir).unwrap());
        let t = Arc::new(FakeTransport::new(vec![Scripted::Hang]));
        let mut poller = Poller::new(
            t.clone(),
            IlinkHeaders {
                base_url: BASE.into(),
                token: Some("tok".into()),
                channel_version: crate::net::headers::CHANNEL_VERSION.into(),
            },
            cursor,
            tx,
            shutdown_rx,
            Duration::ZERO,
        );
        poller.empty_round_delay = Duration::from_millis(5);
        let handle = tokio::spawn(poller.run());
        until_requests(&t, 1).await;
        shutdown_tx.send(true).unwrap();
        let finished =
            tokio::time::timeout(Duration::from_millis(1000), handle).await;
        assert!(
            finished.is_ok(),
            "shutdown must cancel an in-flight poll and exit the loop"
        );
        assert!(rx.try_recv().is_err(), "a hung poll must not have fanned out");
    }

    #[tokio::test]
    async fn batch_is_fanned_out_even_when_cursor_persist_fails() {
        // Dispatch-before-persist (hermes): a failed cursor write must never
        // cost the batch — the next poll replays it and dedupe drops what
        // was already delivered.
        let dir = tempdir("persist-fail");
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let cursor = Arc::new(CursorStore::load(&dir).unwrap());
        let t = Arc::new(FakeTransport::new_looping(vec![
            json_resp(&serde_json::json!({"ret":0,"get_updates_buf":"buf-x","msgs":[user_msg(101)]})),
        ]));
        let mut poller = Poller::new(
            t,
            IlinkHeaders {
                base_url: BASE.into(),
                token: Some("tok".into()),
                channel_version: crate::net::headers::CHANNEL_VERSION.into(),
            },
            cursor,
            tx,
            shutdown_rx,
            Duration::ZERO,
        );
        poller.empty_round_delay = Duration::from_millis(5);
        // Read-only data dir → the cursor tmp-write fails.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        }
        tokio::spawn(poller.run());
        match next_event(&mut rx).await {
            PollEvent::Messages(m) => assert_eq!(m[0].message_id.unwrap().0, 101),
            other => panic!("want messages despite persist failure, got {other:?}"),
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        shutdown_tx.send(true).unwrap();
    }

    #[tokio::test]
    async fn malformed_message_skipped_others_fan_out() {
        // One malformed entry in msgs[] must not fail the whole round (the
        // parse used to fail → ladder → same buf resent forever).
        let (_dir, shutdown_tx, mut rx, _t) = start("malformed", vec![
            json_resp(&serde_json::json!({"ret":0,"get_updates_buf":"b1","msgs":[
                user_msg(301),
                {"seq": 9, "item_list": [{"type": "not-a-number"}]},
                user_msg(302)
            ]})),
            json_resp(&serde_json::json!({"ret":0,"get_updates_buf":"b1"})),
        ]);
        match next_event(&mut rx).await {
            PollEvent::Messages(m) => {
                let ids: Vec<u64> = m.iter().map(|m| m.message_id.unwrap().0).collect();
                assert_eq!(ids, vec![301, 302], "good messages delivered, bad skipped");
            }
            other => panic!("want messages, got {other:?}"),
        }
        assert!(rx.try_recv().is_err(), "no echoes expected");
        shutdown_tx.send(true).unwrap();
    }

    #[test]
    fn dedupe_set_bounds_at_cap() {
        let mut set = DedupeSet::new(3);
        assert!(set.check_and_record(1));
        assert!(set.check_and_record(2));
        assert!(set.check_and_record(3));
        assert!(!set.check_and_record(1), "1 still in set");
        assert!(set.check_and_record(4), "4 evicts oldest");
        assert!(set.check_and_record(1), "1 was evicted");
        assert_eq!(set.len(), 3);
    }
}
