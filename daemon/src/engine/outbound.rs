//! Outbound path (§Task 2.5): resolve `to` → gate reserve → send
//! (single-flight per contact + global spacing, typing hook around long
//! texts) → register result → bus + webhook fan-out. Buffered media flush
//! lands with the Phase 3 send API; today only text pendings flush.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;

use crate::ilink::errors::IlinkError;
use crate::ilink::media::{outbound_item, upload_media, MediaKind};
use crate::ilink::send::{new_client_id, send_envelope, send_text, SendOutcome, TEXT_CHUNK_WARN};
use crate::ilink::typing::{send_typing, TypingCache, TypingState};
use crate::net::headers::IlinkHeaders;
use crate::store::contacts::{ContactStore, DeliveryStatus};
use crate::store::pending::{BlockedReason, PendingEntry};
use super::{Engine, Event};
use crate::net::client::Transport;
use super::delivery::{
    fingerprint, Decision, DeliveryStage, FlushReport, IdemCheck, WARN_FOOTER,
};

/// Per-contact single-flight: one tokio Mutex per user_id, created lazily.
/// Entries hold Weak handles and are pruned when the last waiter drops,
/// so idle contacts do not pin a mutex each (weak-upgrade pattern: the
/// map lock serializes create-vs-reuse, so two callers never build two
/// mutexes for one contact).
pub struct MutexMap {
    inner: Mutex<HashMap<String, Weak<tokio::sync::Mutex<()>>>>,
}

impl MutexMap {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(HashMap::new()),
        }
    }

    /// The lock guarding sends to one contact (serialize, don't hold the
    /// map lock across the send).
    pub fn lock_for(&self, user_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.retain(|_, w| w.strong_count() > 0);
        if let Some(arc) = inner.get(user_id).and_then(Weak::upgrade) {
            return arc;
        }
        let arc = Arc::new(tokio::sync::Mutex::new(()));
        inner.insert(user_id.to_string(), Arc::downgrade(&arc));
        arc
    }
}

impl Default for MutexMap {
    fn default() -> Self {
        Self::new()
    }
}

/// Global spacing: every upstream send waits until at least `min` after the
/// previous one (WECHAT_SEND_SPACING_MS). The tokio mutex held across the
/// wait is the queue — concurrent senders are serialized in order. Clone
/// shares the same last-send instant.
#[derive(Clone)]
pub struct GlobalSpacing {
    last: Arc<tokio::sync::Mutex<Option<Instant>>>,
    min: Duration,
}

impl GlobalSpacing {
    pub fn new(min: Duration) -> Self {
        Self {
            last: Arc::new(tokio::sync::Mutex::new(None)),
            min,
        }
    }

    pub async fn wait(&self) {
        let mut last = self.last.lock().await;
        if let Some(at) = *last {
            let elapsed = at.elapsed();
            if elapsed < self.min {
                tokio::time::sleep(self.min - elapsed).await;
            }
        }
        *last = Some(Instant::now());
    }
}

/// What the API layer hands the engine for one outbound text.
pub struct SendRequest<'a> {
    /// Raw consumer input (user_id, @im.wechat id fragment, or name).
    pub to_query: &'a str,
    pub text: &'a str,
    /// Who is sending: "api", "compat", "flush", "notify", …
    pub source: &'a str,
    pub request_id: Option<&'a str>,
    /// Canonical API `allow_buffer`: false turns a Buffer decision into
    /// [`SendResponse::Refused`] (HTTP 400 in Phase 3) instead of queuing.
    pub allow_buffer: bool,
}

/// One outbound media item for [`Engine::send_media`].
pub struct MediaSendRequest<'a> {
    pub to_query: &'a str,
    /// Who is sending: "api", "compat", … (idempotency fingerprint domain).
    pub source: &'a str,
    pub kind: MediaKind,
    /// Plaintext bytes (encrypted by the upload pipeline).
    pub data: &'a [u8],
    pub file_name: Option<&'a str>,
    pub request_id: Option<&'a str>,
    pub allow_buffer: bool,
}

/// Result of one logical send (mapped to HTTP in Phase 3).
#[derive(Debug, Clone, PartialEq)]
pub enum SendResponse {
    /// Sent and acked (delivery_stage direct / pulled).
    Direct {
        message_id: u64,
        stage: DeliveryStage,
    },
    /// Acked without message_id or timed out — surfaced, never retried.
    AcceptedUnconfirmed,
    /// `{"ok":true,"buffered":true,...}` (yuuouu-compatible).
    Buffered {
        entry_id: String,
        blocked_reason: BlockedReason,
    },
    /// allow_buffer=false hit a Buffer decision.
    Refused { blocked_reason: BlockedReason },
    Failed { error: String },
    /// request_id replay: the original result with deduplicated:true.
    Replayed {
        stage: DeliveryStage,
        buffered: bool,
    },
    IdempotencyConflict,
}

/// Everything a send closure needs, cloned out of the engine so it can
/// cross into the 'static futures the flush queue builds.
#[derive(Clone)]
struct SendCtx {
    transport: Arc<dyn Transport>,
    headers: IlinkHeaders,
    typing: Arc<TypingCache>,
    contacts: Arc<ContactStore>,
    spacing: GlobalSpacing,
    chunk_spacing: Duration,
    text_chunk_limit: usize,
}

impl SendCtx {
    /// One text send with the global-spacing gate and the typing hook
    /// around long texts (typing must never block a send).
    async fn send_text_with_pacing(
        &self,
        to: &str,
        text: &str,
        ctx_token: Option<&str>,
        client_id: &str,
    ) -> SendOutcome {
        self.spacing.wait().await;
        let long = text.chars().count() > TEXT_CHUNK_WARN;
        if long
            && let Err(e) =
                send_typing(&*self.transport, &self.headers, &self.typing, to, ctx_token, TypingState::Start).await
        {
            log::debug!("typing start skipped for {to}: {e}");
        }
        let outcome = send_text(&*self.transport, &self.headers, to, text, ctx_token, client_id, self.chunk_spacing, self.text_chunk_limit).await;
        if long
            && let Err(e) =
                send_typing(&*self.transport, &self.headers, &self.typing, to, ctx_token, TypingState::Stop).await
        {
            log::debug!("typing stop skipped for {to}: {e}");
        }
        outcome
    }
}

impl Engine {
    fn send_ctx(&self) -> SendCtx {
        SendCtx {
            transport: self.transport.clone(),
            headers: self.headers.clone(),
            typing: self.typing.clone(),
            contacts: self.contacts.clone(),
            spacing: self.spacing.clone(),
            chunk_spacing: self.opts.send_spacing,
            text_chunk_limit: self.opts.text_chunk_limit,
        }
    }

    /// The full outbound path for one text (§Task 2.5).
    pub async fn send_text(self: &Arc<Self>, req: SendRequest<'_>) -> SendResponse {
        let user_id = match self.contacts.find_to(req.to_query) {
            Ok(user_id) => user_id,
            Err(e) => return SendResponse::Failed { error: e },
        };
        let fp = fingerprint(&user_id, req.text, req.source);
        // Fast path for already-completed sends, checked before the lock.
        // The authoritative check happens under the per-contact lock
        // below (double-checked locking at the serialization point).
        if let Some(request_id) = req.request_id {
            match self.gate.check_request_id(request_id, &fp) {
                IdemCheck::Replay(r) => {
                    return SendResponse::Replayed {
                        stage: r.stage,
                        buffered: r.buffered,
                    };
                }
                IdemCheck::Conflict => return SendResponse::IdempotencyConflict,
                IdemCheck::First => {}
            }
        }
        // Single-flight per contact: concurrent sends to one user queue up.
        let contact_lock = self.single_flight.lock_for(&user_id);
        let _guard = contact_lock.lock().await;
        // Double-checked idempotency (muse send-ledger parity): two
        // concurrent same-request_id sends both pass the fast path above,
        // but only the first claim under the lock proceeds to a send.
        // `claim_request_id` records the send intent atomically with the
        // check — before the send future runs — so a crash mid-send still
        // leaves the request replayable instead of re-sendable.
        if let Some(request_id) = req.request_id {
            match self.gate.claim_request_id(request_id, &fp) {
                IdemCheck::Replay(r) => {
                    return SendResponse::Replayed {
                        stage: r.stage,
                        buffered: r.buffered,
                    };
                }
                IdemCheck::Conflict => return SendResponse::IdempotencyConflict,
                IdemCheck::First => {} // intent recorded; send may begin
            }
        }
        match self.gate.reserve(&user_id) {
            Decision::Buffer { reason } => {
                if !req.allow_buffer {
                    if let Some(request_id) = req.request_id {
                        self.gate
                            .record_request_id(request_id, &fp, DeliveryStage::Discarded, false);
                    }
                    return SendResponse::Refused { blocked_reason: reason };
                }
                let payload = serde_json::json!({"text": req.text});
                let entry = match self.gate.buffer(
                    &user_id,
                    "text",
                    payload,
                    req.source,
                    reason,
                    req.request_id,
                    Some(&fp),
                    false,
                ) {
                    Ok(entry) => entry,
                    Err(e) => return SendResponse::Failed { error: e.to_string() },
                };
                let stage = DeliveryStage::Buffered { entry_id: entry.id.clone() };
                if let Some(request_id) = req.request_id {
                    self.gate.record_request_id(request_id, &fp, stage, true);
                }
                let _ = self.bus.send(Event::DeliveryBuffered {
                    to: user_id.clone(),
                    entry_id: entry.id.clone(),
                });
                self.webhook.emit(
                    "delivery.buffered",
                    None,
                    serde_json::json!({
                        "event": "delivery.buffered",
                        "account_id": self.account_id,
                        "to": user_id,
                        "entry_id": entry.id,
                        "blocked_reason": reason,
                        "timestamp": crate::store::unix_now(),
                    }),
                );
                SendResponse::Buffered {
                    entry_id: entry.id,
                    blocked_reason: reason,
                }
            }
            decision @ (Decision::Allow | Decision::Warn) => {
                let status = if decision == Decision::Warn {
                    DeliveryStatus::Warned
                } else {
                    DeliveryStatus::Normal
                };
                let text_out = match decision {
                    Decision::Warn => format!("{}\n{}", req.text, WARN_FOOTER),
                    _ => req.text.to_string(),
                };
                let ctx_token = self.contacts.get(&user_id).and_then(|c| c.last_context_token);
                let ctx = self.send_ctx();
                let client_id = new_client_id();
                let outcome = ctx
                    .send_text_with_pacing(&user_id, &text_out, ctx_token.as_deref(), &client_id)
                    .await;
                let stage = self.gate.register_send_result(&user_id, None, status, &outcome);
                if let Some(request_id) = req.request_id {
                    self.gate.record_request_id(request_id, &fp, stage.clone(), false);
                }
                match &outcome {
                    SendOutcome::Sent { message_id, .. } => {
                        // Await the bot echo for confirmation; the delivery
                        // id is the request_id (or a synthetic one).
                        let delivery_key = req
                            .request_id
                            .map(str::to_string)
                            .unwrap_or_else(|| format!("out-{message_id}"));
                        self.await_echo(*message_id, delivery_key.clone());
                        self.gate.record_stage(&delivery_key, stage.clone());
                        self.fan_out_message_sent(&user_id, Some(*message_id), stage.clone());
                        SendResponse::Direct {
                            message_id: *message_id,
                            stage,
                        }
                    }
                    SendOutcome::Uncertain { .. } => {
                        self.fan_out_message_sent(&user_id, None, stage.clone());
                        SendResponse::AcceptedUnconfirmed
                    }
                    SendOutcome::Failed(e) => {
                        // Audit + stage already handled by the gate.
                        SendResponse::Failed { error: e.to_string() }
                    }
                }
            }
        }
    }

    /// The outbound path for one media item (§Task 3.3 `POST
    /// /api/v1/send/image|video|file`): same gate, single-flight,
    /// idempotency and fan-out as [`Self::send_text`], with the CDN upload
    /// pipeline in place of chunked text. Warn decisions still count the
    /// send (no footer text is appended to binary payloads). Buffer
    /// decisions queue a metadata entry — flushing media pendings is not
    /// implemented yet, so buffered media rides the 168 h media TTL.
    pub async fn send_media(self: &Arc<Self>, req: MediaSendRequest<'_>) -> SendResponse {
        let user_id = match self.contacts.find_to(req.to_query) {
            Ok(user_id) => user_id,
            Err(e) => return SendResponse::Failed { error: e },
        };
        let kind_word = match req.kind {
            MediaKind::Image => "image",
            MediaKind::Video => "video",
            MediaKind::File => "file",
            MediaKind::Voice => "voice",
        };
        let fp = fingerprint(
            &user_id,
            &format!(
                "{kind_word}:{}:{}",
                req.file_name.unwrap_or(""),
                crate::ilink::media::hex_md5(req.data)
            ),
            req.source,
        );
        // Same fast path + authoritative claim as text (§Task 2.4).
        if let Some(request_id) = req.request_id {
            match self.gate.check_request_id(request_id, &fp) {
                IdemCheck::Replay(r) => {
                    return SendResponse::Replayed {
                        stage: r.stage,
                        buffered: r.buffered,
                    };
                }
                IdemCheck::Conflict => return SendResponse::IdempotencyConflict,
                IdemCheck::First => {}
            }
        }
        let contact_lock = self.single_flight.lock_for(&user_id);
        let _guard = contact_lock.lock().await;
        if let Some(request_id) = req.request_id {
            match self.gate.claim_request_id(request_id, &fp) {
                IdemCheck::Replay(r) => {
                    return SendResponse::Replayed {
                        stage: r.stage,
                        buffered: r.buffered,
                    };
                }
                IdemCheck::Conflict => return SendResponse::IdempotencyConflict,
                IdemCheck::First => {}
            }
        }
        match self.gate.reserve(&user_id) {
            Decision::Buffer { reason } => {
                if !req.allow_buffer {
                    if let Some(request_id) = req.request_id {
                        self.gate
                            .record_request_id(request_id, &fp, DeliveryStage::Discarded, false);
                    }
                    return SendResponse::Refused { blocked_reason: reason };
                }
                let payload = serde_json::json!({
                    "file_name": req.file_name,
                    "size": req.data.len(),
                    "note": "media buffered; media flush is not supported yet",
                });
                let entry = match self.gate.buffer(
                    &user_id,
                    kind_word,
                    payload,
                    req.source,
                    reason,
                    req.request_id,
                    Some(&fp),
                    false,
                ) {
                    Ok(entry) => entry,
                    Err(e) => return SendResponse::Failed { error: e.to_string() },
                };
                let stage = DeliveryStage::Buffered { entry_id: entry.id.clone() };
                if let Some(request_id) = req.request_id {
                    self.gate.record_request_id(request_id, &fp, stage, true);
                }
                let _ = self.bus.send(Event::DeliveryBuffered {
                    to: user_id.clone(),
                    entry_id: entry.id.clone(),
                });
                self.webhook.emit(
                    "delivery.buffered",
                    None,
                    serde_json::json!({
                        "event": "delivery.buffered",
                        "account_id": self.account_id,
                        "to": user_id,
                        "entry_id": entry.id,
                        "blocked_reason": reason,
                        "timestamp": crate::store::unix_now(),
                    }),
                );
                SendResponse::Buffered {
                    entry_id: entry.id,
                    blocked_reason: reason,
                }
            }
            decision @ (Decision::Allow | Decision::Warn) => {
                let status = if decision == Decision::Warn {
                    DeliveryStatus::Warned
                } else {
                    DeliveryStatus::Normal
                };
                let ctx_token = self.contacts.get(&user_id).and_then(|c| c.last_context_token);
                let client_id = new_client_id();
                self.spacing.wait().await;
                // Upload → outbound item → sendmessage; any stage fails the
                // send (the gate records the failure, never the counter).
                let outcome = match upload_media(
                    &*self.transport,
                    &self.headers,
                    &self.session.cdn_base_url,
                    &user_id,
                    req.kind,
                    req.data,
                )
                .await
                {
                    Ok(upload) => match outbound_item(&upload, req.kind, req.file_name, None) {
                        Ok(item) => {
                            send_envelope(
                                &*self.transport,
                                &self.headers,
                                &user_id,
                                vec![item],
                                ctx_token.as_deref(),
                                &client_id,
                            )
                            .await
                        }
                        Err(e) => SendOutcome::Failed(e),
                    },
                    Err(e) => SendOutcome::Failed(e),
                };
                let stage = self.gate.register_send_result(&user_id, None, status, &outcome);
                if let Some(request_id) = req.request_id {
                    self.gate.record_request_id(request_id, &fp, stage.clone(), false);
                }
                match &outcome {
                    SendOutcome::Sent { message_id, .. } => {
                        let delivery_key = req
                            .request_id
                            .map(str::to_string)
                            .unwrap_or_else(|| format!("out-{message_id}"));
                        self.await_echo(*message_id, delivery_key.clone());
                        self.gate.record_stage(&delivery_key, stage.clone());
                        self.fan_out_message_sent(&user_id, Some(*message_id), stage.clone());
                        SendResponse::Direct {
                            message_id: *message_id,
                            stage,
                        }
                    }
                    SendOutcome::Uncertain { .. } => {
                        self.fan_out_message_sent(&user_id, None, stage.clone());
                        SendResponse::AcceptedUnconfirmed
                    }
                    SendOutcome::Failed(e) => SendResponse::Failed { error: e.to_string() },
                }
            }
        }
    }

    /// Flush one contact's pending queue (auto-flush on inbound, `POST
    /// /api/v1/pull` later): oldest-first with spacing, gated by the same
    /// per-contact lock. The gate enforces the reply limit per entry; the
    /// batch is additionally capped at `opts.flush_budget` (a finite
    /// default — never usize::MAX — so a huge backlog sends in passes).
    /// Every flushed message fans out its own message.sent event, same
    /// shape as direct sends.
    pub async fn flush_contact(self: &Arc<Self>, user_id: &str) -> FlushReport {
        let ctx = self.send_ctx();
        let engine = self.clone();
        let mut sender = move |entry: PendingEntry| -> BoxFuture<'static, SendOutcome> {
            let ctx = ctx.clone();
            let engine = engine.clone();
            Box::pin(async move {
                let text = entry
                    .payload
                    .get("text")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if entry.kind != "text" || text.is_empty() {
                    return SendOutcome::Failed(IlinkError::Upstream {
                        code: -1,
                        errmsg: format!("pending kind '{}' is not flushable yet", entry.kind),
                    });
                }
                let token = ctx.contacts.get(&entry.to).and_then(|c| c.last_context_token);
                let client_id = new_client_id();
                let outcome = ctx
                    .send_text_with_pacing(&entry.to, &text, token.as_deref(), &client_id)
                    .await;
                // Per-message message.sent (stage matches what the gate
                // will record: Pulled for flushed sends).
                match &outcome {
                    SendOutcome::Sent { message_id, .. } => {
                        engine.fan_out_message_sent(&entry.to, Some(*message_id), DeliveryStage::Pulled { message_id: *message_id });
                    }
                    SendOutcome::Uncertain { .. } => {
                        engine.fan_out_message_sent(&entry.to, None, DeliveryStage::AcceptedUnconfirmed);
                    }
                    SendOutcome::Failed(_) => {}
                }
                outcome
            })
        };
        let contact_lock = self.single_flight.lock_for(user_id);
        let _guard = contact_lock.lock().await;
        self.gate
            .flush(user_id, self.opts.flush_budget, self.opts.send_spacing, &mut sender)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mutex_map_prunes_idle_contacts() {
        let map = MutexMap::new();
        let weak_old = {
            let a1 = map.lock_for("u");
            let a2 = map.lock_for("u");
            assert!(Arc::ptr_eq(&a1, &a2), "live contact reuses the mutex");
            Arc::downgrade(&a1)
            // a1/a2 drop here: the entry's last waiter is gone.
        };
        assert!(weak_old.upgrade().is_none(), "mutex freed when the last waiter dropped");
        let a3 = map.lock_for("u");
        assert!(weak_old.upgrade().is_none(), "dead entry was replaced, not resurrected");
        assert_eq!(map.inner.lock().unwrap().len(), 1, "no stale entries pinned");
        assert_eq!(Arc::strong_count(&a3), 1, "fresh mutex owned only by the caller");
        let a4 = map.lock_for("u");
        assert!(Arc::ptr_eq(&a3, &a4), "live contact still reuses the mutex");
    }
}
