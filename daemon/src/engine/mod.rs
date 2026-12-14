//! Engine (§Task 2.5): owns the iLink client, stores, delivery gate,
//! broadcast bus and webhook dispatcher. The poller (`ilink::poll`) feeds
//! [`PollEvent`]s in; the HTTP API (Phase 3) feeds outbound requests in.
//! Fan-out happens before any cursor persistence — the Phase 1 poller
//! already guarantees that ordering (hermes invariant).

pub mod delivery;
pub mod outbound;

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::{broadcast, mpsc, watch};

use crate::ilink::poll::{Poller, PollEvent};
use crate::ilink::types::Message;
use crate::ilink::typing::TypingCache;
use crate::net::client::Transport;
use crate::net::headers::{IlinkHeaders, CHANNEL_VERSION};
use crate::store::contacts::ContactStore;
use crate::store::cursor::CursorStore;
use crate::store::journal::{Journal, JournalEntry};
use crate::store::pending::PendingStore;
use crate::store::session::Session;
use crate::store::unix_now;
use crate::webhook::WebhookDispatcher;
use delivery::OutboundGate;
use outbound::{SendRequest, SendResponse};

fn kind_word(kind: crate::ilink::media::MediaKind) -> &'static str {
    match kind {
        crate::ilink::media::MediaKind::Image => "image",
        crate::ilink::media::MediaKind::Video => "video",
        crate::ilink::media::MediaKind::Voice => "voice",
        crate::ilink::media::MediaKind::File => "file",
    }
}

/// Bus events (§Canonical API SSE list); webhook alert names match.
#[derive(Debug, Clone)]
pub enum Event {
    MessageReceived {
        seq: u64,
        from: String,
        from_name: Option<String>,
        text: Option<String>,
        msg_type: i64,
    },
    MessageSent {
        to: String,
        message_id: Option<u64>,
    },
    /// The bot-echo round trip confirmed a sent message_id.
    EchoConfirmed {
        message_id: u64,
    },
    DeliveryBuffered {
        to: String,
        entry_id: String,
    },
    DeliveryFlushed {
        to: String,
        count: usize,
    },
    /// The TTL sweeper discarded buffered entries (one event per sweep).
    DeliverySwept {
        count: usize,
    },
    /// ret=-14 from getupdates: the session is gone (re-QR required).
    SessionExpired,
    Login,
    Logout,
}

/// Engine tunables (from Config; split out so tests can shorten them).
#[derive(Debug, Clone)]
pub struct EngineOptions {
    pub auto_flush: bool,
    /// Global outbound spacing (WECHAT_SEND_SPACING_MS).
    pub send_spacing: Duration,
    /// Pause after ret=-14 (WECHAT_STALE_RETRY_HOURS; 0 = stop).
    pub stale_retry: Duration,
    /// Pending TTL for the normal class (WECHAT_PENDING_TTL_HOURS).
    pub pending_ttl_hours: u64,
    /// Per-chunk outbound text cap (WECHAT_TEXT_CHUNK_LIMIT).
    pub text_chunk_limit: usize,
    /// Max entries one auto-flush / pull flush sends per pass. The
    /// reserve-based 10-limit stops it earlier when the counter is spent.
    pub flush_budget: usize,
    /// How often the engine loop runs the TTL sweeper (0 disables it).
    pub sweep_interval: Duration,
    /// Session alerts go to this contact over the bot itself (wx-bot
    /// alerts.ts: ilink_unreachable / session_expired / recovered).
    /// `None` disables. Tokenless proactive send (hermes degraded mode);
    /// bypasses the delivery gate and journal.
    pub alert_to: Option<String>,
    /// Reply to `/help`, `/uid`, `/pull`, `/status` inbound text commands
    /// before the webhook fan-out (WECHAT_BUILTIN_COMMANDS, default off;
    /// §Task 4.3 — the fanned-out payload still carries is_command:true).
    pub builtin_commands: bool,
}

impl Default for EngineOptions {
    fn default() -> Self {
        Self {
            auto_flush: true,
            send_spacing: Duration::from_millis(300),
            stale_retry: Duration::from_secs(3600),
            pending_ttl_hours: 72,
            text_chunk_limit: crate::ilink::send::TEXT_CHUNK_LIMIT,
            flush_budget: 20,
            sweep_interval: Duration::from_secs(600),
            builtin_commands: false,
            alert_to: None,
        }
    }
}

/// Bound for the echo-await map (sends with no echo ever confirming).
const ECHO_AWAIT_CAP: usize = 2048;

/// Builtin WeChat-side text commands (§Task 4.3, opt-in).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BuiltinCommand {
    Help,
    Uid,
    Pull,
    Status,
}

/// First whitespace-separated token, lowercased; the rest is the args
/// (yuuouu `_normalize_command`'s split).
pub(crate) fn split_command(text: &str) -> (String, String) {
    let mut parts = text.trim().splitn(2, char::is_whitespace);
    let command = parts.next().unwrap_or("").to_lowercase();
    let args = parts.next().unwrap_or("").trim().to_string();
    (command, args)
}

/// Parse builtin command text (`/help`, `/uid`, `/pull`, `/status` — case
/// and whitespace tolerant). Unknown `/x` and non-command text are None:
/// they fan out to webhooks untouched.
pub(crate) fn parse_builtin_command(text: Option<&str>) -> Option<BuiltinCommand> {
    let (command, _) = split_command(text?);
    let command = command.strip_prefix('/')?;
    match command {
        "help" => Some(BuiltinCommand::Help),
        "uid" => Some(BuiltinCommand::Uid),
        "pull" => Some(BuiltinCommand::Pull),
        "status" => Some(BuiltinCommand::Status),
        _ => None,
    }
}

/// One-line outcome for the log (keeps the command path quiet).
fn stage_of_summary(resp: &SendResponse) -> String {
    match resp {
        SendResponse::Direct { stage, .. }
        | SendResponse::Replayed { stage, .. } => stage_code_word(stage),
        SendResponse::AcceptedUnconfirmed => "accepted_unconfirmed".into(),
        SendResponse::Buffered { .. } => "buffered".into(),
        SendResponse::Refused { .. } => "refused".into(),
        SendResponse::Failed { .. } => "failed".into(),
        SendResponse::IdempotencyConflict => "conflict".into(),
    }
}

fn stage_code_word(stage: &delivery::DeliveryStage) -> String {
    match stage {
        delivery::DeliveryStage::Direct { .. } => "direct",
        delivery::DeliveryStage::Confirmed { .. } => "confirmed",
        delivery::DeliveryStage::AcceptedUnconfirmed => "accepted_unconfirmed",
        delivery::DeliveryStage::Buffered { .. } => "buffered",
        delivery::DeliveryStage::Pulled { .. } => "pulled",
        delivery::DeliveryStage::Uncertain => "uncertain",
        delivery::DeliveryStage::Discarded => "discarded",
        delivery::DeliveryStage::Failed { .. } => "failed",
    }
    .to_string()
}

pub struct Engine {
    pub opts: EngineOptions,
    /// Stable account key for webhook payloads (session.account_id).
    pub account_id: String,
    /// The login credential this engine was built around (§status fields,
    /// CDN base for media, re-login refresh).
    pub session: Session,
    /// Data dir (stores + the media/ download directory).
    pub data_dir: std::path::PathBuf,
    /// Last anomaly surfaced to /api/v1/status `last_error` (set on session
    /// expiry (-14); None otherwise). (ts, message).
    last_error: Mutex<Option<(u64, String)>>,
    pub transport: Arc<dyn Transport>,
    pub headers: IlinkHeaders,
    pub cursor: Arc<CursorStore>,
    pub contacts: Arc<ContactStore>,
    pub journal: Arc<Journal>,
    pub pending: Arc<PendingStore>,
    pub gate: Arc<OutboundGate>,
    pub bus: broadcast::Sender<Event>,
    pub webhook: WebhookDispatcher,
    /// Per-contact typing ticket cache for the outbound typing hook.
    pub typing: Arc<TypingCache>,
    /// Per-contact single-flight locks (§Delivery: sends to one contact are
    /// serialized).
    pub single_flight: outbound::MutexMap,
    /// Global outbound spacing between upstream sends.
    pub spacing: outbound::GlobalSpacing,
    /// Bot-echo message_id → delivery id awaiting confirmation. Bounded.
    echo_awaiting: Mutex<HashMap<u64, String>>,
    /// Quote resolution cache (muse/openclaw pattern): message_id → text/
    /// media, svr_id index — resolves inbound `ref_msg` for fan-out.
    pub quotes: std::sync::Arc<Mutex<crate::store::quotes::QuoteStore>>,
}

impl Engine {
    /// Load every store under `data_dir` and build the engine around a
    /// confirmed session. Webhook dispatch is supplied by the caller
    /// (main wires url/secret from Config; tests inject fakes).
    pub fn new(
        data_dir: &Path,
        session: &Session,
        opts: EngineOptions,
        transport: Arc<dyn Transport>,
        webhook: WebhookDispatcher,
    ) -> std::io::Result<Arc<Self>> {
        let contacts = Arc::new(ContactStore::load(data_dir)?);
        let journal = Arc::new(Journal::open(data_dir)?);
        let pending = Arc::new(PendingStore::load(data_dir)?);
        let quotes = Arc::new(Mutex::new(crate::store::quotes::QuoteStore::load(data_dir)?));
        let gate = Arc::new(OutboundGate::new(
            contacts.clone(),
            pending.clone(),
            opts.auto_flush,
            opts.pending_ttl_hours,
        ));
        let send_spacing = opts.send_spacing;
        let cursor = Arc::new(CursorStore::load(data_dir)?);
        // Cursor persistence is write-through-on-change since Phase 1
        // (fsync'd, strictly fresher than the §State 5 s write-behind) —
        // the poller owns it; no separate write-behind task is needed.
        let (bus, _) = broadcast::channel(1024);
        let headers = IlinkHeaders {
            base_url: session.base_url.clone(),
            token: Some(session.token.clone()),
            channel_version: CHANNEL_VERSION.into(),
        };
        Ok(Arc::new(Self {
            account_id: session.account_id.clone(),
            opts,
            session: session.clone(),
            data_dir: data_dir.to_path_buf(),
            last_error: Mutex::new(None),
            transport,
            headers,
            cursor,
            contacts,
            journal,
            pending,
            gate,
            quotes,
            bus,
            webhook,
            typing: Arc::new(TypingCache::new()),
            single_flight: outbound::MutexMap::new(),
            spacing: outbound::GlobalSpacing::new(send_spacing),
            echo_awaiting: Mutex::new(HashMap::new()),
        }))
    }

    /// Subscribe to the event bus (SSE Phase 3, tests).
    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.bus.subscribe()
    }

    /// §status `last_error`: (timestamp, message) of the last anomaly, or
    /// None while healthy.
    #[allow(dead_code)] // task 3.2 status endpoint
    pub fn last_error(&self) -> Option<(u64, String)> {
        self.last_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The poll loop: spawns the Phase 1 poller and consumes its events,
    /// fanning each out through the engine. A TTL sweeper runs on
    /// `opts.sweep_interval` inside the same loop (buffering alone never
    /// triggers it). Returns when the shutdown watch fires, the poller
    /// stops (stale session with retry disabled), or the poll channel
    /// closes.
    pub async fn run(self: Arc<Self>, shutdown: watch::Receiver<bool>) {
        // §Protocol lifecycle: notifystart when polling begins, notifystop
        // when it ends (corespeed protocol.md:246-249; openclaw
        // api.ts:662-687). Best-effort — failures are logged, never fatal.
        match crate::ilink::notify::lifecycle_notify(&*self.transport, &self.headers, true).await {
            Ok(()) => log::debug!("notifystart ok"),
            Err(e) => log::warn!("notifystart failed (non-fatal): {e}"),
        }
        let (tx, mut rx) = mpsc::unbounded_channel::<PollEvent>();
        let poller = Poller::new(
            self.transport.clone(),
            self.headers.clone(),
            self.cursor.clone(),
            tx,
            shutdown.clone(),
            self.opts.stale_retry,
        );
        let poller_task = tokio::spawn(poller.run());
        // TTL sweeper (§Task 2.4): expired pendings must be discarded by
        // the running engine, not only by direct sweep_expired calls.
        let sweeper_on = !self.opts.sweep_interval.is_zero();
        let mut sweep = tokio::time::interval(if sweeper_on {
            self.opts.sweep_interval
        } else {
            Duration::from_secs(3600)
        });
        sweep.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut shutdown = shutdown;
        loop {
            let event = tokio::select! {
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow_and_update() {
                        break;
                    }
                    continue;
                }
                event = rx.recv() => match event {
                    Some(ev) => ev,
                    None => break,
                },
                _ = sweep.tick(), if sweeper_on => {
                    self.run_sweep();
                    continue;
                }
            };
            if matches!(event, PollEvent::SessionExpired) {
                self.handle_session_expired();
                if self.opts.stale_retry.is_zero() {
                    // The poller stops too (restart happens on re-login).
                    break;
                }
                continue;
            }
            self.handle_poll_event(event).await;
        }
        let _ = poller_task.await;
        match crate::ilink::notify::lifecycle_notify(&*self.transport, &self.headers, false).await {
            Ok(()) => log::debug!("notifystop ok"),
            Err(e) => log::warn!("notifystop failed (non-fatal): {e}"),
        }
    }

    /// Fire-and-forget session alert to `alert_to` (wx-bot alerts.ts:12-16):
    /// tokenless proactive send (hermes degraded mode), bypassing the
    /// delivery gate, journal and webhook fan-out — best-effort, failures
    /// logged only. A `None` `alert_to` disables alerts entirely.
    fn send_alert(self: &Arc<Self>, kind: &str, detail: &str) {
        let Some(to) = self
            .opts
            .alert_to
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
        else {
            return;
        };
        let text = format!("[wechat-bridge] {kind} — {detail}");
        let transport = self.transport.clone();
        let headers = self.headers.clone();
        let client_id = crate::ilink::send::new_client_id();
        let kind = kind.to_string();
        tokio::spawn(async move {
            let outcome = crate::ilink::send::send_envelope(
                &*transport,
                &headers,
                &to,
                vec![crate::ilink::types::Item::text(&text)],
                None,
                &client_id,
            )
            .await;
            match outcome {
                crate::ilink::send::SendOutcome::Sent { .. } => {
                    log::info!("alert '{kind}' delivered to {to}")
                }
                other => log::warn!("alert '{kind}' not confirmed: {other:?}"),
            }
        });
    }

    /// One TTL sweep pass; fans a delivery event out only when entries
    /// were discarded.
    fn run_sweep(&self) {
        let swept = self.gate.sweep_expired(unix_now());
        if swept.is_empty() {
            return;
        }
        log::info!("ttl sweeper discarded {} buffered entries", swept.len());
        let _ = self.bus.send(Event::DeliverySwept { count: swept.len() });
        self.webhook.emit(
            "delivery.swept",
            None,
            serde_json::json!({
                "event": "delivery.swept",
                "account_id": self.account_id,
                "count": swept.len(),
                "timestamp": unix_now(),
            }),
        );
    }

    /// One poll event → the §Task 2.5 inbound path.
    pub async fn handle_poll_event(self: &Arc<Self>, event: PollEvent) {
        match event {
            PollEvent::Messages(batch) => {
                for m in batch {
                    self.handle_inbound_message(m).await;
                }
            }
            PollEvent::Echoes(ids) => {
                for id in ids {
                    self.handle_echo(id);
                }
            }
            PollEvent::SessionExpired => self.handle_session_expired(),
            PollEvent::Unreachable => {
                log::warn!("poller flagged unreachable; sending bot alert");
                self.send_alert("bridge unreachable", "getupdates keeps failing — the bot may be offline");
            }
            PollEvent::Recovered => {
                log::info!("poller recovered; sending bot alert");
                self.send_alert("bridge recovered", "getupdates is answering again");
            }
        }
    }

    /// dedupe → journal → contacts → gate.on_inbound → bus → webhook →
    /// auto-flush. (Journal dedupe is the last gate: the poller's in-memory
    /// set already dropped most redeliveries.)
    async fn handle_inbound_message(self: &Arc<Self>, m: Message) {
        let raw = match serde_json::to_value(&m) {
            Ok(raw) => raw,
            Err(e) => {
                log::warn!("inbound message not serializable, skipped: {e}");
                return;
            }
        };
        let entry = match self.journal.append(&m, &raw) {
            Ok(Some(entry)) => entry,
            Ok(None) => return, // upstream redelivery already journaled
            Err(e) => {
                log::error!("journal append failed, message not fanned out: {e}");
                return;
            }
        };
        let from = m.from_user_id.clone().unwrap_or_default();
        let parsed = &entry.parsed;
        // Single call site for the contacts upsert + counter reset (the
        // gate owns it; calling it twice per message double-persists).
        let to_flush = self
            .gate
            .on_inbound(&from, parsed.from_name.as_deref(), None, m.context_token.as_deref())
            .unwrap_or_default();
        let _ = self.bus.send(Event::MessageReceived {
            seq: entry.seq,
            from: from.clone(),
            from_name: parsed.from_name.clone(),
            text: parsed.text.clone(),
            msg_type: parsed.msg_type,
        });
        // §Task 4.3: opt-in builtin commands reply BEFORE the webhook
        // fan-out; the fanned-out payload below still carries
        // is_command:true (+ the command/args split) so AI consumers can
        // filter command text out of their pipelines.
        if self.opts.builtin_commands
            && let Some(cmd) = parse_builtin_command(parsed.text.as_deref())
        {
            self.run_builtin_command(&from, cmd).await;
        }
        // §Canonical webhook payload (§Task 3.5): media is populated from
        // the downloaded file when the fetch succeeds; failures degrade to
        // media:null with a logged warning (the message still fans out).
        let media_meta = self.persist_inbound_media(&entry).await;
        // Quote cache: every inbound message is quotable content for a
        // future ref_msg (muse quote_cache). svr_id rides `extra` upstream.
        {
            let svr = m
                .extra
                .get("svr_id")
                .map(|v| match v {
                    serde_json::Value::String(s) => s.clone(),
                    other => other.to_string(),
                })
                .filter(|s| s != "null");
            let media_path = media_meta
                .as_ref()
                .and_then(|mm| mm.get("path"))
                .and_then(|p| p.as_str())
                .map(str::to_string);
            self.quotes
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .record(
                    m.message_id.as_ref().map(|id| id.0).unwrap_or(0),
                    svr.as_deref(),
                    parsed.text.as_deref(),
                    media_path.as_deref(),
                    unix_now(),
                );
        }
        // Resolve the quoted reference (cache → inline item text → title →
        // id marker; hermes adapter.py:572-608 shapes) with partial_text
        // span preference (openclaw partial-quote.ts).
        let quoted_text = m
            .item_list
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .find_map(|item| item.ref_msg.as_ref())
            .and_then(|r| {
                let item_text = r
                    .message_item
                    .as_deref()
                    .and_then(|i| i.text_content());
                self.quotes
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .resolve_ref(
                        item_text,
                        r.title.as_deref(),
                        r.svr_id.as_deref(),
                        r.partial_text.as_ref(),
                    )
            });
        let is_command = parsed
            .text
            .as_deref()
            .map(|t| t.starts_with('/'))
            .unwrap_or(false);
        let mut payload = serde_json::json!({
            "source": "wechat-bridge",
            "event": "message.received",
            "account_id": self.account_id,
            "from_user": from,
            "from_name": parsed.from_name,
            "text": parsed.text,
            "msg_type": parsed.msg_type,
            "message_id": m.message_id.as_ref().map(|id| id.0),
            "reference": parsed.quote,
            "quoted_text": quoted_text,
            "media": media_meta,
            "timestamp": entry.ts,
            "is_command": is_command,
        });
        if is_command {
            let (command, args) = split_command(parsed.text.as_deref().unwrap_or(""));
            payload["command"] = serde_json::Value::String(command);
            payload["args"] = serde_json::Value::String(args);
        }
        self.webhook.emit_user("message.received", &from, m.message_id.as_ref().map(|id| id.0), payload);
        if !to_flush.is_empty() {
            let report = self.flush_contact(&from).await;
            if !report.flushed.is_empty() {
                let count = report.flushed.len();
                let _ = self.bus.send(Event::DeliveryFlushed {
                    to: from.clone(),
                    count,
                });
                self.webhook.emit(
                    "delivery.flushed",
                    None,
                    serde_json::json!({
                        "event": "delivery.flushed",
                        "account_id": self.account_id,
                        "to": from,
                        "count": count,
                        "timestamp": unix_now(),
                    }),
                );
            }
        }
    }

    /// `/pull` + the static replies (§Task 4.3): best-effort send back to
    /// the sender; failures log and move on (the command never blocks the
    /// inbound pipeline).
    async fn run_builtin_command(self: &Arc<Self>, from: &str, cmd: BuiltinCommand) {
        if from.is_empty() {
            return;
        }
        let text = match cmd {
            BuiltinCommand::Help => "Builtin commands: /help, /uid, /pull, /status".to_string(),
            BuiltinCommand::Uid => format!("Your user_id: {from}"),
            BuiltinCommand::Pull => {
                let report = self.flush_contact(from).await;
                if report.flushed.is_empty() {
                    "No buffered messages.".to_string()
                } else {
                    format!("Flushed {} buffered message(s).", report.flushed.len())
                }
            }
            BuiltinCommand::Status => {
                format!(
                    "status: logged_in=true, contacts={}, pending={}, uptime={}s",
                    self.contacts.count(),
                    self.pending.total(),
                    unix_now().saturating_sub(self.session.created_at),
                )
            }
        };
        let resp = self
            .send_text(SendRequest {
                to_query: from,
                text: &text,
                source: "builtin_command",
                request_id: None,
                allow_buffer: true,
            })
            .await;
        log::info!("builtin command {cmd:?} from {from}: {}", stage_of_summary(&resp));
    }

    /// Bot-echo delivery confirmation (§Task 2.5): a message_id we sent and
    /// are awaiting flips its delivery stage to `confirmed`. Echo-race
    /// fallback: an echo that arrives before the send registered its await
    /// is matched by scanning the stage map for a Direct/Pulled stage
    /// carrying the id, instead of being dropped.
    pub fn handle_echo(&self, message_id: u64) {
        let delivery_id = {
            let mut awaiting = self.echo_awaiting.lock().unwrap_or_else(|e| e.into_inner());
            awaiting.remove(&message_id)
        }
        .or_else(|| self.gate.confirm_by_message_id(message_id));
        if let Some(delivery_id) = delivery_id {
            self.gate
                .record_stage(&delivery_id, delivery::DeliveryStage::Confirmed { message_id });
            let _ = self.bus.send(Event::EchoConfirmed { message_id });
        }
    }

    /// Record that a sent message_id awaits its bot-echo confirmation.
    pub fn await_echo(&self, message_id: u64, delivery_id: String) {
        let mut awaiting = self.echo_awaiting.lock().unwrap_or_else(|e| e.into_inner());
        if awaiting.len() >= ECHO_AWAIT_CAP {
            // Drop the oldest entries (HashMap iteration order is loose, but
            // the cap only bounds memory; misses degrade to unconfirmed).
            let excess = awaiting.len() + 1 - ECHO_AWAIT_CAP;
            for key in awaiting.keys().take(excess).cloned().collect::<Vec<_>>() {
                awaiting.remove(&key);
            }
        }
        awaiting.insert(message_id, delivery_id);
    }

    /// Fan one sent message out to the bus + webhook (same shape for
    /// direct sends and flushed pendings — §Canonical message.sent).
    pub(crate) fn fan_out_message_sent(&self, to: &str, message_id: Option<u64>, stage: delivery::DeliveryStage) {
        let _ = self.bus.send(Event::MessageSent {
            to: to.to_string(),
            message_id,
        });
        self.webhook.emit_user(
            "message.sent",
            to,
            message_id,
            serde_json::json!({
                "event": "message.sent",
                "account_id": self.account_id,
                "to": to,
                "message_id": message_id,
                "stage": stage,
            }),
        );
    }

    fn handle_session_expired(self: &Arc<Self>) {
        log::warn!("session expired (-14); fanning out session.expired");
        self.send_alert(
            "session expired",
            "iLink ret=-14 — scan a new QR code to re-login",
        );
        *self.last_error.lock().unwrap_or_else(|e| e.into_inner()) = Some((
            unix_now(),
            "session expired (iLink ret=-14); scan a new QR code to re-login".into(),
        ));
        let _ = self.bus.send(Event::SessionExpired);
        self.webhook.emit(
            "session.expired",
            None,
            serde_json::json!({
                "event": "session.expired",
                "account_id": self.account_id,
                "timestamp": unix_now(),
            }),
        );
    }

    /// Download (and decrypt) an inbound medium to `<data_dir>/media/<seq>-<name>`
    /// and return the §API webhook shape `{path,mime,size}`. Failures log a
    /// warning and return None — media problems never block fan-out.
    async fn persist_inbound_media(&self, entry: &JournalEntry) -> Option<serde_json::Value> {
        let media_json = entry.parsed.media.as_ref()?;
        let item: crate::ilink::types::Item = match serde_json::from_value(media_json.clone()) {
            Ok(item) => item,
            Err(e) => {
                log::warn!("inbound media item unparsable (seq {}): {e}", entry.seq);
                return None;
            }
        };
        let (kind, ext) = match crate::ilink::media::item_kind(&item) {
            Some(k) => k,
            None => return None, // text-only message
        };
        let param = match crate::ilink::media::item_media_param(&item) {
            Some(p) => p,
            None => {
                log::warn!("inbound media (seq {}) has no download source", entry.seq);
                return None;
            }
        };
        let key = crate::ilink::media::item_key(&item);
        let data = match crate::ilink::media::download_media(
            &*self.transport,
            &self.session.cdn_base_url,
            &param,
            key.as_ref(),
            crate::ilink::media::download_timeout(kind),
        )
        .await
        {
            Ok(data) => data,
            Err(e) => {
                log::warn!(
                    "inbound media download failed (seq {}, kind {kind:?}): {e}",
                    entry.seq
                );
                return None;
            }
        };
        let base = crate::ilink::media::safe_file_name(
            item.file_item.as_ref().and_then(|f| f.file_name.as_deref()),
        )
        .unwrap_or_else(|| format!("{}.{}", kind_word(kind), ext));
        let name = format!("{}-{}", entry.seq, base);
        let dir = self.data_dir.join("media");
        if let Err(e) = crate::store::ensure_dir(&dir) {
            log::error!("cannot create media dir {}: {e}", dir.display());
            return None;
        }
        let path = dir.join(&name);
        if let Err(e) = std::fs::write(&path, &data) {
            log::error!("cannot write media file {}: {e}", path.display());
            return None;
        }
        let mut meta = serde_json::json!({
            "path": format!("/media/{name}"),
            "mime": crate::ilink::media::media_mime(kind),
            "size": data.len(),
        });
        // Voice: decode SILK → WAV alongside the original so consumers get a
        // playable file (vendored pure-Rust silkr-core). Decoding is
        // best-effort: the .silk stays the source of truth and
        // voice_item.text remains the transcript.
        if kind == crate::ilink::media::MediaKind::Voice {
            match crate::ilink::silk::decode(&data) {
                Ok(decoded) => {
                    let wav_name = format!(
                        "{}.wav",
                        name.strip_suffix(".silk").unwrap_or(&name)
                    );
                    let wav_path = dir.join(&wav_name);
                    match std::fs::write(
                        &wav_path,
                        crate::ilink::silk::wav(&decoded.pcm, decoded.sample_rate),
                    ) {
                        Ok(()) => {
                            meta["wav_path"] =
                                serde_json::Value::String(format!("/media/{wav_name}"));
                            meta["audio"] = serde_json::json!({
                                "format": "wav",
                                "sample_rate": decoded.sample_rate,
                                "duration_ms": decoded.duration_ms,
                            });
                        }
                        Err(e) => {
                            log::warn!("cannot write wav {}: {e}", wav_path.display())
                        }
                    }
                }
                Err(e) => log::warn!("inbound voice decode failed (seq {}): {e}", entry.seq),
            }
        }
        Some(meta)
    }

    /// Alert: a QR login confirmed and the session persisted. The QR flow
    /// (Phase 3) calls this right before starting the poller.
    pub fn notify_login(&self) {
        log::info!("login completed for {}", self.account_id);
        let _ = self.bus.send(Event::Login);
        self.webhook.emit(
            "login",
            None,
            serde_json::json!({
                "event": "login",
                "account_id": self.account_id,
                "timestamp": unix_now(),
            }),
        );
    }

    /// Alert: logout (API or expired-session cleanup). The caller stops
    /// the poller; this only fans the event out.
    pub fn notify_logout(&self) {
        log::info!("logout for {}", self.account_id);
        let _ = self.bus.send(Event::Logout);
        self.webhook.emit(
            "logout",
            None,
            serde_json::json!({
                "event": "logout",
                "account_id": self.account_id,
                "timestamp": unix_now(),
            }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ilink::testutil::FakeTransport;
    use crate::net::client::HttpResponse;
    use bytes::Bytes;
    use delivery::{DeliveryStage, WARN_FOOTER};
    use outbound::{SendRequest, SendResponse};
    use std::time::Instant;

    fn tempdir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "wxbr-engine-{name}-{}-{}",
            std::process::id(),
            crate::net::headers::rand_u32()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample_session(account: &str) -> Session {
        Session {
            account_id: account.into(),
            ilink_user_id: account.into(),
            ilink_bot_id: "bot-1".into(),
            token: "tok".into(),
            base_url: "https://ilinkai.weixin.qq.com".into(),
            cdn_base_url: "https://novac2c.cdn.weixin.qq.com/c2c".into(),
            created_at: unix_now(),
            last_refresh_at: unix_now(),
            last_poll_at: None,
            spam_ticket: None,
        }
    }

    fn send_ok(message_id: u64) -> Scripted2 {
        json_resp(serde_json::json!({"ret": 0, "message_id": message_id}))
    }

    type Scripted2 = crate::ilink::testutil::Scripted;

    fn json_resp(v: serde_json::Value) -> Scripted2 {
        Scripted2::Resp(HttpResponse {
            status: 200,
            headers: vec![("content-type".into(), "application/json".into())],
            body: Bytes::from(v.to_string()),
        })
    }

    struct Fixture {
        dir: std::path::PathBuf,
        engine: Arc<Engine>,
        ilink: Arc<FakeTransport>,
        hooks: Arc<FakeTransport>,
    }

    fn fixture(name: &str, auto_flush: bool) -> Fixture {
        fixture_with(name, auto_flush, &[], Duration::ZERO)
    }

    fn fixture_with(name: &str, auto_flush: bool, allowed: &[&str], stale_retry: Duration) -> Fixture {
        fixture_opts(
            name,
            EngineOptions {
                auto_flush,
                send_spacing: Duration::ZERO,
                stale_retry,
                ..Default::default()
            },
            allowed,
        )
    }

    fn fixture_opts(name: &str, opts: EngineOptions, allowed: &[&str]) -> Fixture {
        let dir = tempdir(name);
        let ilink = Arc::new(FakeTransport::new(vec![]));
        // Looping: every accepted POST replays 200 {"ok":true} forever.
        let hooks = Arc::new(FakeTransport::new_looping(vec![json_resp(
            serde_json::json!({"ok": true}),
        )]));
        let (webhook, _handle) = WebhookDispatcher::start(
            hooks.clone(),
            Some("http://127.0.0.1:9123/hook".into()),
            "hook-secret".into(),
            Arc::new(allowed.iter().map(|s| s.to_string()).collect()),
            Duration::ZERO,
            5,
        );
        let engine = Engine::new(&dir, &sample_session("acct-10001"), opts, ilink.clone(), webhook).unwrap();
        Fixture { dir, engine, ilink, hooks }
    }

    fn inbound_msg(id: u64, from: &str, text: &str, ctx: &str) -> Message {
        let raw = serde_json::json!({
            "seq": id,
            "message_id": id,
            "from_user_id": from,
            "message_type": 1,
            "item_list": [{"type": 1, "text_item": {"text": text}}],
            "context_token": ctx,
            "from_nick": "Alice",
        });
        serde_json::from_value(raw).unwrap()
    }

    async fn wait_for_requests(fake: &Arc<FakeTransport>, n: usize) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while fake.request_count() < n {
            assert!(Instant::now() < deadline, "timed out waiting for {n} webhook posts");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    /// Empty the bus channel so later next_event calls see only new events.
    fn drain_events(rx: &mut tokio::sync::broadcast::Receiver<Event>) {
        loop {
            match rx.try_recv() {
                Ok(_) | Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => continue,
                Err(_) => return,
            }
        }
    }

    /// Wait for the next event matching `pred`, skipping unrelated ones.
    /// Wait until a webhook POST with `x-wb-event == name` arrives.
    async fn wait_for_hook_event(fake: &Arc<FakeTransport>, name: &str) {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            for i in 0..fake.request_count() {
                if fake.request(i).header("x-wb-event") == Some(name) {
                    return;
                }
            }
            assert!(Instant::now() < deadline, "timed out waiting for webhook {name}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    async fn next_event_matching(
        rx: &mut tokio::sync::broadcast::Receiver<Event>,
        pred: impl Fn(&Event) -> bool,
        what: &str,
    ) -> Event {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match rx.try_recv() {
                Ok(ev) if pred(&ev) => return ev,
                Ok(_) | Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::TryRecvError::Empty) => {
                    assert!(Instant::now() < deadline, "timed out waiting for {what}");
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                Err(e) => panic!("{what}: {e}"),
            }
        }
    }

    async fn next_event(rx: &mut tokio::sync::broadcast::Receiver<Event>, what: &str) -> Event {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match rx.try_recv() {
                Ok(ev) => return ev,
                Err(tokio::sync::broadcast::error::TryRecvError::Empty) => {
                    assert!(Instant::now() < deadline, "timed out waiting for {what}");
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                Err(e) => panic!("{what}: {e}"),
            }
        }
    }

    #[tokio::test]
    async fn inbound_round_trip_journal_contacts_bus_webhook() {
        let fx = fixture("roundtrip", true);
        let mut events = fx.engine.subscribe();
        let msg = inbound_msg(1001, "u@im.wechat", "hello there", "ctx-1");
        fx.engine.handle_poll_event(PollEvent::Messages(vec![msg])).await;

        // Journal: seq assigned, raw preserved verbatim, parsed extracted.
        let entries = fx.engine.journal.read_range(1, 10).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].seq, 1);
        assert_eq!(entries[0].parsed.text.as_deref(), Some("hello there"));
        assert_eq!(entries[0].raw["context_token"], "ctx-1");
        assert_eq!(entries[0].raw["from_nick"], "Alice", "verbatim extras kept");

        // Contacts: learned only from inbound.
        let c = fx.engine.contacts.get("u@im.wechat").unwrap();
        assert_eq!(c.name, "Alice");
        assert_eq!(c.last_context_token.as_deref(), Some("ctx-1"));
        assert!(fx.engine.contacts.can_proactive("u@im.wechat"));

        // Bus: MessageReceived observed.
        match next_event(&mut events, "MessageReceived").await {
            Event::MessageReceived { seq, from, text, .. } => {
                assert_eq!((seq, from.as_str(), text.as_deref()), (1, "u@im.wechat", Some("hello there")));
            }
            other => panic!("wrong event {other:?}"),
        }

        // Webhook: signed, named, payload-shaped.
        wait_for_requests(&fx.hooks, 1).await;
        let req = fx.hooks.request(0);
        assert_eq!(req.header("x-wb-event"), Some("message.received"));
        let expected_sig = crate::webhook::sign_body("hook-secret", req.body.as_deref().unwrap());
        assert_eq!(req.header("x-wb-signature"), Some(expected_sig.as_str()));
        let body: serde_json::Value = serde_json::from_slice(req.body.as_deref().unwrap()).unwrap();
        assert_eq!(body["source"], "wechat-bridge");
        assert_eq!(body["account_id"], "acct-10001");
        assert_eq!(body["from_user"], "u@im.wechat");
        assert_eq!(body["from_name"], "Alice");
        assert_eq!(body["text"], "hello there");
        assert_eq!(body["message_id"], 1001);
        assert_eq!(body["is_command"], false);

        // A redelivered message id fans out nothing new.
        let dup = inbound_msg(1001, "u@im.wechat", "hello there", "ctx-1");
        fx.engine.handle_poll_event(PollEvent::Messages(vec![dup])).await;
        assert_eq!(fx.engine.journal.read_range(1, 10).unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[tokio::test]
    async fn outbound_direct_send_uses_context_and_confirms_on_echo() {
        let fx = fixture("direct", true);
        let mut events = fx.engine.subscribe();
        // Learn the contact (inbound carries the context token).
        let msg = inbound_msg(1001, "u@im.wechat", "ping", "ctx-1");
        fx.engine.handle_poll_event(PollEvent::Messages(vec![msg])).await;
        // Drain the inbound events so later asserts are precise.
        let _ = events.try_recv();

        // Script the sendmessage ack.
        fx.ilink.push(send_ok(2002));
        let resp = fx
            .engine
            .send_text(SendRequest {
                to_query: "Alice",
                text: "hi",
                source: "api",
                request_id: Some("r1"),
                allow_buffer: true,
            })
            .await;
        let SendResponse::Direct { message_id, stage } = resp else {
            panic!("want Direct, got {resp:?}")
        };
        assert_eq!(message_id, 2002);
        assert_eq!(stage, DeliveryStage::Direct { message_id: 2002 });

        // The wire request echoed the learned context token + client_id.
        let req = fx.ilink.last_request();
        assert!(req.url.contains("/ilink/bot/sendmessage"));
        let body = req.body_json();
        assert_eq!(body["msg"]["to_user_id"], "u@im.wechat");
        assert_eq!(body["msg"]["context_token"], "ctx-1");
        assert!(body["msg"]["client_id"]
            .as_str()
            .unwrap()
            .starts_with("wechatbridge-"));

        // Contacts counted one consecutive send; stage recorded by request_id.
        assert_eq!(fx.engine.contacts.get("u@im.wechat").unwrap().consecutive_sends, 1);
        assert_eq!(fx.engine.gate.stage_of("r1"), Some(DeliveryStage::Direct { message_id: 2002 }));

        // Bus MessageSent; then the bot echo flips the stage to confirmed.
        match next_event(&mut events, "MessageSent").await {
            Event::MessageSent { to, message_id } => {
                assert_eq!((to.as_str(), message_id), ("u@im.wechat", Some(2002)));
            }
            other => panic!("wrong event {other:?}"),
        }
        fx.engine.handle_poll_event(PollEvent::Echoes(vec![2002])).await;
        assert_eq!(fx.engine.gate.stage_of("r1"), Some(DeliveryStage::Confirmed { message_id: 2002 }));
        match next_event(&mut events, "EchoConfirmed").await {
            Event::EchoConfirmed { message_id } => assert_eq!(message_id, 2002),
            other => panic!("wrong event {other:?}"),
        }
        // A stray echo for an unknown id is a no-op.
        fx.engine.handle_poll_event(PollEvent::Echoes(vec![999999])).await;
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[tokio::test]
    async fn idempotent_replay_and_conflict_on_outbound() {
        let fx = fixture("idem", true);
        let msg = inbound_msg(1001, "u@im.wechat", "ping", "ctx-1");
        fx.engine.handle_poll_event(PollEvent::Messages(vec![msg])).await;
        fx.ilink.push(send_ok(2002));
        let first = fx
            .engine
            .send_text(SendRequest {
                to_query: "u@im.wechat",
                text: "hi",
                source: "api",
                request_id: Some("r1"),
                allow_buffer: true,
            })
            .await;
        assert!(matches!(first, SendResponse::Direct { .. }));
        let requests_after_first = fx.ilink.request_count();

        // Replay (same request_id + same fingerprint): original result,
        // deduplicated, NO new upstream send.
        let replay = fx
            .engine
            .send_text(SendRequest {
                to_query: "u@im.wechat",
                text: "hi",
                source: "api",
                request_id: Some("r1"),
                allow_buffer: true,
            })
            .await;
        assert_eq!(replay, SendResponse::Replayed {
            stage: DeliveryStage::Direct { message_id: 2002 },
            buffered: false,
        });
        assert_eq!(fx.ilink.request_count(), requests_after_first, "replay never re-sends");
        // Counter unchanged by the replay.
        assert_eq!(fx.engine.contacts.get("u@im.wechat").unwrap().consecutive_sends, 1);

        // Conflict (same request_id, different payload).
        let conflict = fx
            .engine
            .send_text(SendRequest {
                to_query: "u@im.wechat",
                text: "different",
                source: "api",
                request_id: Some("r1"),
                allow_buffer: true,
            })
            .await;
        assert_eq!(conflict, SendResponse::IdempotencyConflict);
        assert_eq!(fx.ilink.request_count(), requests_after_first);
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[tokio::test]
    async fn tenth_send_carries_warn_footer_then_buffers() {
        let fx = fixture("warn", true);
        let mut events = fx.engine.subscribe();
        let msg = inbound_msg(1001, "u@im.wechat", "ping", "ctx-1");
        fx.engine.handle_poll_event(PollEvent::Messages(vec![msg])).await;
        let _ = events.try_recv();

        // Nine scripted sends (counter 0 → 9).
        for i in 0..9 {
            fx.ilink.push(send_ok(2000 + i));
            let resp = fx
                .engine
                .send_text(SendRequest {
                    to_query: "u@im.wechat",
                    text: "spam",
                    source: "api",
                    request_id: None,
                    allow_buffer: true,
                })
                .await;
            assert!(matches!(resp, SendResponse::Direct { .. }), "send {i}: {resp:?}");
        }
        assert_eq!(fx.engine.contacts.get("u@im.wechat").unwrap().consecutive_sends, 9);
        drain_events(&mut events);

        // The 10th goes out WITH the footer appended, status Warned.
        fx.ilink.push(send_ok(3000));
        let resp = fx
            .engine
            .send_text(SendRequest {
                to_query: "u@im.wechat",
                text: "tenth",
                source: "api",
                request_id: None,
                allow_buffer: true,
            })
            .await;
        assert!(matches!(resp, SendResponse::Direct { message_id: 3000, .. }));
        let body = fx.ilink.last_request().body_json();
        let sent_text = body["msg"]["item_list"][0]["text_item"]["text"].as_str().unwrap();
        assert_eq!(sent_text, format!("tenth\n{WARN_FOOTER}"), "footer appended to the 10th");
        assert_eq!(fx.engine.contacts.get("u@im.wechat").unwrap().delivery_status, crate::store::contacts::DeliveryStatus::Warned);

        // The 11th buffers: no upstream request, queue gains an entry.
        let before = fx.ilink.request_count();
        let resp = fx
            .engine
            .send_text(SendRequest {
                to_query: "u@im.wechat",
                text: "eleventh",
                source: "api",
                request_id: Some("r11"),
                allow_buffer: true,
            })
            .await;
        let SendResponse::Buffered { entry_id, blocked_reason } = resp else {
            panic!("want Buffered, got {resp:?}")
        };
        assert_eq!(blocked_reason, crate::store::pending::BlockedReason::Quota10);
        assert_eq!(fx.ilink.request_count(), before, "buffered send never hits upstream");
        assert_eq!(fx.engine.pending.pending_for("u@im.wechat").len(), 1);
        match next_event_matching(&mut events, |ev| matches!(ev, Event::DeliveryBuffered { .. }), "DeliveryBuffered").await {
            Event::DeliveryBuffered { to, entry_id: eid } => {
                assert_eq!((to.as_str(), eid.as_str()), ("u@im.wechat", entry_id.as_str()));
            }
            other => panic!("wrong event {other:?}"),
        }
        // message.received + message.sent + the buffered alert.
        wait_for_hook_event(&fx.hooks, "delivery.buffered").await;

        // allow_buffer=false → Refused (canonical API maps to HTTP 400).
        let resp = fx
            .engine
            .send_text(SendRequest {
                to_query: "u@im.wechat",
                text: "no-buffer",
                source: "api",
                request_id: None,
                allow_buffer: false,
            })
            .await;
        assert!(matches!(resp, SendResponse::Refused { .. }));
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[tokio::test]
    async fn inbound_reply_auto_flushes_buffered_oldest_first() {
        let fx = fixture("autoflush", true);
        let mut events = fx.engine.subscribe();
        let msg = inbound_msg(1001, "u@im.wechat", "ping", "ctx-1");
        fx.engine.handle_poll_event(PollEvent::Messages(vec![msg])).await;
        let _ = events.try_recv();
        // Prime the contact to the limit, then buffer two messages.
        for _ in 0..10 {
            fx.engine.contacts.record_send("u@im.wechat", crate::store::contacts::DeliveryStatus::Normal).unwrap();
        }
        for text in ["first", "second"] {
            fx.engine
                .send_text(SendRequest {
                    to_query: "u@im.wechat",
                    text,
                    source: "api",
                    request_id: None,
                    allow_buffer: true,
                })
                .await;
        }
        assert_eq!(fx.engine.pending.pending_for("u@im.wechat").len(), 2);
        drain_events(&mut events);

        // The reply arrives: auto-flush fires, oldest first, with spacing.
        fx.ilink.push(send_ok(5001));
        fx.ilink.push(send_ok(5002));
        let reply = inbound_msg(3001, "u@im.wechat", "hi, what did I miss?", "ctx-2");
        fx.engine.handle_poll_event(PollEvent::Messages(vec![reply])).await;

        assert_eq!(fx.engine.pending.pending_for("u@im.wechat").len(), 0, "queue drained");
        assert_eq!(fx.engine.contacts.get("u@im.wechat").unwrap().consecutive_sends, 2,
            "reset by inbound, then two flush sends counted");
        let sent_texts: Vec<String> = (0..2)
            .map(|i| {
                let body = fx.ilink.request(
                    fx.ilink.request_count() - 2 + i,
                ).body_json();
                body["msg"]["item_list"][0]["text_item"]["text"].as_str().unwrap().to_string()
            })
            .collect();
        assert_eq!(sent_texts, vec!["first", "second"], "oldest flushed first");

        // Per-message message.sent events (same shape as direct sends),
        // then the batch DeliveryFlushed. The reply's own MessageReceived
        // fans out before the flush events.
        let mut sent_ids = Vec::new();
        let flushed;
        loop {
            match next_event(&mut events, "flush events").await {
                Event::MessageSent { to, message_id } => {
                    assert_eq!(to, "u@im.wechat");
                    sent_ids.push(message_id);
                }
                Event::DeliveryFlushed { to, count } => {
                    assert_eq!(to, "u@im.wechat");
                    flushed = Some(count);
                    break;
                }
                Event::MessageReceived { .. } | Event::EchoConfirmed { .. } => continue,
                other => panic!("unexpected event {other:?}"),
            }
        }
        assert_eq!(sent_ids, vec![Some(5001), Some(5002)], "one message.sent per flushed entry");
        assert_eq!(flushed, Some(2));
        wait_for_hook_event(&fx.hooks, "delivery.flushed").await;
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[tokio::test]
    async fn poller_to_engine_end_to_end() {
        let fx = fixture("poller", true);
        let _events = fx.engine.subscribe();
        // Round 1: a user message + a fresh cursor; round 2+: empty.
        fx.ilink.push(json_resp(serde_json::json!({"ret": 0}))); // notifystart
        fx.ilink.push(json_resp(serde_json::json!({
            "ret": 0,
            "get_updates_buf": "cursor-1",
            "msgs": [{
                "seq": 1,
                "message_id": 1001,
                "from_user_id": "u@im.wechat",
                "message_type": 1,
                "item_list": [{"type": 1, "text_item": {"text": "via poller"}}],
                "context_token": "ctx-9",
            }],
        })));
        // Keep the script fed while the poller re-polls until shutdown; the
        // last one serves notifystop on unwind.
        for _ in 0..6 {
            fx.ilink.push(json_resp(serde_json::json!({"ret": 0})));
        }
        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        let engine = fx.engine.clone();
        let run_task = tokio::spawn(async move { engine.run(shutdown_rx.clone()).await });

        let deadline = Instant::now() + Duration::from_secs(3);
        while fx.engine.journal.read_range(1, 10).unwrap().is_empty() {
            assert!(Instant::now() < deadline, "poller → engine fan-out never happened");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let entries = fx.engine.journal.read_range(1, 10).unwrap();
        assert_eq!(entries[0].parsed.text.as_deref(), Some("via poller"));
        assert!(fx.engine.contacts.get("u@im.wechat").is_some());
        // Cursor advanced and persisted (write-through on change).
        assert_eq!(fx.engine.cursor.get(), "cursor-1");

        // Shutdown stops the loop promptly; the fed rounds cover polls +
        // notifystop on unwind.
        let _ = shutdown_tx.send(true);
        let _ = run_task.await;
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[tokio::test]
    async fn session_alert_goes_to_alert_to_when_enabled() {
        let opts = EngineOptions {
            alert_to: Some("filehelper".into()),
            send_spacing: Duration::ZERO,
            ..Default::default()
        };
        let fx = fixture_opts("alert-on", opts, &[]);
        fx.ilink.push(json_resp(serde_json::json!({"ret":0,"message_id": 42})));
        fx.engine.handle_session_expired();
        let deadline = Instant::now() + Duration::from_secs(2);
        while fx.ilink.request_count() == 0 {
            assert!(Instant::now() < deadline, "session alert never sent");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let body = fx.ilink.request(0).body_json();
        assert_eq!(body["msg"]["to_user_id"], "filehelper");
        let text = body["msg"]["item_list"][0]["text_item"]["text"]
            .as_str()
            .unwrap();
        assert!(
            text.starts_with("[wechat-bridge] session expired"),
            "{text}"
        );
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[tokio::test]
    async fn alerts_disabled_without_alert_to() {
        let fx = fixture_with("alert-off", true, &[], Duration::from_secs(1));
        fx.engine.handle_session_expired();
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(
            fx.ilink.request_count(),
            0,
            "no alert traffic when alert_to is unset"
        );
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[tokio::test]
    async fn session_expired_fans_out_and_stops_when_retry_disabled() {
        let fx = fixture("stale", true);
        let mut events = fx.engine.subscribe();
        fx.ilink.push(json_resp(serde_json::json!({"ret": 0}))); // notifystart
        fx.ilink.push(json_resp(serde_json::json!({"ret": -14, "errmsg": "session expired"})));
        // Serves the notifystop issued when the run loop exits on -14.
        fx.ilink.push(json_resp(serde_json::json!({"ret": 0})));
        let (_shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        let engine = fx.engine.clone();
        let run_task = tokio::spawn(async move { engine.run(shutdown_rx.clone()).await });
        match next_event(&mut events, "SessionExpired").await {
            Event::SessionExpired => {}
            other => panic!("wrong event {other:?}"),
        }
        // stale_retry == 0 → the run loop exits without being told.
        let _ = tokio::time::timeout(Duration::from_secs(2), run_task).await
            .expect("run loop should stop when stale_retry is 0");
        wait_for_requests(&fx.hooks, 1).await;
        assert_eq!(fx.hooks.request(0).header("x-wb-event"), Some("session.expired"));
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[tokio::test]
    async fn unknown_contact_query_fails_with_plan_error() {
        let fx = fixture("unknown", true);
        let resp = fx
            .engine
            .send_text(SendRequest {
                to_query: "ghost",
                text: "x",
                source: "api",
                request_id: None,
                allow_buffer: true,
            })
            .await;
        let SendResponse::Failed { error } = resp else {
            panic!("want Failed, got {resp:?}")
        };
        assert_eq!(error, "contact not found: ghost (user must message the bot first)");
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[tokio::test]
    async fn quoted_inbound_fans_out_with_resolved_quoted_text() {
        let fx = fixture("quote", true);
        // Original message, recorded into the quote cache with its svr_id.
        let mut original = inbound_msg(1001, "u@im.wechat", "the original", "ctx-1");
        original
            .extra
            .insert("svr_id".into(), serde_json::json!("1001"));
        fx.engine
            .handle_poll_event(PollEvent::Messages(vec![original]))
            .await;
        // Quote of it: id-only ref_msg shape (hermes adapter.py:608).
        let raw = serde_json::json!({
            "seq": 1002,
            "message_id": 1002,
            "from_user_id": "u@im.wechat",
            "message_type": 1,
            "item_list": [{
                "type": 1,
                "text_item": {"text": "reply"},
                "ref_msg": {"svr_id": "1001"}
            }],
            "context_token": "ctx-1",
            "svr_id": "1002",
        });
        let quoted: Message = serde_json::from_value(raw.clone()).unwrap();
        fx.engine
            .handle_poll_event(PollEvent::Messages(vec![quoted]))
            .await;
        wait_for_requests(&fx.hooks, 2).await;
        let body = fx.hooks.request(1).body_json();
        assert_eq!(
            body["quoted_text"].as_str(),
            Some("the original"),
            "cache hit resolves the id-only ref: {body}"
        );
        assert!(body["reference"].is_object(), "raw ref_msg kept");
        // A non-quoted fan-out carries quoted_text:null (fixed shape).
        let first = fx.hooks.request(0).body_json();
        assert!(first["quoted_text"].is_null());
        let _ = raw;
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[tokio::test]
    async fn inbound_voice_is_decoded_to_wav_and_fanned_out() {
        use silkr_core::{BitRate, EncodeOptions, SampleRate};
        let fx = fixture("voice-wav", true);
        // Real SILK payload via the vendored encoder (Tencent framing).
        let silk = silkr_core::encode_silk(
            &vec![0u8; 960],
            EncodeOptions {
                sample_rate: SampleRate::Hz24000,
                bit_rate: BitRate::try_from(48_000).unwrap(),
                ..EncodeOptions::default()
            },
        )
        .expect("encode");
        // CDN download serves the .silk bytes.
        fx.ilink.push_response(200, vec![], &silk);
        let raw = serde_json::json!({
            "seq": 500,
            "message_id": 500,
            "from_user_id": "u@im.wechat",
            "message_type": 1,
            "item_list": [{
                "type": 3,
                "voice_item": {"media": {"encrypt_query_param": "p1"}, "text": "hi"}
            }],
            "context_token": "ctx-1",
        });
        let m: Message = serde_json::from_value(raw).unwrap();
        fx.engine
            .handle_poll_event(PollEvent::Messages(vec![m]))
            .await;
        wait_for_requests(&fx.hooks, 1).await;
        let body = fx.hooks.request(0).body_json();
        let wav_rel = body["media"]["wav_path"]
            .as_str()
            .expect("wav_path in the fan-out payload")
            .trim_start_matches("/media/")
            .to_string();
        assert!(wav_rel.ends_with(".wav"), "{wav_rel}");
        assert_eq!(body["media"]["audio"]["format"], "wav");
        assert_eq!(body["media"]["audio"]["sample_rate"], 24_000);
        assert_eq!(body["media"]["audio"]["duration_ms"], 20);
        // The wav file exists next to the .silk with a RIFF header.
        let wav = std::fs::read(fx.dir.join("media").join(&wav_rel)).expect("wav on disk");
        assert_eq!(&wav[0..4], b"RIFF");
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[tokio::test]
    async fn uncertain_send_is_surfaced_not_retried() {
        let fx = fixture("uncertain", true);
        let msg = inbound_msg(1001, "u@im.wechat", "ping", "ctx-1");
        fx.engine.handle_poll_event(PollEvent::Messages(vec![msg])).await;
        // Timeout inside sendmessage → Uncertain (never retried).
        fx.ilink.push(Scripted2::Timeout);
        let resp = fx
            .engine
            .send_text(SendRequest {
                to_query: "u@im.wechat",
                text: "maybe",
                source: "api",
                request_id: None,
                allow_buffer: true,
            })
            .await;
        assert_eq!(resp, SendResponse::AcceptedUnconfirmed);
        assert_eq!(fx.ilink.request_count(), 1, "no auto-retry after timeout");
        assert_eq!(fx.engine.contacts.get("u@im.wechat").unwrap().consecutive_sends, 1,
            "uncertain counts its chunk (conservative delivered-assumption)");
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[tokio::test]
    async fn chunked_send_counts_each_upstream_message() {
        let fx = fixture("chunkcount", true);
        let msg = inbound_msg(1001, "u@im.wechat", "ping", "ctx-1");
        fx.engine.handle_poll_event(PollEvent::Messages(vec![msg])).await;
        // 9000 chars at the 4000 default → 3 upstream messages, one API
        // call. The >1800-char text also triggers the typing hook: its
        // getconfig ticket fetch fails (Io) and is skipped, one request
        // per hook.
        let text = "a".repeat(9000);
        fx.ilink.push(Scripted2::Io("no typing ticket".into()));
        for i in 0..3 {
            fx.ilink.push(send_ok(6000 + i));
        }
        fx.ilink.push(Scripted2::Io("no typing ticket".into()));
        let resp = fx
            .engine
            .send_text(SendRequest {
                to_query: "u@im.wechat",
                text: &text,
                source: "api",
                request_id: None,
                allow_buffer: true,
            })
            .await;
        assert!(matches!(resp, SendResponse::Direct { message_id: 6002, .. }));
        assert_eq!(fx.ilink.request_count(), 5, "typing hook (2) + three chunks");
        assert_eq!(
            fx.engine.contacts.get("u@im.wechat").unwrap().consecutive_sends, 3,
            "the reply-limit counter counts MESSAGES, not API calls"
        );
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[tokio::test]
    async fn text_chunk_limit_knob_chunks_small_texts() {
        let fx = fixture_opts(
            "chunkknob",
            EngineOptions {
                auto_flush: true,
                send_spacing: Duration::ZERO,
                stale_retry: Duration::from_secs(3600),
                text_chunk_limit: 50,
                ..Default::default()
            },
            &[],
        );
        let msg = inbound_msg(1001, "u@im.wechat", "ping", "ctx-1");
        fx.engine.handle_poll_event(PollEvent::Messages(vec![msg])).await;
        let text = "a".repeat(120);
        for i in 0..3 {
            fx.ilink.push(send_ok(i + 1));
        }
        let resp = fx
            .engine
            .send_text(SendRequest {
                to_query: "u@im.wechat",
                text: &text,
                source: "api",
                request_id: None,
                allow_buffer: true,
            })
            .await;
        assert!(matches!(resp, SendResponse::Direct { message_id: 3, .. }));
        assert_eq!(fx.ilink.request_count(), 3, "limit 50 chunks 120 chars into 3");
        let lens: Vec<usize> = (0..3)
            .map(|i| {
                fx.ilink.request(i).body_json()["msg"]["item_list"][0]["text_item"]["text"]
                    .as_str()
                    .unwrap()
                    .chars()
                    .count()
            })
            .collect();
        assert_eq!(lens, vec![50, 50, 20]);
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[tokio::test]
    async fn concurrent_duplicate_request_id_sends_exactly_once() {
        // Spacing forces task 1 to yield mid-send so task 2 passes the
        // pre-lock check first — the race the double-check must absorb.
        let fx = fixture_opts(
            "dupe",
            EngineOptions {
                auto_flush: true,
                send_spacing: Duration::from_millis(20),
                stale_retry: Duration::from_secs(3600),
                ..Default::default()
            },
            &[],
        );
        let msg = inbound_msg(1001, "u@im.wechat", "ping", "ctx-1");
        fx.engine.handle_poll_event(PollEvent::Messages(vec![msg])).await;
        fx.ilink.push(send_ok(2002));
        let e1 = fx.engine.clone();
        let t1 = tokio::spawn(async move {
            e1.send_text(SendRequest {
                to_query: "u@im.wechat",
                text: "hi",
                source: "api",
                request_id: Some("rd"),
                allow_buffer: true,
            })
            .await
        });
        let e2 = fx.engine.clone();
        let t2 = tokio::spawn(async move {
            e2.send_text(SendRequest {
                to_query: "u@im.wechat",
                text: "hi",
                source: "api",
                request_id: Some("rd"),
                allow_buffer: true,
            })
            .await
        });
        let (r1, r2) = (t1.await.unwrap(), t2.await.unwrap());
        let directs = [&r1, &r2].iter().filter(|r| matches!(r, SendResponse::Direct { .. })).count();
        let replays = [&r1, &r2].iter().filter(|r| matches!(r, SendResponse::Replayed { .. })).count();
        assert_eq!(directs, 1, "exactly one upstream send: {r1:?} / {r2:?}");
        assert_eq!(replays, 1, "second arrival replays: {r1:?} / {r2:?}");
        assert_eq!(fx.ilink.request_count(), 1, "transport saw exactly one sendmessage");
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[tokio::test]
    async fn crash_mid_send_records_intent_and_blocks_resend() {
        let fx = fixture("idemintent", true);
        let msg = inbound_msg(1001, "u@im.wechat", "ping", "ctx-1");
        fx.engine.handle_poll_event(PollEvent::Messages(vec![msg])).await;
        // The send hangs mid-flight; claim_request_id already recorded the
        // intent before the send future ran.
        fx.ilink.push(Scripted2::Hang);
        fx.ilink.push(send_ok(7)); // must never be consumed
        let engine = fx.engine.clone();
        let t = tokio::spawn(async move {
            engine
                .send_text(SendRequest {
                    to_query: "u@im.wechat",
                    text: "hi",
                    source: "api",
                    request_id: Some("ri"),
                    allow_buffer: true,
                })
                .await
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        while fx.ilink.request_count() == 0 {
            assert!(Instant::now() < deadline, "send never reached the transport");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // "Crash": the sender task dies mid-send; the intent survives.
        t.abort();
        let resp = fx
            .engine
            .send_text(SendRequest {
                to_query: "u@im.wechat",
                text: "hi",
                source: "api",
                request_id: Some("ri"),
                allow_buffer: true,
            })
            .await;
        assert_eq!(
            resp,
            SendResponse::Replayed {
                stage: DeliveryStage::AcceptedUnconfirmed,
                buffered: false,
            },
            "in-flight intent replays instead of re-sending"
        );
        assert_eq!(fx.ilink.request_count(), 1, "never re-sent after the crash");
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[tokio::test]
    async fn ttl_sweeper_discards_from_the_engine_loop() {
        let dir = tempdir("sweep");
        let ilink = Arc::new(FakeTransport::new_looping(vec![json_resp(serde_json::json!(
            {"ret": 0, "get_updates_buf": "c", "msgs": []}
        ))]));
        let hooks = Arc::new(FakeTransport::new_looping(vec![json_resp(
            serde_json::json!({"ok": true}),
        )]));
        let (webhook, _handle) = WebhookDispatcher::start(
            hooks.clone(),
            Some("http://127.0.0.1:9123/hook".into()),
            "hook-secret".into(),
            Arc::new(Vec::new()),
            Duration::ZERO,
            5,
        );
        let engine = Engine::new(
            &dir,
            &sample_session("acct-10001"),
            EngineOptions {
                auto_flush: true,
                send_spacing: Duration::ZERO,
                stale_retry: Duration::from_secs(3600),
                sweep_interval: Duration::from_millis(30),
                ..Default::default()
            },
            ilink,
            webhook,
        )
        .unwrap();
        let e = engine
            .gate
            .buffer(
                "u@im.wechat",
                "text",
                serde_json::json!({"text": "old"}),
                "api",
                crate::store::pending::BlockedReason::Quota10,
                None,
                None,
                false,
            )
            .unwrap();
        let past = unix_now() - 73 * 3600;
        engine
            .pending
            .update(&e.id, |p| {
                p.created_at = past;
                p.updated_at = past;
                true
            })
            .unwrap();
        let mut events = engine.subscribe();
        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        let eng = engine.clone();
        let run_task = tokio::spawn(async move { eng.run(shutdown_rx).await });
        // The loop (not a direct sweep_expired call) discards the entry
        // and fans out one delivery event for the sweep.
        match next_event_matching(&mut events, |ev| matches!(ev, Event::DeliverySwept { .. }), "DeliverySwept").await {
            Event::DeliverySwept { count } => assert_eq!(count, 1),
            other => panic!("wrong event {other:?}"),
        }
        assert_eq!(
            engine.pending.get(&e.id).unwrap().state,
            crate::store::pending::PendingState::Discarded,
            "discarded by the engine loop"
        );
        let _ = shutdown_tx.send(true);
        let _ = run_task.await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn auto_flush_stops_at_the_refilled_limit() {
        let fx = fixture("flushquota", true);
        let mut events = fx.engine.subscribe();
        let msg = inbound_msg(1001, "u@im.wechat", "ping", "ctx-1");
        fx.engine.handle_poll_event(PollEvent::Messages(vec![msg])).await;
        let _ = events.try_recv();
        // Prime the contact over the limit, then build a backlog of 30
        // buffered entries (no upstream calls while buffered).
        for _ in 0..10 {
            fx.engine.contacts.record_send("u@im.wechat", crate::store::contacts::DeliveryStatus::Normal).unwrap();
        }
        for i in 0..30 {
            let resp = fx
                .engine
                .send_text(SendRequest {
                    to_query: "u@im.wechat",
                    text: &format!("m{i}"),
                    source: "api",
                    request_id: None,
                    allow_buffer: true,
                })
                .await;
            assert!(matches!(resp, SendResponse::Buffered { .. }));
        }
        assert_eq!(fx.engine.pending.pending_for("u@im.wechat").len(), 30);
        // Script exactly 10 acks: the reply resets the counter and the
        // flush must stop at the refilled limit, leaving 11+ Pending.
        for i in 0..10 {
            fx.ilink.push(send_ok(7000 + i));
        }
        drain_events(&mut events);
        let reply = inbound_msg(3001, "u@im.wechat", "hi", "ctx-2");
        fx.engine.handle_poll_event(PollEvent::Messages(vec![reply])).await;
        assert_eq!(fx.engine.pending.pending_for("u@im.wechat").len(), 20, "entries 11+ remain Pending");
        match next_event_matching(&mut events, |ev| matches!(ev, Event::DeliveryFlushed { .. }), "DeliveryFlushed").await {
            Event::DeliveryFlushed { to, count } => assert_eq!((to.as_str(), count), ("u@im.wechat", 10)),
            other => panic!("wrong event {other:?}"),
        }
        assert_eq!(fx.engine.contacts.get("u@im.wechat").unwrap().consecutive_sends, 10);
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[tokio::test]
    async fn echo_before_await_registration_still_confirms() {
        let fx = fixture("echorace", true);
        // A Direct stage exists but no echo await was registered (the race).
        fx.engine.gate.record_stage("out-4242", DeliveryStage::Direct { message_id: 4242 });
        let mut events = fx.engine.subscribe();
        fx.engine.handle_poll_event(PollEvent::Echoes(vec![4242])).await;
        assert_eq!(
            fx.engine.gate.stage_of("out-4242"),
            Some(DeliveryStage::Confirmed { message_id: 4242 }),
            "echo race: stage flipped via the fallback scan, not dropped"
        );
        match next_event(&mut events, "EchoConfirmed").await {
            Event::EchoConfirmed { message_id } => assert_eq!(message_id, 4242),
            other => panic!("wrong event {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[tokio::test]
    async fn login_and_logout_alerts_fan_out_to_bus_and_webhook() {
        let fx = fixture("alerts", true);
        let mut events = fx.engine.subscribe();
        fx.engine.notify_login();
        match next_event(&mut events, "Login").await {
            Event::Login => {}
            other => panic!("wrong event {other:?}"),
        }
        wait_for_hook_event(&fx.hooks, "login").await;
        fx.engine.notify_logout();
        match next_event(&mut events, "Logout").await {
            Event::Logout => {}
            other => panic!("wrong event {other:?}"),
        }
        wait_for_hook_event(&fx.hooks, "logout").await;
        // Payloads carry the account id.
        let login_req = (0..fx.hooks.request_count())
            .map(|i| fx.hooks.request(i))
            .find(|r| r.header("x-wb-event") == Some("login"))
            .expect("login webhook");
        let body: serde_json::Value =
            serde_json::from_slice(login_req.body.as_deref().unwrap()).unwrap();
        assert_eq!(body["event"], "login");
        assert_eq!(body["account_id"], "acct-10001");
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[tokio::test]
    async fn allowed_senders_gate_on_webhook_fanout() {
        let fx = fixture_with("gate", true, &["u@im.wechat"], Duration::ZERO);
        let mut events = fx.engine.subscribe();
        // Non-allowed sender: journaled + on the bus, but NOT webhookevent.
        let stranger = inbound_msg(1002, "stranger@im.wechat", "who?", "ctx-s");
        fx.engine.handle_poll_event(PollEvent::Messages(vec![stranger])).await;
        match next_event(&mut events, "MessageReceived (stranger)").await {
            Event::MessageReceived { from, .. } => assert_eq!(from, "stranger@im.wechat"),
            other => panic!("wrong event {other:?}"),
        }
        // Allowed sender: webhook fires.
        let allowed = inbound_msg(1003, "u@im.wechat", "hi!", "ctx-1");
        fx.engine.handle_poll_event(PollEvent::Messages(vec![allowed])).await;
        wait_for_hook_event(&fx.hooks, "message.received").await;
        let reqs: Vec<String> = (0..fx.hooks.request_count())
            .filter_map(|i| fx.hooks.request(i).header("x-wb-event").map(str::to_string))
            .collect();
        assert_eq!(reqs, vec!["message.received"], "stranger's message was gated");
        let body: serde_json::Value =
            serde_json::from_slice(fx.hooks.request(0).body.as_deref().unwrap()).unwrap();
        assert_eq!(body["from_user"], "u@im.wechat");
        // Both senders are still journaled (the gate is fan-out only).
        assert_eq!(fx.engine.journal.read_range(1, 10).unwrap().len(), 2);
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[tokio::test]
    async fn session_expired_with_stale_retry_keeps_polling() {
        // stale_retry = 150 ms: after -14 the poller pauses, probes again,
        // and the engine must still consume the next batch.
        let fx = fixture_with("retry", true, &[], Duration::from_millis(150));
        let mut events = fx.engine.subscribe();
        fx.ilink.push(json_resp(serde_json::json!({"ret": 0}))); // notifystart
        fx.ilink.push(json_resp(serde_json::json!({
            "ret": -14, "errmsg": "session expired",
        })));
        fx.ilink.push(json_resp(serde_json::json!({
            "ret": 0,
            "msgs": [{
                "seq": 2,
                "message_id": 1005,
                "from_user_id": "u@im.wechat",
                "message_type": 1,
                "item_list": [{"type": 1, "text_item": {"text": "back online"}}],
            }],
        })));
        // Feed the post-recovery poll rounds + notifystop until shutdown.
        for _ in 0..6 {
            fx.ilink.push(json_resp(serde_json::json!({"ret": 0})));
        }
        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        let engine = fx.engine.clone();
        let run_task = tokio::spawn(async move { engine.run(shutdown_rx.clone()).await });
        match next_event(&mut events, "SessionExpired").await {
            Event::SessionExpired => {}
            other => panic!("wrong event {other:?}"),
        }
        // The retry round delivers a message: the loop is still alive.
        let deadline = Instant::now() + Duration::from_secs(3);
        while fx.engine.journal.read_range(1, 10).unwrap().is_empty() {
            assert!(Instant::now() < deadline, "engine stopped retrying");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let _ = shutdown_tx.send(true);
        // Serves the notifystop issued on unwind (script may otherwise run
        // dry if the poller already consumed the batch).
        fx.ilink.push(json_resp(serde_json::json!({"ret": 0})));
        let _ = run_task.await;
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    // ---- §Task 4.3: builtin commands (opt-in, WECHAT_BUILTIN_COMMANDS) ----

    #[test]
    fn builtin_command_parsing_table() {
        // Exact matches.
        assert_eq!(parse_builtin_command(Some("/help")), Some(BuiltinCommand::Help));
        assert_eq!(parse_builtin_command(Some("/uid")), Some(BuiltinCommand::Uid));
        assert_eq!(parse_builtin_command(Some("/pull")), Some(BuiltinCommand::Pull));
        assert_eq!(parse_builtin_command(Some("/status")), Some(BuiltinCommand::Status));
        // Case + surrounding whitespace tolerant; args carried separately.
        assert_eq!(parse_builtin_command(Some("  /UID 42 ")), Some(BuiltinCommand::Uid));
        assert_eq!(split_command("/pull now").1, "now");
        assert_eq!(split_command("  /STATUS ").0, "/status");
        // Unknown /commands and non-command text fan out untouched.
        assert_eq!(parse_builtin_command(Some("/unknown")), None);
        assert_eq!(parse_builtin_command(Some("/helpx")), None);
        assert_eq!(parse_builtin_command(Some("hello there")), None);
        assert_eq!(parse_builtin_command(Some("   ")), None);
        assert_eq!(parse_builtin_command(None), None);
    }

    #[tokio::test]
    async fn builtin_commands_default_off_fan_out_without_reply() {
        let fx = fixture("builtin-off", true); // EngineOptions::default → builtin_commands: false
        let msg = inbound_msg(1001, "u@im.wechat", "/status", "ctx-1");
        fx.engine.handle_poll_event(PollEvent::Messages(vec![msg])).await;
        wait_for_requests(&fx.hooks, 1).await;
        // The command text still fans out, marked as a command...
        let body = fx.hooks.request(0).body_json();
        assert_eq!(body["text"], "/status");
        assert_eq!(body["is_command"], true);
        assert_eq!(body["command"], "/status");
        // ...but nothing is sent back on the ilink transport.
        assert_eq!(fx.ilink.request_count(), 0);
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[tokio::test]
    async fn builtin_commands_reply_before_fan_out_and_mark_payload() {
        let fx = fixture_opts(
            "builtin-on",
            EngineOptions { builtin_commands: true, ..Default::default() },
            &[],
        );
        for (i, (text, reply_contains)) in [
            ("/help", "Builtin commands: /help, /uid, /pull, /status"),
            ("/UID", "Your user_id: u@im.wechat"),
            ("/status", "logged_in=true"),
        ]
        .into_iter()
        .enumerate()
        {
            fx.ilink.push(send_ok(9000));
            let msg = inbound_msg(1000 + i as u64, "u@im.wechat", text, "ctx-1");
            fx.engine.handle_poll_event(PollEvent::Messages(vec![msg])).await;
            // The reply went out to the sender via the outbound path...
            let sent_body = fx.ilink.last_request().body_json();
            let sent = sent_body["msg"]["item_list"][0]["text_item"]["text"]
                .as_str()
                .unwrap();
            assert!(sent.contains(reply_contains), "{text}: reply was {sent:?}");
            // ...and the fanned-out webhook payload is still command-marked.
            wait_for_requests(&fx.hooks, i + 1).await;
            let hook = fx.hooks.last_request().body_json();
            assert_eq!(hook["is_command"], true);
            assert_eq!(hook["command"], text.to_lowercase());
            assert_eq!(hook["args"], "");
        }
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[tokio::test]
    async fn builtin_pull_flushes_sender_buffer() {
        let fx = fixture_opts(
            "builtin-pull",
            EngineOptions { builtin_commands: true, ..Default::default() },
            &[],
        );
        // Learn the contact, prime it to the send limit, buffer two messages.
        let learn = inbound_msg(1, "u@im.wechat", "ping", "ctx-0");
        fx.engine.handle_poll_event(PollEvent::Messages(vec![learn])).await;
        for _ in 0..10 {
            fx.engine.contacts.record_send("u@im.wechat", crate::store::contacts::DeliveryStatus::Normal).unwrap();
        }
        for text in ["first", "second"] {
            fx.engine
                .send_text(SendRequest {
                    to_query: "u@im.wechat",
                    text,
                    source: "api",
                    request_id: None,
                    allow_buffer: true,
                })
                .await;
        }
        assert_eq!(fx.engine.pending.pending_for("u@im.wechat").len(), 2);
        // /pull: the flush (2 sends) + the flush-count reply (1 send).
        fx.ilink.push(send_ok(7001));
        fx.ilink.push(send_ok(7002));
        fx.ilink.push(send_ok(7003));
        let pull = inbound_msg(2, "u@im.wechat", "/pull", "ctx-2");
        fx.engine.handle_poll_event(PollEvent::Messages(vec![pull])).await;
        assert_eq!(fx.engine.pending.pending_for("u@im.wechat").len(), 0, "/pull drained the buffer");
        let reply_body = fx.ilink.last_request().body_json();
        let reply = reply_body["msg"]["item_list"][0]["text_item"]["text"].as_str().unwrap();
        assert_eq!(reply, "Flushed 2 buffered message(s).");
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[tokio::test]
    async fn builtin_unknown_command_fans_out_without_reply() {
        let fx = fixture_opts(
            "builtin-unknown",
            EngineOptions { builtin_commands: true, ..Default::default() },
            &[],
        );
        fx.engine
            .handle_poll_event(PollEvent::Messages(vec![inbound_msg(
                1001,
                "u@im.wechat",
                "/deploy prod",
                "ctx-1",
            )]))
            .await;
        wait_for_requests(&fx.hooks, 1).await;
        // Unknown commands are consumer business: passed through, not answered.
        let body = fx.hooks.request(0).body_json();
        assert_eq!(body["text"], "/deploy prod");
        assert_eq!(body["is_command"], true);
        assert_eq!(body["command"], "/deploy");
        assert_eq!(body["args"], "prod");
        assert_eq!(fx.ilink.request_count(), 0);
        let _ = std::fs::remove_dir_all(&fx.dir);
    }
}
