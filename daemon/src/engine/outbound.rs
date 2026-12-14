//! Outbound path (§Task 2.5): resolve `to` → gate reserve → send
//! (single-flight per contact + global spacing, typing hook around long
//! texts) → register result → bus + webhook fan-out. Buffered media flush
//! lands with the Phase 3 send API; today only text pendings flush.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;

use crate::ilink::errors::IlinkError;
use crate::ilink::send::{new_client_id, send_text, SendOutcome, TEXT_CHUNK_WARN};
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
pub struct MutexMap {
    inner: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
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
        inner
            .entry(user_id.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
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
        let outcome = send_text(&*self.transport, &self.headers, to, text, ctx_token, client_id, self.chunk_spacing).await;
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
        }
    }

    /// The full outbound path for one text (§Task 2.5).
    pub async fn send_text(self: &Arc<Self>, req: SendRequest<'_>) -> SendResponse {
        let user_id = match self.contacts.find_to(req.to_query) {
            Ok(user_id) => user_id,
            Err(e) => return SendResponse::Failed { error: e },
        };
        let fp = fingerprint(&user_id, req.text, req.source);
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
                    SendOutcome::Sent { message_id } => {
                        // Await the bot echo for confirmation; the delivery
                        // id is the request_id (or a synthetic one).
                        let delivery_key = req
                            .request_id
                            .map(str::to_string)
                            .unwrap_or_else(|| format!("out-{message_id}"));
                        self.await_echo(*message_id, delivery_key.clone());
                        self.gate.record_stage(&delivery_key, stage.clone());
                        let _ = self.bus.send(Event::MessageSent {
                            to: user_id.clone(),
                            message_id: Some(*message_id),
                        });
                        self.webhook.emit_user(
                            "message.sent",
                            &user_id,
                            Some(*message_id),
                            serde_json::json!({
                                "event": "message.sent",
                                "account_id": self.account_id,
                                "to": user_id,
                                "message_id": message_id,
                                "stage": stage,
                            }),
                        );
                        SendResponse::Direct {
                            message_id: *message_id,
                            stage,
                        }
                    }
                    SendOutcome::Uncertain => {
                        let _ = self.bus.send(Event::MessageSent {
                            to: user_id.clone(),
                            message_id: None,
                        });
                        self.webhook.emit_user(
                            "message.sent",
                            &user_id,
                            None,
                            serde_json::json!({
                                "event": "message.sent",
                                "account_id": self.account_id,
                                "to": user_id,
                                "message_id": null,
                                "stage": stage,
                            }),
                        );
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

    /// Flush one contact's pending queue (auto-flush on inbound, `POST
    /// /api/v1/pull` later): oldest-first with spacing, gated by the same
    /// per-contact lock.
    pub async fn flush_contact(self: &Arc<Self>, user_id: &str) -> FlushReport {
        let ctx = self.send_ctx();
        let mut sender = move |entry: PendingEntry| -> BoxFuture<'static, SendOutcome> {
            let ctx = ctx.clone();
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
                ctx.send_text_with_pacing(&entry.to, &text, token.as_deref(), &client_id)
                    .await
            })
        };
        let contact_lock = self.single_flight.lock_for(user_id);
        let _guard = contact_lock.lock().await;
        self.gate
            .flush(user_id, usize::MAX, self.opts.send_spacing, &mut sender)
            .await
    }
}
