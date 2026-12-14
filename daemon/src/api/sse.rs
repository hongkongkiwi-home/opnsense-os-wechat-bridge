//! SSE fan-out hub: `message.received` events are pinned to their journal
//! seq (the only events with an `id:` line); every other event is live-only
//! and carries no id. All events are stored in a bounded replay ring and
//! broadcast to connected `/api/v1/events` streams. `Last-Event-ID`
//! therefore only ever holds journal seqs; replay merges the ring with the
//! journal (dedupe by id).
//!
//! §Phase 7 multi-account: every event is tagged with its engine's
//! `account_id` and each account's journal replays separately — the id
//! space is per-account (two accounts each have a seq 1). `Last-Event-ID`
//! and the default replay refer to the DEFAULT account; live streams carry
//! every account's events (distinguish by the `account_id` payload field).
//! The `/api/v1/events` account parameter (task 7.2) narrows both.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use tokio::sync::{broadcast, watch};

use crate::engine::{Engine, Event};
use crate::store::journal::{Journal, JournalEntry};

/// Ring capacity (§State: SSE replay ring, 500 events).
pub const REPLAY_RING_CAP: usize = 500;

/// Journal replay cap (review finding: replay must not truncate at the 500
/// ring capacity — the ring is a live snapshot, the journal is the
/// authoritative replay source).
const REPLAY_LIMIT: usize = 10_000;

/// One formatted SSE event awaiting a stream.
#[derive(Debug, Clone)]
pub struct StoredEvent {
    /// Owning engine's account id (§Phase 7: per-account journals, so also
    /// per-account id spaces).
    pub account_id: String,
    /// `journal seq` for `message.received` (the only event with an `id:`
    /// line, monotonic/dense); `None` for live-only events — they never
    /// enter the `Last-Event-ID` id space.
    pub id: Option<u64>,
    pub name: &'static str,
    pub data: serde_json::Value,
}

struct HubInner {
    ring: VecDeque<StoredEvent>,
    /// Per-account journal handles for replay (swapped/added on engine
    /// install; logout drops the account's entry).
    journals: HashMap<String, Arc<Journal>>,
    /// First installed account — the implicit replay scope when a request
    /// names no account.
    default_journal: Option<String>,
}

/// Cloned per subscriber/pump; the inner state is shared.
#[derive(Clone)]
pub struct Hub {
    inner: Arc<Mutex<HubInner>>,
    tx: broadcast::Sender<StoredEvent>,
}

impl Hub {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(1024);
        Self {
            inner: Arc::new(Mutex::new(HubInner {
                ring: VecDeque::new(),
                journals: HashMap::new(),
                default_journal: None,
            })),
            tx,
        }
    }
}

impl Default for Hub {
    fn default() -> Self {
        Self::new()
    }
}

impl Hub {
    fn inner(&self) -> std::sync::MutexGuard<'_, HubInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
    /// Point replay at the installed engine's journal. The first account
    /// installed becomes the default replay scope.
    pub(crate) fn set_journal(&self, account_id: &str, journal: Arc<Journal>) {
        let mut inner = self.inner();
        if inner.default_journal.is_none() {
            inner.default_journal = Some(account_id.to_owned());
        }
        inner.journals.insert(account_id.to_owned(), journal);
    }

    /// Drop an account's journal (logout/account removal); the default
    /// pointer moves to another installed account when it was the default.
    pub(crate) fn drop_journal(&self, account_id: &str) {
        let mut inner = self.inner();
        inner.journals.remove(account_id);
        if inner.default_journal.as_deref() == Some(account_id) {
            inner.default_journal = inner
                .journals
                .keys()
                .next()
                .cloned();
        }
    }

    /// Store + broadcast. `id = Some(seq)` pins the journal seq (replayable
    /// `message.received`); `None` marks a live-only event without an id.
    fn publish(&self, ev: StoredEvent) {
        {
            let mut inner = self.inner();
            if inner.ring.len() >= REPLAY_RING_CAP {
                inner.ring.pop_front();
            }
            inner.ring.push_back(ev.clone());
        }
        let _ = self.tx.send(ev);
    }

    /// Subscribe FIRST (no missed events), then replay with [`Self::replay`].
    #[allow(dead_code)] // task 3.4 events endpoint
    pub fn subscribe(&self) -> broadcast::Receiver<StoredEvent> {
        self.tx.subscribe()
    }

    /// Ring + journal entries with `id > after` for the requested account
    /// (None = the default account), deduped by id, in id order. The ring
    /// wins on collision (it is the fresher, in-memory snapshot). Live-only
    /// events (no id) are never replayed; when the journal read hits
    /// [`REPLAY_LIMIT`] a synthetic live-only `replay.truncated` marker is
    /// appended so consumers know to page via `/api/v1/messages` instead.
    /// Unknown account → empty replay (no panic, no cross-account leak).
    #[allow(dead_code)] // task 3.4 events endpoint
    pub fn replay(&self, after: u64, account_id: Option<&str>) -> Vec<StoredEvent> {
        let mut merged: BTreeMap<u64, StoredEvent> = BTreeMap::new();
        let mut capped_at = None;
        let scope;
        {
            let inner = self.inner();
            scope = account_id
                .map(str::to_owned)
                .or_else(|| inner.default_journal.clone());
            let journal = scope.as_deref().and_then(|a| inner.journals.get(a));
            if let Some(journal) = journal {
                let entries = journal.read_range(after + 1, REPLAY_LIMIT).unwrap_or_default();
                if entries.len() == REPLAY_LIMIT {
                    capped_at = entries.last().map(|e| e.seq);
                }
                for entry in entries {
                    if let Some(ev) =
                        journal_to_event(&entry, &scope.clone().unwrap_or_default())
                    {
                        merged.insert(entry.seq, ev);
                    }
                }
            }
        }
        for ev in {
            let inner = self.inner();
            inner
                .ring
                .iter()
                .filter(|e| e.id.is_some_and(|id| id > after) && e.account_id == scope.as_deref().unwrap_or(""))
                .cloned()
                .collect::<Vec<_>>()
        } {
            if let Some(id) = ev.id {
                merged.insert(id, ev);
            }
        }
        let mut out: Vec<StoredEvent> = merged.into_values().collect();
        if let Some(last_seq) = capped_at {
            log::warn!("sse replay truncated at {REPLAY_LIMIT} journal entries after seq {after}");
            out.push(StoredEvent {
                account_id: scope.unwrap_or_default(),
                id: None,
                name: "replay.truncated",
                data: serde_json::json!({
                    "after_seq": after,
                    "last_seq": last_seq,
                    "note": "replay exceeded the journal cap; page /api/v1/messages for older entries",
                }),
            });
        }
        out
    }
}

/// Journal entry → the `message.received` replay shape (same fields as the
/// live bus event).
#[allow(dead_code)] // task 3.4 events endpoint
fn journal_to_event(entry: &JournalEntry, account_id: &str) -> Option<StoredEvent> {
    let p = &entry.parsed;
    Some(StoredEvent {
        account_id: account_id.to_owned(),
        id: Some(entry.seq),
        name: "message.received",
        data: serde_json::json!({
            "seq": entry.seq,
            "ts": entry.ts,
            "from": p.from,
            "from_name": p.from_name,
            "msg_type": p.msg_type,
            "text": p.text,
            "account_id": account_id,
        }),
    })
}

/// Map a bus event onto the §Canonical API SSE list. `EchoConfirmed` is
/// internal (no §API event) and returns None. Only `message.received`
/// carries the journal seq as its id; every other event is live-only
/// (id: None — no `id:` line, never replayed).
fn bus_to_event(ev: &Event, account_id: &str) -> Option<StoredEvent> {
    let idless = |name: &'static str, data: serde_json::Value| {
        Some(StoredEvent {
            account_id: account_id.to_owned(),
            id: None,
            name,
            data,
        })
    };
    match ev {
        Event::MessageReceived {
            seq,
            from,
            from_name,
            text,
            msg_type,
        } => Some(StoredEvent {
            account_id: account_id.to_owned(),
            id: Some(*seq),
            name: "message.received",
            data: serde_json::json!({
                "seq": seq,
                "from": from,
                "from_name": from_name,
                "msg_type": msg_type,
                "text": text,
                "account_id": account_id,
            }),
        }),
        Event::MessageSent { to, message_id } => idless(
            "message.sent",
            serde_json::json!({
                "to": to,
                "message_id": message_id,
            }),
        ),
        Event::EchoConfirmed { .. } => None,
        Event::DeliveryBuffered { to, entry_id } => idless(
            "delivery.buffered",
            serde_json::json!({
                "to": to,
                "entry_id": entry_id,
            }),
        ),
        Event::DeliveryFlushed { to, count } => idless(
            "delivery.flushed",
            serde_json::json!({
                "to": to,
                "count": count,
            }),
        ),
        Event::DeliverySwept { count } => idless(
            "delivery.swept",
            serde_json::json!({
                "count": count,
            }),
        ),
        Event::SessionExpired => idless(
            "session.expired",
            serde_json::json!({"account_id": account_id}),
        ),
        Event::Login => idless("login", serde_json::json!({"account_id": account_id})),
        Event::Logout => idless("logout", serde_json::json!({"account_id": account_id})),
    }
}

/// Per-engine pump: bus events → hub. Ends when the poll loop's watch fires
/// (logout / shutdown) or the bus closes (engine dropped). The caller
/// subscribes BEFORE spawning so no event emitted around install time is
/// missed (the receiver buffers until this task first polls).
pub(crate) async fn pump(
    engine: Arc<Engine>,
    hub: Hub,
    mut rx: broadcast::Receiver<Event>,
    mut stop: watch::Receiver<bool>,
) {
    loop {
        let ev = tokio::select! {
            changed = stop.changed() => {
                if changed.is_err() || *stop.borrow_and_update() {
                    break;
                }
                continue;
            }
            ev = rx.recv() => match ev {
                Ok(ev) => ev,
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    log::warn!("sse pump lagged, {n} events dropped from the live stream");
                    continue;
                }
                Err(broadcast::error::RecvError::Closed) => break,
            },
        };
        if let Some(stored) = bus_to_event(&ev, &engine.account_id) {
            hub.publish(stored);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::testutil::test_message;

    fn temp_journal_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "wb-sse-{}-{}",
            tag,
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).expect("mkdir");
        dir
    }

    fn journal_with_entries(tag: &str, count: u64) -> (std::path::PathBuf, Arc<Journal>) {
        let dir = temp_journal_dir(tag);
        let journal = Arc::new(Journal::open(&dir).expect("journal"));
        for i in 1..=count {
            let m = test_message("user-1", &format!("m{i}"), i);
            let raw = serde_json::to_value(&m).expect("serialize");
            journal.append(&m, &raw).expect("append").expect("fresh id");
        }
        (dir, journal)
    }

    #[test]
    fn journal_events_carry_seq_others_are_idless() {
        let hub = Hub::new();
        hub.publish(StoredEvent {
            account_id: "a".into(),
            id: None,
            name: "login",
            data: serde_json::json!({"a": 1}),
        });
        hub.publish(StoredEvent {
            account_id: "a".into(),
            id: Some(7),
            name: "message.received",
            data: serde_json::json!({"seq": 7}),
        });
        hub.publish(StoredEvent {
            account_id: "a".into(),
            id: None,
            name: "logout",
            data: serde_json::json!({}),
        });
        let ids: Vec<Option<u64>> = hub.inner().ring.iter().map(|e| e.id).collect();
        assert_eq!(ids, vec![None, Some(7), None], "id space = journal seqs only");
    }

    #[test]
    fn replay_merges_ring_and_journal_dedup_by_id() {
        let (dir, journal) = journal_with_entries("merge", 2);
        let hub = Hub::new();
        hub.set_journal("a", journal);
        // A ring duplicate of journal seq 1 plus a live-only login.
        hub.publish(StoredEvent {
            account_id: "a".into(),
            id: Some(1),
            name: "message.received",
            data: serde_json::json!({"seq": 1, "account_id": "a"}),
        });
        hub.publish(StoredEvent {
            account_id: "a".into(),
            id: None,
            name: "login",
            data: serde_json::json!({"n": 1}),
        });
        let replayed = hub.replay(0, None);
        assert_eq!(replayed.len(), 2, "ring dupe deduped, idless login not replayed");
        assert_eq!(replayed[0].id, Some(1));
        assert_eq!(replayed[1].id, Some(2));
        assert_eq!(replayed[0].data["account_id"], "a", "payload carries the account");
        // after=1 → only seq 2 replays.
        let after = hub.replay(1, None);
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].id, Some(2));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn replay_is_scoped_per_account() {
        // Two accounts, each with its own journal seq space starting at 1.
        let (dir_a, journal_a) = journal_with_entries("acct-a", 2);
        let (dir_b, journal_b) = journal_with_entries("acct-b", 3);
        let hub = Hub::new();
        hub.set_journal("acct-a", journal_a);
        hub.set_journal("acct-b", journal_b);
        hub.publish(StoredEvent {
            account_id: "acct-b".into(),
            id: Some(3),
            name: "message.received",
            data: serde_json::json!({"seq": 3}),
        });
        // Default (first installed) = acct-a: seqs 1-2 only.
        let default_replay = hub.replay(0, None);
        assert_eq!(
            default_replay.iter().map(|e| e.id).collect::<Vec<_>>(),
            vec![Some(1), Some(2)],
            "default replay = first installed account"
        );
        assert!(default_replay.iter().all(|e| e.account_id == "acct-a"));
        // Explicit account b: its own seq space, ring entry merged, no a bleed.
        let b_replay = hub.replay(0, Some("acct-b"));
        assert_eq!(
            b_replay.iter().map(|e| e.id).collect::<Vec<_>>(),
            vec![Some(1), Some(2), Some(3)],
            "b journal + b ring entry, deduped"
        );
        assert!(b_replay.iter().all(|e| e.account_id == "acct-b"));
        // Unknown account: empty (no cross-account leak, no panic).
        assert!(hub.replay(0, Some("nope")).is_empty());
        // Dropping the default moves the pointer to the other account.
        hub.drop_journal("acct-a");
        let now_default = hub.replay(0, None);
        assert!(now_default.iter().all(|e| e.account_id == "acct-b"));
        let _ = std::fs::remove_dir_all(dir_a);
        let _ = std::fs::remove_dir_all(dir_b);
    }

    #[test]
    fn replay_beyond_ring_cap_is_not_truncated() {
        // 600 journal entries: replay must deliver ALL of them (the old
        // 500-cap ring limit truncated silently).
        let (dir, journal) = journal_with_entries("cap", 600);
        let hub = Hub::new();
        hub.set_journal("a", journal);
        let replayed = hub.replay(0, None);
        assert_eq!(replayed.len(), 600, "no cap truncation at 600 entries");
        let ids: Vec<u64> = replayed.iter().filter_map(|e| e.id).collect();
        assert_eq!(ids.len(), 600);
        assert!(ids.windows(2).all(|w| w[0] + 1 == w[1]), "dense seqs: {ids:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn replay_emits_truncation_marker_at_cap() {
        let (dir, journal) = journal_with_entries("trunc", (REPLAY_LIMIT + 2) as u64);
        let hub = Hub::new();
        hub.set_journal("a", journal);
        let replayed = hub.replay(0, None);
        assert_eq!(replayed.len(), REPLAY_LIMIT + 1, "capped read + one marker");
        let last = replayed.last().expect("non-empty");
        assert_eq!(last.name, "replay.truncated");
        assert_eq!(last.id, None, "marker is live-only (no id line)");
        assert_eq!(last.data["last_seq"], REPLAY_LIMIT as u64);
        // Everything before the marker is intact journal data.
        assert_eq!(replayed[REPLAY_LIMIT - 1].id, Some(REPLAY_LIMIT as u64));
        let _ = std::fs::remove_dir_all(dir);
    }
}
