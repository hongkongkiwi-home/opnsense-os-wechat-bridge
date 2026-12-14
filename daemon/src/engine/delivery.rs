//! The delivery state machine (§Delivery protection — "the 10-message
//! reality, productized"). Per contact: `consecutive_sends` since the last
//! inbound; the 10th send carries a warning; further sends are buffered
//! until the user replies (auto-flush) or a pull forces a flush. Sends are
//! never auto-retried when the outcome is uncertain (muse double-send
//! rule); request_id idempotency guards API consumers against replays.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::ilink::errors::IlinkError;
use crate::ilink::send::SendOutcome;
use crate::store::contacts::{ContactStore, DeliveryStatus};
use crate::store::pending::{BlockedReason, PendingEntry, PendingState, PendingStore};
use crate::store::unix_now;

/// The one-liner appended to the 10th consecutive send (yuuouu-style,
/// English per §Task 2.4).
pub const WARN_FOOTER: &str =
    "> [!] reply limit reached (~10 messages) — reply to the bot to reset; buffered messages: /api/v1/pull";

/// Upstream blocks a bot after ~10 consecutive outbound messages with no
/// reply; the counter resets on any inbound from that user.
pub const QUOTA_LIMIT: u32 = 10;

/// TTL classes (§Task 2.4): 72 h normal / 24 h time-sensitive / 168 h
/// media. `pending_ttl_hours` (WECHAT_PENDING_TTL_HOURS) overrides the
/// normal class; 0 disables sweeping entirely.
pub const TTL_TIME_SENSITIVE_H: u64 = 24;
pub const TTL_MEDIA_H: u64 = 168;

/// Idempotency-map and delivery-stage-map bounds (in-memory, §State).
const IDEM_MAP_CAP: usize = 1024;
const STAGE_MAP_CAP: usize = 2048;

/// What `reserve` decided for one outbound message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Under the limit — send directly.
    Allow,
    /// The 10th consecutive send: allowed, but append [`WARN_FOOTER`].
    Warn,
    /// Do not send; buffer with this reason.
    Buffer { reason: BlockedReason },
}

/// Delivery stage surfaced by `GET /api/v1/delivery?id=…` (§Canonical API).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryStage {
    /// Sent and acked with a message_id before any echo confirmation.
    Direct { message_id: u64 },
    /// Direct send later confirmed by the bot-echo round trip.
    /// (Plan extension beyond §State's stage table: the plan stops at
    /// `direct`; `confirmed` adds the bot-echo round-trip signal so
    /// /api/v1/delivery can distinguish acked from echo-confirmed.)
    Confirmed { message_id: u64 },
    /// Acked without message_id, or timed out — may or may not have arrived.
    AcceptedUnconfirmed,
    /// Sitting in the pending queue.
    Buffered { entry_id: String },
    /// Buffered message that went out on a flush/pull.
    Pulled { message_id: u64 },
    /// Buffered message whose flush ended uncertain.
    Uncertain,
    /// TTL-sweeper or hard failure dropped it.
    Discarded,
    Failed { error: String },
}

/// sha256 fingerprint `user_id \0 text \0 source` (§Task 2.4 idempotency).
pub fn fingerprint(user_id: &str, text: &str, source: &str) -> String {
    let mut h = Sha256::new();
    h.update(user_id.as_bytes());
    h.update([0u8]);
    h.update(text.as_bytes());
    h.update([0u8]);
    h.update(source.as_bytes());
    hex(&h.finalize())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Recorded result of a request_id, replayed verbatim on duplicate.
#[derive(Debug, Clone, PartialEq)]
pub struct IdemRecord {
    pub fingerprint: String,
    pub stage: DeliveryStage,
    pub buffered: bool,
    pub at: u64,
    /// True while the send is in flight (intent recorded before the send
    /// future runs); `record_request_id` clears it with the final stage.
    pub in_flight: bool,
}

/// Outcome of checking a request_id against the idempotency map.
#[derive(Debug, Clone, PartialEq)]
pub enum IdemCheck {
    /// New request — proceed and call `record_request_id` afterwards.
    First,
    /// Same request_id + same fingerprint: replay the original result.
    Replay(IdemRecord),
    /// Same request_id, different payload: refuse.
    Conflict,
}

/// Why a flush stopped early.
#[derive(Debug, Clone, PartialEq)]
pub enum FlushStop {
    Budget,
    Uncertain,
    ApiLimit,
    /// The per-contact reserve returned Buffer (quota_10, or muted with
    /// the same stop semantics): the flush must not bypass the reply
    /// limit, so it stops and the current entry stays Pending.
    Quota10,
    Failed(String),
    QueueEmpty,
}

/// Result of one flush.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FlushReport {
    /// (entry_id, message_id) of every message that went out.
    pub flushed: Vec<(String, u64)>,
    /// Entries skipped as unflushable (bytes-less media metadata, empty
    /// text): discarded with a `send_error` payload note and a Failed
    /// stage, then the flush continued past them.
    pub discarded: Vec<String>,
    pub stopped_reason: Option<FlushStop>,
}

/// The engine's outbound gate: reserve decisions, send-result accounting,
/// inbound resets + auto-flush orchestration, TTL sweeping, idempotency.
pub struct OutboundGate {
    contacts: Arc<ContactStore>,
    pending: Arc<PendingStore>,
    /// WECHAT_AUTO_FLUSH (default on).
    auto_flush: bool,
    /// WECHAT_PENDING_TTL_HOURS for the normal class (0 disables sweeping).
    pending_ttl_hours: u64,
    /// request_id → record (in-memory; FIFO eviction at the cap).
    idem: Mutex<(HashMap<String, IdemRecord>, VecDeque<String>)>,
    /// delivery id → stage record (in-memory; FIFO eviction at the cap).
    stages: Mutex<(HashMap<String, DeliveryStage>, VecDeque<String>)>,
}

impl OutboundGate {
    pub fn new(
        contacts: Arc<ContactStore>,
        pending: Arc<PendingStore>,
        auto_flush: bool,
        pending_ttl_hours: u64,
    ) -> Self {
        Self {
            contacts,
            pending,
            auto_flush,
            pending_ttl_hours,
            idem: Mutex::new((HashMap::new(), VecDeque::new())),
            stages: Mutex::new((HashMap::new(), VecDeque::new())),
        }
    }

    /// §Delivery: ≥10 consecutive sends → Buffer(quota_10); ==9 → Warn
    /// (the 10th send carries the footer); muted contacts buffer with
    /// `Muted`. Read-only: state changes happen in `buffer` /
    /// `register_send_result`.
    pub fn reserve(&self, user_id: &str) -> Decision {
        let Some(c) = self.contacts.get(user_id) else {
            // A contact that never messaged the bot: iLink has no contact
            // enumeration, so a first send to an unknown id is still tried
            // (it will learn the contact on reply); the upstream limit
            // starts from zero either way.
            return Decision::Allow;
        };
        let now = unix_now();
        if c.muted_until.is_some_and(|until| until > now) {
            return Decision::Buffer { reason: BlockedReason::Muted };
        }
        if c.consecutive_sends >= QUOTA_LIMIT {
            return Decision::Buffer { reason: BlockedReason::Quota10 };
        }
        if c.consecutive_sends == QUOTA_LIMIT - 1 {
            return Decision::Warn;
        }
        Decision::Allow
    }

    /// Buffer one outbound message: append to the pending queue, mark the
    /// contact Buffering, name the buffered batch (`pending_session_id`,
    /// set on the first buffer of a contact window and cleared when the
    /// queue drains), record the Buffered stage. Returns the entry.
    #[allow(clippy::too_many_arguments)] // explicit §State fields; internal ctor
    pub fn buffer(
        &self,
        user_id: &str,
        kind: &str,
        payload: serde_json::Value,
        source: &str,
        reason: BlockedReason,
        request_id: Option<&str>,
        fp: Option<&str>,
        time_sensitive: bool,
    ) -> std::io::Result<PendingEntry> {
        // yuuouu parity: one session id per buffered batch (ofs_<epoch>_<hex8>).
        if self.contacts.get(user_id).is_none_or(|c| c.pending_session_id.is_none()) {
            let id = format!("ofs_{}_{:08x}", unix_now(), crate::net::headers::rand_u32());
            let _ = self.contacts.set_pending_session(user_id, Some(id));
        }
        let mut entry = PendingEntry::new(user_id, kind, payload, source);
        entry.blocked_reason = Some(reason);
        entry.request_id = request_id.map(str::to_string);
        entry.fingerprint = fp.map(str::to_string);
        entry.time_sensitive = time_sensitive;
        let entry = self.pending.add(entry)?;
        self.contacts.set_delivery_status(user_id, DeliveryStatus::Buffering)?;
        self.record_stage(
            &Self::delivery_id(&entry, request_id),
            DeliveryStage::Buffered { entry_id: entry.id.clone() },
        );
        Ok(entry)
    }

    /// §Task 2.4 `register_send_result`: Sent → count += chunk count
    /// (one API call can carry several upstream messages — the reply
    /// limit counts MESSAGES); Uncertain → mark pending Uncertain and
    /// count conservatively (delivered-assumption, keeps the Warn footer
    /// once-per-window); Failed(rate limited) → pending ApiLimit, queue
    /// order kept; Failed(other) → Failed stage + audit log (entry
    /// Discarded with send_error).
    /// `entry_id` is set when the send came from the pending queue (flush).
    /// Returns the resulting delivery stage.
    pub fn register_send_result(
        &self,
        user_id: &str,
        entry_id: Option<&str>,
        status: DeliveryStatus,
        outcome: &SendOutcome,
    ) -> DeliveryStage {
        match outcome {
            SendOutcome::Sent { message_id, chunks } => {
                let _ = self.contacts.record_sends(user_id, status, *chunks);
                if let Some(id) = entry_id {
                    let _ = self.pending.update(id, |e| {
                        e.state = PendingState::Pulled;
                        true
                    });
                }
                let stage = match entry_id {
                    Some(_) => DeliveryStage::Pulled { message_id: *message_id },
                    None => DeliveryStage::Direct { message_id: *message_id },
                };
                if let Some(entry) = entry_id {
                    self.record_stage(entry, stage.clone());
                }
                stage
            }
            SendOutcome::Uncertain { chunks } => {
                // The server may have delivered despite no ack — never
                // retry (muse rule); surface accepted_unconfirmed. yuuouu
                // semantics: assume delivered so the count stays true —
                // an Uncertain on the 10th slot must not hand out a
                // second Warn footer.
                let _ = self.contacts.record_sends(user_id, status, *chunks);
                if let Some(id) = entry_id {
                    let _ = self.pending.update(id, |e| {
                        e.state = PendingState::Uncertain;
                        true
                    });
                    self.record_stage(id, DeliveryStage::AcceptedUnconfirmed);
                }
                DeliveryStage::AcceptedUnconfirmed
            }
            SendOutcome::Failed(e) => {
                if matches!(e, IlinkError::RateLimited { .. }) {
                    // Hard -2 (context/session): the message stays queued,
                    // ordered per contact, for the next flush attempt.
                    if let Some(id) = entry_id {
                        let _ = self.pending.update(id, |p| {
                            p.state = PendingState::Pending;
                            p.blocked_reason = Some(BlockedReason::ApiLimit);
                            true
                        });
                        self.record_stage(id, DeliveryStage::Buffered { entry_id: id.to_string() });
                    }
                    DeliveryStage::Buffered {
                        entry_id: entry_id.unwrap_or_default().to_string(),
                    }
                } else {
                    log::warn!("outbound to {user_id} failed hard: {e} (audit: not retried)");
                    if let Some(id) = entry_id {
                        let _ = self.pending.update(id, |p| {
                            p.state = PendingState::Discarded;
                            p.blocked_reason = Some(BlockedReason::SendError);
                            true
                        });
                    }
                    let stage = DeliveryStage::Failed { error: e.to_string() };
                    if let Some(id) = entry_id {
                        self.record_stage(id, stage.clone());
                    }
                    stage
                }
            }
        }
    }

    /// §Task 2.4 `on_inbound`: learn the contact (name/token) AND reset
    /// the counter + clear the reply-limit state in ONE contacts-store
    /// call (single call site — the engine no longer upserts separately),
    /// then — when `auto_flush` — hand back the buffered entries (oldest
    /// first) for the engine to flush. With auto_flush off the entries
    /// stay `pending` (READY_PULL: flushed only by `POST /api/v1/pull`).
    pub fn on_inbound(
        &self,
        user_id: &str,
        name: Option<&str>,
        remark: Option<&str>,
        context_token: Option<&str>,
    ) -> std::io::Result<Vec<PendingEntry>> {
        self.contacts.on_inbound(user_id, name, remark, context_token)?;
        if !self.auto_flush {
            return Ok(Vec::new());
        }
        Ok(self.pending.pending_for(user_id))
    }

    /// Flush buffered entries oldest-first with spacing, stopping at the
    /// first non-Sent outcome (§Task 2.4). Each Sent entry is marked Pulled
    /// and counted; Uncertain marks the entry and stops; a rate-limited
    /// failure keeps the remaining queue intact.
    ///
    /// The pending queue is NOT exempt from the reply limit (yuuouu
    /// parity, delivery.py): `reserve` is consulted per entry — the Warn
    /// entry carries [`WARN_FOOTER`], a Buffer decision (quota_10, or
    /// muted with the same semantics) stops the flush with
    /// [`FlushStop::Quota10`] and the entry stays Pending. Unflushable
    /// entries (bytes-less media metadata, empty text) are discarded with
    /// a `send_error` note and skipped so one bad entry cannot wedge the
    /// queue; genuine send failures on text entries still stop the flush.
    pub async fn flush<F>(&self, user_id: &str, budget: usize, spacing: Duration, mut sender: F) -> FlushReport
    where
        F: FnMut(PendingEntry) -> BoxFuture<'static, SendOutcome> + Send,
    {
        let mut report = FlushReport::default();
        let queue = self.pending.pending_for(user_id);
        if queue.is_empty() {
            report.stopped_reason = Some(FlushStop::QueueEmpty);
            return report;
        }
        for (i, entry) in queue.into_iter().enumerate() {
            if i >= budget {
                report.stopped_reason = Some(FlushStop::Budget);
                break;
            }
            // Bytes-less entries (media metadata, empty text) cannot be
            // resent by the text flush path: discard the entry with a
            // send_error note and CONTINUE to the next one instead of
            // FlushStop::Failed breaking the queue.
            let text = entry.payload.get("text").and_then(serde_json::Value::as_str);
            if entry.kind != "text" || text.is_none_or(str::is_empty) {
                let reason = format!("pending kind '{}' is not flushable yet", entry.kind);
                let note = serde_json::Value::String(reason.clone());
                let _ = self.pending.update(&entry.id, |e| {
                    e.state = PendingState::Discarded;
                    e.blocked_reason = Some(BlockedReason::SendError);
                    e.payload["send_error"] = note.clone();
                    true
                });
                self.record_stage(&entry.id, DeliveryStage::Failed { error: reason });
                report.discarded.push(entry.id);
                continue;
            }
            let warned = match self.reserve(user_id) {
                Decision::Allow => false,
                Decision::Warn => true,
                Decision::Buffer { .. } => {
                    // quota_10 or muted: stop here, entry stays Pending.
                    report.stopped_reason = Some(FlushStop::Quota10);
                    break;
                }
            };
            // The 10th send carries the warning footer (payload only — the
            // stored entry keeps its original text).
            let entry = if warned {
                let mut e = entry;
                if let Some(t) = e.payload.get("text").and_then(serde_json::Value::as_str) {
                    e.payload["text"] = serde_json::Value::String(format!("{t}\n{WARN_FOOTER}"));
                }
                e
            } else {
                entry
            };
            if i > 0 && !spacing.is_zero() {
                tokio::time::sleep(spacing).await;
            }
            let outcome = (sender)(entry.clone()).await;
            let status = if warned { DeliveryStatus::Warned } else { DeliveryStatus::Normal };
            match &outcome {
                SendOutcome::Sent { message_id, .. } => {
                    let id = message_id.to_owned();
                    // register_send_result already records the entry's
                    // stage; no duplicate record_stage here.
                    self.register_send_result(user_id, Some(&entry.id), status, &outcome);
                    report.flushed.push((entry.id.clone(), id));
                }
                SendOutcome::Uncertain { .. } => {
                    self.register_send_result(user_id, Some(&entry.id), status, &outcome);
                    report.stopped_reason = Some(FlushStop::Uncertain);
                    break;
                }
                SendOutcome::Failed(e) => {
                    if matches!(e, IlinkError::RateLimited { .. }) {
                        self.register_send_result(user_id, Some(&entry.id), status, &outcome);
                        report.stopped_reason = Some(FlushStop::ApiLimit);
                    } else {
                        self.register_send_result(user_id, Some(&entry.id), status, &outcome);
                        report.stopped_reason = Some(FlushStop::Failed(e.to_string()));
                    }
                    break;
                }
            }
        }
        // A fully drained queue clears the Buffering badge.
        if self.pending.pending_for(user_id).is_empty() {
            let _ = self.contacts.set_delivery_status(user_id, DeliveryStatus::Normal);
            let _ = self.contacts.set_pending_session(user_id, None);
        }
        report
    }

    /// TTL sweeper (§Task 2.4): Discard pending (never sent) entries past
    /// their class TTL — 72 h normal / 24 h time-sensitive / 168 h media.
    /// `WECHAT_PENDING_TTL_HOURS` overrides the normal class; 0 disables.
    /// Returns the swept entries (state set to Discarded).
    pub fn sweep_expired(&self, now: u64) -> Vec<PendingEntry> {
        if self.pending_ttl_hours == 0 {
            return Vec::new();
        }
        let normal_ttl = self.pending_ttl_hours * 3600;
        let mut swept = Vec::new();
        for entry in self.pending.list(|e| e.state == PendingState::Pending) {
            let ttl = if entry.time_sensitive {
                TTL_TIME_SENSITIVE_H * 3600
            } else if entry.is_media() {
                TTL_MEDIA_H * 3600
            } else {
                normal_ttl
            };
            if now.saturating_sub(entry.created_at) >= ttl
                && self
                    .pending
                    .update(&entry.id, |e| {
                        e.state = PendingState::Discarded;
                        true
                    })
                    .map(|r| r.is_some())
                    .unwrap_or(false)
            {
                self.record_stage(&entry.id, DeliveryStage::Discarded);
                swept.push(entry);
            }
        }
        // Housekeeping: prune terminal-state entries (Pulled/Discarded)
        // older than the 168 h media TTL so pending.jsonl cannot grow
        // without bound. Age counts from created_at (updated_at is
        // re-stamped by every store mutation, so it cannot carry "how
        // long has this been terminal"). Uncertain entries stay
        // (delivery is ambiguous).
        let cutoff = TTL_MEDIA_H * 3600;
        let _ = self.pending.prune(|e| {
            !matches!(e.state, PendingState::Pulled | PendingState::Discarded)
                || now.saturating_sub(e.created_at) < cutoff
        });
        swept
    }

    /// §Task 2.4 idempotency: check a request_id before sending.
    pub fn check_request_id(&self, request_id: &str, fp: &str) -> IdemCheck {
        let idem = self.idem.lock().unwrap_or_else(|e| e.into_inner());
        match idem.0.get(request_id) {
            Some(record) if record.fingerprint == fp => IdemCheck::Replay(record.clone()),
            Some(_) => IdemCheck::Conflict,
            None => IdemCheck::First,
        }
    }

    /// Idempotency at the serialization point (muse send-ledger parity):
    /// check AND record the send intent in one atomic step, called while
    /// holding the per-contact lock. `First` inserts an in-flight record
    /// BEFORE the send future runs, so a duplicate arriving mid-send (or a
    /// crash mid-send) replays instead of double-sending;
    /// `record_request_id` later overwrites the intent with the final
    /// stage. Double-checked locking: the pre-lock `check_request_id` fast
    /// path alone is racy — two concurrent same-request_id sends both pass
    /// it, but only the first claim here proceeds.
    pub fn claim_request_id(&self, request_id: &str, fp: &str) -> IdemCheck {
        let mut idem = self.idem.lock().unwrap_or_else(|e| e.into_inner());
        match idem.0.get(request_id) {
            Some(record) if record.fingerprint == fp => {
                if record.in_flight {
                    log::debug!("request_id {request_id} replayed mid-send (in-flight intent)");
                }
                return IdemCheck::Replay(record.clone());
            }
            Some(_) => return IdemCheck::Conflict,
            None => {}
        }
        let record = IdemRecord {
            fingerprint: fp.to_string(),
            stage: DeliveryStage::AcceptedUnconfirmed,
            buffered: false,
            at: unix_now(),
            in_flight: true,
        };
        if idem.0.insert(request_id.to_string(), record).is_none() {
            idem.1.push_back(request_id.to_string());
            while idem.1.len() > IDEM_MAP_CAP {
                let evicted = idem.1.pop_front().expect("non-empty");
                idem.0.remove(&evicted);
            }
        }
        IdemCheck::First
    }

    /// Record the outcome of a request_id (call once per logical send).
    pub fn record_request_id(&self, request_id: &str, fp: &str, stage: DeliveryStage, buffered: bool) {
        let mut idem = self.idem.lock().unwrap_or_else(|e| e.into_inner());
        if idem.0.insert(
            request_id.to_string(),
            IdemRecord {
                fingerprint: fp.to_string(),
                stage,
                buffered,
                at: unix_now(),
                in_flight: false,
            },
        )
        .is_none()
        {
            idem.1.push_back(request_id.to_string());
            while idem.1.len() > IDEM_MAP_CAP {
                let evicted = idem.1.pop_front().expect("non-empty");
                idem.0.remove(&evicted);
            }
        }
    }

    /// Stage record for `/api/v1/delivery?id=…`.
    pub fn stage_of(&self, id: &str) -> Option<DeliveryStage> {
        self.stages.lock().unwrap_or_else(|e| e.into_inner()).0.get(id).cloned()
    }

    /// Echo-race fallback: the bot echo arrived before the send registered
    /// its await (`await_echo`). Scan the stage map for a Direct/Pulled
    /// stage carrying this message_id and flip it to Confirmed. Returns
    /// the delivery id that was confirmed, if any.
    pub fn confirm_by_message_id(&self, message_id: u64) -> Option<String> {
        let mut stages = self.stages.lock().unwrap_or_else(|e| e.into_inner());
        let key = stages
            .0
            .iter()
            .find(|(_, s)| {
                matches!(
                    s,
                    DeliveryStage::Direct { message_id: m } | DeliveryStage::Pulled { message_id: m }
                        if *m == message_id
                )
            })
            .map(|(k, _)| k.clone())?;
        stages.0.insert(key.clone(), DeliveryStage::Confirmed { message_id });
        Some(key)
    }

    pub fn record_stage(&self, id: &str, stage: DeliveryStage) {
        let mut stages = self.stages.lock().unwrap_or_else(|e| e.into_inner());
        if stages.0.insert(id.to_string(), stage).is_none() {
            stages.1.push_back(id.to_string());
            while stages.1.len() > STAGE_MAP_CAP {
                let evicted = stages.1.pop_front().expect("non-empty");
                stages.0.remove(&evicted);
            }
        }
    }

    /// The delivery id a consumer uses for `/api/v1/delivery?id=`: the
    /// pending entry id for buffered messages, else the request_id.
    fn delivery_id(entry: &PendingEntry, request_id: Option<&str>) -> String {
        request_id
            .map(str::to_string)
            .unwrap_or_else(|| entry.id.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::pending::pending_path;
    use std::path::PathBuf;

    fn tempdir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "wxbr-delivery-{name}-{}-{}",
            std::process::id(),
            crate::net::headers::rand_u32()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    struct Fixture {
        dir: PathBuf,
        gate: OutboundGate,
    }

    fn fixture(auto_flush: bool) -> Fixture {
        fixture_with_ttl(auto_flush, 72)
    }

    fn fixture_with_ttl(auto_flush: bool, ttl: u64) -> Fixture {
        let dir = tempdir("fx");
        let contacts = Arc::new(ContactStore::load(&dir).unwrap());
        let pending = Arc::new(PendingStore::load(&dir).unwrap());
        let gate = OutboundGate::new(contacts, pending, auto_flush, ttl);
        Fixture { dir, gate }
    }

    fn sent(id: u64) -> SendOutcome {
        SendOutcome::Sent { message_id: id, chunks: 1 }
    }

    /// Drive a contact to exactly `n` consecutive sends.
    fn prime_sends(fx: &Fixture, user: &str, n: u32) {
        for i in 0..n {
            fx.gate.register_send_result(user, None, DeliveryStatus::Normal, &sent(i as u64));
        }
    }

    #[test]
    fn reserve_table_the_ten_limit_and_warn_on_tenth() {
        let fx = fixture(true);
        let user = "u@im.wechat";
        // 0..=8 consecutive sends → Allow (each case resets the counter).
        for count in 0..QUOTA_LIMIT - 1 {
            fx.gate.contacts.on_inbound(user, Some("U"), None, None).unwrap();
            prime_sends(&fx, user, count);
            assert_eq!(fx.gate.reserve(user), Decision::Allow, "count={count}");
        }
        // The 10th send (counter == 9) is Warn: allowed with footer.
        fx.gate.contacts.on_inbound(user, Some("U"), None, None).unwrap();
        prime_sends(&fx, user, QUOTA_LIMIT - 1);
        assert_eq!(fx.gate.reserve(user), Decision::Warn);
        // The Warn send counts → counter 10 → everything after buffers.
        fx.gate.register_send_result(user, None, DeliveryStatus::Warned, &sent(99));
        assert_eq!(fx.gate.reserve(user), Decision::Buffer { reason: BlockedReason::Quota10 });
        fx.gate.contacts.on_inbound(user, Some("U"), None, None).unwrap();
        prime_sends(&fx, user, 15);
        assert_eq!(fx.gate.reserve(user), Decision::Buffer { reason: BlockedReason::Quota10 });
        assert_eq!(
            fx.gate.contacts.get(user).unwrap().delivery_status,
            DeliveryStatus::Normal,
            "reserve alone never flags; gate.buffer does"
        );
        fx.gate.buffer(user, "text", serde_json::json!({"text": "held"}), "api", BlockedReason::Quota10, None, None, false).unwrap();
        assert_eq!(fx.gate.contacts.get(user).unwrap().delivery_status, DeliveryStatus::Buffering);
        // Unknown contact: starts from zero.
        assert_eq!(fx.gate.reserve("ghost"), Decision::Allow);
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[test]
    fn warn_footer_is_the_exact_plan_string() {
        assert_eq!(
            WARN_FOOTER,
            "> [!] reply limit reached (~10 messages) — reply to the bot to reset; buffered messages: /api/v1/pull"
        );
    }

    #[test]
    fn muted_contact_buffers_with_muted_reason() {
        let fx = fixture(true);
        let user = "m@im.wechat";
        fx.gate.contacts.set_muted_until(user, Some(unix_now() + 60)).unwrap();
        assert_eq!(fx.gate.reserve(user), Decision::Buffer { reason: BlockedReason::Muted });
        // Expiry lifts the mute.
        fx.gate.contacts.set_muted_until(user, Some(unix_now() - 1)).unwrap();
        assert_eq!(fx.gate.reserve(user), Decision::Allow);
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[test]
    fn buffer_queues_and_flags_contact() {
        let fx = fixture(true);
        let user = "b@im.wechat";
        let entry = fx
            .gate
            .buffer(
                user,
                "text",
                serde_json::json!({"text": "queued"}),
                "api",
                BlockedReason::Quota10,
                Some("req-1"),
                Some("fp-1"),
                false,
            )
            .unwrap();
        assert_eq!(entry.state, PendingState::Pending);
        assert_eq!(entry.blocked_reason, Some(BlockedReason::Quota10));
        assert_eq!(fx.gate.contacts.get(user).unwrap().delivery_status, DeliveryStatus::Buffering);
        // Stage recorded under the request_id.
        assert_eq!(
            fx.gate.stage_of("req-1"),
            Some(DeliveryStage::Buffered { entry_id: entry.id.clone() })
        );
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[test]
    fn on_inbound_resets_counter_and_auto_flushes() {
        // auto_flush ON: buffered entries handed back oldest-first.
        let fx = fixture(true);
        let user = "f1@im.wechat";
        prime_sends(&fx, user, 12);
        fx.gate.buffer(user, "text", serde_json::json!({"text": "a"}), "api", BlockedReason::Quota10, None, None, false).unwrap();
        fx.gate.buffer(user, "text", serde_json::json!({"text": "b"}), "api", BlockedReason::Quota10, None, None, false).unwrap();
        let to_flush = fx.gate.on_inbound(user, None, None, None).unwrap();
        assert_eq!(to_flush.len(), 2);
        assert_eq!(to_flush[0].payload["text"], "a", "oldest first");
        // Counter reset → next reserve is Allow even with the queue full.
        assert_eq!(fx.gate.reserve(user), Decision::Allow);
        assert_eq!(fx.gate.contacts.get(user).unwrap().delivery_status, DeliveryStatus::Normal);

        // auto_flush OFF: READY_PULL — entries stay pending, nothing handed back.
        let fx2 = fixture(false);
        let user2 = "f2@im.wechat";
        prime_sends(&fx2, user2, 12);
        fx2.gate.buffer(user2, "text", serde_json::json!({"text": "c"}), "api", BlockedReason::Quota10, None, None, false).unwrap();
        assert!(fx2.gate.on_inbound(user2, None, None, None).unwrap().is_empty());
        assert_eq!(fx2.gate.pending.pending_for(user2).len(), 1, "READY_PULL keeps the queue");
        let _ = std::fs::remove_dir_all(&fx.dir);
        let _ = std::fs::remove_dir_all(&fx2.dir);
    }

    fn box_sender(
        outcomes: VecDeque<SendOutcome>,
    ) -> impl FnMut(PendingEntry) -> BoxFuture<'static, SendOutcome> {
        let outcomes = std::sync::Mutex::new(outcomes);
        move |_entry| {
            let next = outcomes.lock().unwrap().pop_front().unwrap_or_else(|| {
                panic!("sender script exhausted")
            });
            Box::pin(async move { next })
        }
    }

    #[tokio::test]
    async fn flush_oldest_first_with_spacing_and_counts() {
        let fx = fixture(true);
        let user = "fl@im.wechat";
        for t in ["a", "b", "c"] {
            fx.gate.buffer(user, "text", serde_json::json!({"text": t}), "api", BlockedReason::Quota10, None, None, false).unwrap();
        }
        let sender = box_sender(VecDeque::from(vec![sent(1), sent(2), sent(3)]));
        let report = fx.gate.flush(user, 10, Duration::ZERO, sender).await;
        assert_eq!(report.flushed, vec![
            (report.flushed[0].0.clone(), 1),
            (report.flushed[1].0.clone(), 2),
            (report.flushed[2].0.clone(), 3),
        ]);
        assert_eq!(report.stopped_reason, None);
        // Entries marked Pulled; the contact counted 3 consecutive sends.
        assert_eq!(fx.gate.pending.pending_for(user).len(), 0);
        assert_eq!(fx.gate.contacts.get(user).unwrap().consecutive_sends, 3);
        assert_eq!(fx.gate.contacts.get(user).unwrap().delivery_status, DeliveryStatus::Normal);
        let stages: Vec<_> = report.flushed.iter().map(|(id, _)| fx.gate.stage_of(id)).collect();
        assert!(stages.iter().all(|s| matches!(s, Some(DeliveryStage::Pulled { .. }))));
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[tokio::test]
    async fn flush_budget_bounds_the_batch() {
        let fx = fixture(true);
        let user = "fb@im.wechat";
        for t in ["a", "b", "c"] {
            fx.gate.buffer(user, "text", serde_json::json!({"text": t}), "api", BlockedReason::Quota10, None, None, false).unwrap();
        }
        let sender = box_sender(VecDeque::from(vec![sent(1), sent(2)]));
        let report = fx.gate.flush(user, 2, Duration::ZERO, sender).await;
        assert_eq!(report.flushed.len(), 2);
        assert_eq!(report.stopped_reason, Some(FlushStop::Budget));
        assert_eq!(fx.gate.pending.pending_for(user).len(), 1, "third entry untouched");
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[tokio::test]
    async fn flush_stops_at_first_failure_and_keeps_order() {
        // Scenario 1: rate-limited (-2) — entry stays Pending (ApiLimit),
        // later entries untouched, flush stops.
        let fx = fixture(true);
        let user = "fs1@im.wechat";
        for t in ["a", "b", "c"] {
            fx.gate.buffer(user, "text", serde_json::json!({"text": t}), "api", BlockedReason::Quota10, None, None, false).unwrap();
        }
        let sender = box_sender(VecDeque::from(vec![
            sent(1),
            SendOutcome::Failed(IlinkError::RateLimited { stale_variant: false }),
        ]));
        let report = fx.gate.flush(user, 10, Duration::ZERO, sender).await;
        assert_eq!(report.flushed.len(), 1);
        assert_eq!(report.stopped_reason, Some(FlushStop::ApiLimit));
        let queue = fx.gate.pending.pending_for(user);
        assert_eq!(queue.len(), 2, "failed + later entries stay queued in order");
        assert_eq!(queue[0].payload["text"], "b");
        assert_eq!(queue[0].blocked_reason, Some(BlockedReason::ApiLimit));
        assert_eq!(queue[1].payload["text"], "c");

        // Scenario 2: uncertain — entry marked Uncertain, flush stops, NO
        // retry (the muse double-send rule).
        let fx2 = fixture(true);
        let user2 = "fs2@im.wechat";
        for t in ["a", "b"] {
            fx2.gate.buffer(user2, "text", serde_json::json!({"text": t}), "api", BlockedReason::Quota10, None, None, false).unwrap();
        }
        let sender = box_sender(VecDeque::from(vec![sent(1), SendOutcome::Uncertain { chunks: 1 }]));
        let report = fx2.gate.flush(user2, 10, Duration::ZERO, sender).await;
        assert_eq!(report.stopped_reason, Some(FlushStop::Uncertain));
        let uncertain = fx2.gate.pending.list(|_| true);
        assert_eq!(uncertain[0].state, PendingState::Pulled);
        assert_eq!(uncertain[1].state, PendingState::Uncertain);

        // Scenario 3: hard failure — entry Discarded(send_error), stop.
        let fx3 = fixture(true);
        let user3 = "fs3@im.wechat";
        for t in ["a", "b"] {
            fx3.gate.buffer(user3, "text", serde_json::json!({"text": t}), "api", BlockedReason::Quota10, None, None, false).unwrap();
        }
        let sender = box_sender(VecDeque::from(vec![
            sent(1),
            SendOutcome::Failed(IlinkError::Upstream { code: 7, errmsg: "server busy".into() }),
        ]));
        let report = fx3.gate.flush(user3, 10, Duration::ZERO, sender).await;
        assert!(matches!(report.stopped_reason, Some(FlushStop::Failed(_))));
        let states = fx3.gate.pending.list(|_| true);
        assert_eq!(states[0].state, PendingState::Pulled);
        assert_eq!(states[1].state, PendingState::Discarded);
        assert_eq!(states[1].blocked_reason, Some(BlockedReason::SendError));
        assert!(matches!(fx3.gate.stage_of(&states[1].id), Some(DeliveryStage::Failed { .. })));

        // Empty queue reports QueueEmpty.
        let fx4 = fixture(true);
        let sender = box_sender(VecDeque::new());
        let report = fx4.gate.flush("nobody", 10, Duration::ZERO, sender).await;
        assert_eq!(report.stopped_reason, Some(FlushStop::QueueEmpty));
        let _ = std::fs::remove_dir_all(&fx.dir);
        let _ = std::fs::remove_dir_all(&fx2.dir);
        let _ = std::fs::remove_dir_all(&fx3.dir);
        let _ = std::fs::remove_dir_all(&fx4.dir);
    }

    #[tokio::test]
    async fn flush_skips_unflushable_entry_and_continues() {
        // A hypothetical bytes-less media entry (legacy queue state) ahead
        // of a queued text: the flush must discard the bad entry (send_error
        // note) and still flush the text instead of stopping the queue.
        let fx = fixture(true);
        let user = "fu@im.wechat";
        fx.gate.buffer(user, "image", serde_json::json!({"size": 3}), "api", BlockedReason::Quota10, None, None, false).unwrap();
        fx.gate.buffer(user, "text", serde_json::json!({"text": "after"}), "api", BlockedReason::Quota10, None, None, false).unwrap();
        let sender = box_sender(VecDeque::from(vec![sent(9)]));
        let report = fx.gate.flush(user, 10, Duration::ZERO, sender).await;
        assert_eq!(report.flushed.len(), 1, "text after the bad entry flushed");
        assert_eq!(report.discarded.len(), 1, "the unflushable entry was skipped");
        assert_eq!(report.stopped_reason, None);
        let states = fx.gate.pending.list(|_| true);
        let bad = states.iter().find(|e| e.kind == "image").expect("image entry");
        assert_eq!(bad.state, PendingState::Discarded);
        assert_eq!(bad.blocked_reason, Some(BlockedReason::SendError));
        assert!(
            bad.payload["send_error"].as_str().unwrap_or("").contains("not flushable"),
            "send_error note recorded: {:?}",
            bad.payload
        );
        assert!(matches!(fx.gate.stage_of(&bad.id), Some(DeliveryStage::Failed { .. })));
        assert_eq!(
            states.iter().find(|e| e.kind == "text").map(|e| e.state),
            Some(PendingState::Pulled)
        );
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[test]
    fn register_send_result_semantics() {
        let fx = fixture(true);
        let user = "reg@im.wechat";
        // Sent direct → counts, stage Direct.
        let stage = fx.gate.register_send_result(user, None, DeliveryStatus::Normal, &sent(7));
        assert_eq!(stage, DeliveryStage::Direct { message_id: 7 });
        assert_eq!(fx.gate.contacts.get(user).unwrap().consecutive_sends, 1);
        // Uncertain direct → still counts (conservative delivered-assumption).
        let stage = fx.gate.register_send_result(user, None, DeliveryStatus::Normal, &SendOutcome::Uncertain { chunks: 1 });
        assert_eq!(stage, DeliveryStage::AcceptedUnconfirmed);
        assert_eq!(fx.gate.contacts.get(user).unwrap().consecutive_sends, 2, "uncertain counts its chunk");
        // Hard -2 direct → the message is buffered (api_limit) for order.
        let entry = fx
            .gate
            .buffer(user, "text", serde_json::json!({"text": "held"}), "api", BlockedReason::Quota10, None, None, false)
            .unwrap();
        let _stage = fx.gate.register_send_result(
            user,
            Some(&entry.id),
            DeliveryStatus::Normal,
            &SendOutcome::Failed(IlinkError::RateLimited { stale_variant: true }),
        );
        let held = fx.gate.pending.get(&entry.id).unwrap();
        assert_eq!(held.state, PendingState::Pending);
        assert_eq!(held.blocked_reason, Some(BlockedReason::ApiLimit));
        assert_eq!(fx.gate.contacts.get(user).unwrap().consecutive_sends, 2, "api-limit never counts");
        // Other failure → Discarded + Failed stage + audit log.
        let stage = fx.gate.register_send_result(
            user,
            Some(&entry.id),
            DeliveryStatus::Normal,
            &SendOutcome::Failed(IlinkError::Upstream { code: 5, errmsg: "boom".into() }),
        );
        assert!(matches!(stage, DeliveryStage::Failed { .. }));
        let dropped = fx.gate.pending.get(&entry.id).unwrap();
        assert_eq!(dropped.state, PendingState::Discarded);
        assert_eq!(dropped.blocked_reason, Some(BlockedReason::SendError));
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[test]
    fn chunked_send_counts_every_upstream_message() {
        let fx = fixture(true);
        let user = "cc@im.wechat";
        // One 3-chunk API send counts +3 against the reply limit.
        fx.gate.register_send_result(user, None, DeliveryStatus::Normal, &SendOutcome::Sent { message_id: 1, chunks: 3 });
        assert_eq!(fx.gate.contacts.get(user).unwrap().consecutive_sends, 3);
        // Crossing 10 mid-chunks: the footer decision was made on the
        // pre-add count (read-based reserve), but the NEXT reserve sees
        // the true post-add count and buffers.
        fx.gate.contacts.on_inbound(user, Some("U"), None, None).unwrap();
        prime_sends(&fx, user, QUOTA_LIMIT - 1);
        fx.gate.register_send_result(user, None, DeliveryStatus::Warned, &SendOutcome::Sent { message_id: 2, chunks: 3 });
        assert_eq!(fx.gate.contacts.get(user).unwrap().consecutive_sends, 12);
        assert_eq!(fx.gate.reserve(user), Decision::Buffer { reason: BlockedReason::Quota10 });
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[test]
    fn uncertain_on_the_warn_slot_lands_on_ten_no_double_footer() {
        let fx = fixture(true);
        let user = "uc@im.wechat";
        fx.gate.contacts.on_inbound(user, Some("U"), None, None).unwrap();
        prime_sends(&fx, user, 9);
        assert_eq!(fx.gate.reserve(user), Decision::Warn);
        // An Uncertain on the Warn slot must consume the slot: count 10.
        fx.gate.register_send_result(user, None, DeliveryStatus::Warned, &SendOutcome::Uncertain { chunks: 1 });
        assert_eq!(fx.gate.contacts.get(user).unwrap().consecutive_sends, 10);
        assert_eq!(
            fx.gate.reserve(user),
            Decision::Buffer { reason: BlockedReason::Quota10 },
            "no second Warn footer once the window is spent"
        );
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[tokio::test]
    async fn flush_respects_the_ten_limit_and_stops_with_quota10() {
        // Backlog of 30 + an inbound reset (fresh limit): the flush sends
        // the first 10 (the 10th with the footer, exactly once), then
        // stops with Quota10 — entries 11+ remain Pending.
        let fx = fixture(true);
        let user = "fq@im.wechat";
        for i in 0..30 {
            fx.gate.buffer(user, "text", serde_json::json!({"text": format!("m{i}")}), "api", BlockedReason::Quota10, None, None, false).unwrap();
        }
        fx.gate.contacts.on_inbound(user, Some("U"), None, None).unwrap();
        let texts: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
        let texts_out = texts.clone();
        let mut sender = move |entry: PendingEntry| -> BoxFuture<'static, SendOutcome> {
            texts_out.lock().unwrap().push(entry.payload["text"].as_str().unwrap().to_string());
            Box::pin(async move { sent(100) })
        };
        let report = fx.gate.flush(user, 20, Duration::ZERO, &mut sender).await;
        assert_eq!(report.flushed.len(), 10, "flush stops at the refilled limit");
        assert_eq!(report.stopped_reason, Some(FlushStop::Quota10));
        assert_eq!(fx.gate.pending.pending_for(user).len(), 20, "entries 11+ stay Pending");
        assert_eq!(fx.gate.contacts.get(user).unwrap().consecutive_sends, 10);
        let footers = texts.lock().unwrap().iter().filter(|t| t.ends_with(WARN_FOOTER)).count();
        assert_eq!(footers, 1, "the Warn footer appears exactly once during flush");
        assert_eq!(texts.lock().unwrap()[9], format!("m9\n{WARN_FOOTER}"), "footer rides the 10th flushed entry");
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[test]
    fn claim_request_id_is_atomic_at_the_serialization_point() {
        let fx = fixture(true);
        let fp = fingerprint("u", "t", "api");
        assert_eq!(fx.gate.claim_request_id("r", &fp), IdemCheck::First);
        // Second arrival while in flight: replay, never a re-claim.
        match fx.gate.claim_request_id("r", &fp) {
            IdemCheck::Replay(r) => assert!(r.in_flight, "in-flight intent replays"),
            other => panic!("want replay, got {other:?}"),
        }
        // Same request_id, different payload → conflict even mid-flight.
        assert_eq!(fx.gate.claim_request_id("r", "other-fp"), IdemCheck::Conflict);
        // The final record overwrites the intent (in_flight cleared).
        fx.gate.record_request_id("r", &fp, DeliveryStage::Direct { message_id: 9 }, false);
        match fx.gate.claim_request_id("r", &fp) {
            IdemCheck::Replay(r) => {
                assert!(!r.in_flight);
                assert_eq!(r.stage, DeliveryStage::Direct { message_id: 9 });
            }
            other => panic!("want replay, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[tokio::test]
    async fn pending_session_id_spans_the_buffer_window_and_clears_on_drain() {
        let fx = fixture(true);
        let user = "ps@im.wechat";
        fx.gate.buffer(user, "text", serde_json::json!({"text": "1"}), "api", BlockedReason::Quota10, None, None, false).unwrap();
        let id1 = fx.gate.contacts.get(user).unwrap().pending_session_id.clone().expect("session id set on first buffer");
        assert!(id1.starts_with("ofs_"), "yuuouu shape ofs_<epoch>_<hex8>: {id1}");
        fx.gate.buffer(user, "text", serde_json::json!({"text": "2"}), "api", BlockedReason::Quota10, None, None, false).unwrap();
        let id2 = fx.gate.contacts.get(user).unwrap().pending_session_id.clone().unwrap();
        assert_eq!(id1, id2, "two buffers in the same window share the id");
        // Drain clears it.
        let sender = box_sender(VecDeque::from(vec![sent(1), sent(2)]));
        fx.gate.flush(user, 10, Duration::ZERO, sender).await;
        assert_eq!(fx.gate.pending.pending_for(user).len(), 0);
        assert_eq!(fx.gate.contacts.get(user).unwrap().pending_session_id, None, "drain clears the session id");
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[test]
    fn sweep_prunes_old_terminal_entries() {
        let now: u64 = 1_800_000_000;
        let fx = fixture_with_ttl(true, 72);
        let user = "pr@im.wechat";
        // created_at is the prune basis (updated_at is re-stamped by the
        // store on every mutation, so all four entries pin it here).
        let pin = |fx: &Fixture, id: &str, created_at: u64| {
            fx.gate.pending.update(id, move |e| { e.created_at = created_at; true }).unwrap();
        };
        // Fresh pending survives; old Pulled/Discarded vanish; fresh
        // Pulled survives (the 168 h window counts from entry age).
        let fresh_pending = fx.gate.buffer(user, "text", serde_json::json!({"text": "fresh"}), "api", BlockedReason::Quota10, None, None, false).unwrap();
        pin(&fx, &fresh_pending.id, now - 60);
        let old_pulled = fx.gate.buffer(user, "text", serde_json::json!({"text": "old-pulled"}), "api", BlockedReason::Quota10, None, None, false).unwrap();
        fx.gate.register_send_result(user, Some(&old_pulled.id), DeliveryStatus::Normal, &sent(1));
        pin(&fx, &old_pulled.id, now - 169 * 3600);
        let old_discarded = fx.gate.buffer(user, "text", serde_json::json!({"text": "old-disc"}), "api", BlockedReason::Quota10, None, None, false).unwrap();
        fx.gate.pending.update(&old_discarded.id, |e| { e.state = PendingState::Discarded; true }).unwrap();
        pin(&fx, &old_discarded.id, now - 170 * 3600);
        let fresh_pulled = fx.gate.buffer(user, "text", serde_json::json!({"text": "new-pulled"}), "api", BlockedReason::Quota10, None, None, false).unwrap();
        fx.gate.register_send_result(user, Some(&fresh_pulled.id), DeliveryStatus::Normal, &sent(2));
        pin(&fx, &fresh_pulled.id, now - 60);
        fx.gate.sweep_expired(now);
        assert!(fx.gate.pending.get(&old_pulled.id).is_none(), "old Pulled pruned");
        assert!(fx.gate.pending.get(&old_discarded.id).is_none(), "old Discarded pruned");
        assert!(fx.gate.pending.get(&fresh_pending.id).is_some(), "fresh Pending stays");
        assert!(fx.gate.pending.get(&fresh_pulled.id).is_some(), "fresh Pulled stays");
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[test]
    fn ttl_boundaries_and_disable() {
        // Relative to real time so the terminal-state prune (168 h from
        // the terminal transition) agrees with freshly stamped entries.
        let now = unix_now();
        // Default 72 h normal class.
        let fx = fixture_with_ttl(true, 72);
        let user = "ttl@im.wechat";
        let normal = fx.gate.buffer(user, "text", serde_json::json!({"text": "n"}), "api", BlockedReason::Quota10, None, None, false).unwrap();
        let urgent = fx.gate.buffer(user, "text", serde_json::json!({"text": "u"}), "api", BlockedReason::Quota10, None, None, true).unwrap();
        let media = fx.gate.buffer(user, "image", serde_json::json!({"image_b64": "x"}), "api", BlockedReason::Quota10, None, None, false).unwrap();
        // Backdate: normal 71h59m59s kept; time-sensitive 24h swept at the
        // boundary; media 168h swept at the boundary.
        fx.gate.pending.update(&normal.id, |e| { e.created_at = now - (72 * 3600 - 1); true }).unwrap();
        fx.gate.pending.update(&urgent.id, |e| { e.created_at = now - 24 * 3600; true }).unwrap();
        fx.gate.pending.update(&media.id, |e| { e.created_at = now - 168 * 3600; true }).unwrap();
        let swept = fx.gate.sweep_expired(now);
        let swept_ids: Vec<&str> = swept.iter().map(|e| e.id.as_str()).collect();
        assert!(swept_ids.contains(&urgent.id.as_str()), "time-sensitive expires at exactly 24h");
        assert!(swept_ids.contains(&media.id.as_str()), "media expires at exactly 168h");
        assert!(!swept_ids.contains(&normal.id.as_str()), "1s inside the 72h window survives");
        // Past the window the normal entry goes too.
        let swept = fx.gate.sweep_expired(now + 1);
        assert_eq!(swept.len(), 1);
        assert_eq!(fx.gate.pending.get(&normal.id).unwrap().state, PendingState::Discarded);

        // ttl=0 disables sweeping entirely.
        let fx2 = fixture_with_ttl(true, 0);
        let e = fx2.gate.buffer("z@im.wechat", "text", serde_json::json!({"text": "old"}), "api", BlockedReason::Quota10, None, None, true).unwrap();
        fx2.gate.pending.update(&e.id, |p| { p.created_at = now - 1000 * 24 * 3600; true }).unwrap();
        assert!(fx2.gate.sweep_expired(now).is_empty(), "0 disables the sweeper");
        // Pulled/uncertain entries are never swept (they were sent).
        let _ = std::fs::remove_dir_all(&fx.dir);
        let _ = std::fs::remove_dir_all(&fx2.dir);
    }

    #[test]
    fn idempotency_replay_and_conflict() {
        let fx = fixture(true);
        let user = "idem@im.wechat";
        let fp1 = fingerprint(user, "hello", "api");
        assert_eq!(fx.gate.check_request_id("req-1", &fp1), IdemCheck::First);
        fx.gate.record_request_id("req-1", &fp1, DeliveryStage::Direct { message_id: 42 }, false);
        // Same request_id + same fingerprint → replay of the original result.
        match fx.gate.check_request_id("req-1", &fp1) {
            IdemCheck::Replay(r) => {
                assert_eq!(r.stage, DeliveryStage::Direct { message_id: 42 });
                assert!(!r.buffered);
            }
            other => panic!("want replay, got {other:?}"),
        }
        // Same request_id, DIFFERENT payload → conflict.
        let fp2 = fingerprint(user, "different text", "api");
        assert_eq!(fx.gate.check_request_id("req-1", &fp2), IdemCheck::Conflict);
        // Same payload, different request_id → a fresh logical send.
        assert_eq!(fx.gate.check_request_id("req-2", &fp1), IdemCheck::First);
        // Buffered outcomes replay as buffered.
        fx.gate.record_request_id(
            "req-3",
            &fp2,
            DeliveryStage::Buffered { entry_id: "pnd-x".into() },
            true,
        );
        match fx.gate.check_request_id("req-3", &fp2) {
            IdemCheck::Replay(r) => assert!(r.buffered, "buffered replay carries buffered:true"),
            other => panic!("want replay, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[test]
    fn fingerprint_is_deterministic_and_discriminates() {
        let a = fingerprint("u", "text", "api");
        assert_eq!(a, fingerprint("u", "text", "api"));
        assert_ne!(a, fingerprint("u2", "text", "api"));
        assert_ne!(a, fingerprint("u", "text2", "api"));
        assert_ne!(a, fingerprint("u", "text", "flush"));
        // The \0 separators matter: (u="a", text="bc") ≠ (u="ab", text="c").
        assert_ne!(fingerprint("a", "bc", "s"), fingerprint("ab", "c", "s"));
    }

    #[test]
    fn stage_map_is_bounded() {
        let fx = fixture(true);
        for i in 0..(2048 + 50) {
            fx.gate.record_stage(&format!("m{i}"), DeliveryStage::Discarded);
        }
        let stages = fx.gate.stages.lock().unwrap();
        assert_eq!(stages.0.len(), 2048);
        assert!(stages.0.contains_key("m2097"), "newest kept");
        assert!(!stages.0.contains_key("m0"), "oldest evicted");
        drop(stages);
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[test]
    fn pending_store_file_sits_in_data_dir() {
        let fx = fixture(true);
        fx.gate.buffer("q@im.wechat", "text", serde_json::json!({"text": "x"}), "api", BlockedReason::Quota10, None, None, false).unwrap();
        assert!(pending_path(&fx.dir).exists(), "queue persisted on buffer");
        let _ = std::fs::remove_dir_all(&fx.dir);
    }
}
