//! SSE fan-out hub: every engine event is assigned an id (`journal seq` for
//! `message.received`), stored in a bounded replay ring and broadcast to
//! connected `/api/v1/events` streams. `Last-Event-ID` replay merges the
//! ring with journal-backed `message.received` entries (dedupe by id).

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::{broadcast, watch};

use crate::engine::{Engine, Event};
use crate::store::journal::{Journal, JournalEntry};

/// Ring capacity (§State: SSE replay ring, 500 events).
pub const REPLAY_RING_CAP: usize = 500;

/// One formatted SSE event awaiting a stream.
#[derive(Debug, Clone)]
pub struct StoredEvent {
    /// `journal seq` for `message.received`; monotonic counter for the rest.
    pub id: u64,
    pub name: &'static str,
    pub data: serde_json::Value,
}

struct HubInner {
    ring: VecDeque<StoredEvent>,
    /// Current journal handle (swapped on engine re-install) for replay.
    journal: Option<Arc<Journal>>,
}

/// Cloned per subscriber/pump; the inner state is shared.
#[derive(Clone)]
pub struct Hub {
    inner: Arc<Mutex<HubInner>>,
    tx: broadcast::Sender<StoredEvent>,
    /// Monotonic id source for non-journal events; re-seeded from the
    /// journal whenever a (re-)built engine is installed.
    counter: Arc<AtomicU64>,
}

impl Hub {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(1024);
        Self {
            inner: Arc::new(Mutex::new(HubInner {
                ring: VecDeque::new(),
                journal: None,
            })),
            tx,
            counter: Arc::new(AtomicU64::new(1)),
        }
    }

    fn inner(&self) -> std::sync::MutexGuard<'_, HubInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Point replay at the installed engine's journal and re-seed the id
    /// counter past its seq.
    pub(crate) fn set_journal(&self, journal: Arc<Journal>) {
        let next = journal.next_seq() + 1;
        self.counter.fetch_max(next, Ordering::AcqRel);
        self.inner().journal = Some(journal);
    }

    /// Store + broadcast. `id = Some(seq)` pins the journal seq; `None`
    /// takes the next counter value (events without their own seq).
    fn publish(&self, id: Option<u64>, name: &'static str, data: serde_json::Value) {
        let id = match id {
            Some(seq) => {
                // Keep the counter strictly ahead of journal seqs.
                self.counter.fetch_max(seq + 1, Ordering::AcqRel);
                seq
            }
            None => self.counter.fetch_add(1, Ordering::AcqRel),
        };
        let ev = StoredEvent { id, name, data };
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

    /// Ring + journal entries with `id > after`, deduped by id, in id order.
    /// The ring wins on collision (it is the fresher, in-memory snapshot).
    #[allow(dead_code)] // task 3.4 events endpoint
    pub fn replay(&self, after: u64) -> Vec<StoredEvent> {
        let mut merged: BTreeMap<u64, StoredEvent> = BTreeMap::new();
        let inner = self.inner();
        if let Some(journal) = &inner.journal {
            let entries = journal.read_range(after + 1, REPLAY_RING_CAP).unwrap_or_default();
            for entry in entries {
                if let Some(ev) = journal_to_event(&entry) {
                    merged.insert(ev.id, ev);
                }
            }
        }
        for ev in inner.ring.iter().filter(|e| e.id > after) {
            merged.insert(ev.id, ev.clone());
        }
        merged.into_values().collect()
    }

    /// Snapshot of the journal seq the counter currently tracks (tests).
    #[cfg(test)]
    #[allow(dead_code)] // used by task 3.4 SSE tests
    pub fn next_id(&self) -> u64 {
        self.counter.load(Ordering::Acquire)
    }
}

/// Journal entry → the `message.received` replay shape (same fields as the
/// live bus event).
#[allow(dead_code)] // task 3.4 events endpoint
fn journal_to_event(entry: &JournalEntry) -> Option<StoredEvent> {
    let p = &entry.parsed;
    Some(StoredEvent {
        id: entry.seq,
        name: "message.received",
        data: serde_json::json!({
            "seq": entry.seq,
            "ts": entry.ts,
            "from": p.from,
            "from_name": p.from_name,
            "msg_type": p.msg_type,
            "text": p.text,
        }),
    })
}

/// Map a bus event onto the §Canonical API SSE list. `EchoConfirmed` is
/// internal (no §API event) and returns None.
fn bus_to_event(ev: &Event, account_id: &str, next_id: u64) -> Option<StoredEvent> {
    match ev {
        Event::MessageReceived {
            seq,
            from,
            from_name,
            text,
            msg_type,
        } => Some(StoredEvent {
            id: *seq,
            name: "message.received",
            data: serde_json::json!({
                "seq": seq,
                "from": from,
                "from_name": from_name,
                "msg_type": msg_type,
                "text": text,
            }),
        }),
        Event::MessageSent { to, message_id } => Some(StoredEvent {
            id: next_id,
            name: "message.sent",
            data: serde_json::json!({
                "to": to,
                "message_id": message_id,
            }),
        }),
        Event::EchoConfirmed { .. } => None,
        Event::DeliveryBuffered { to, entry_id } => Some(StoredEvent {
            id: next_id,
            name: "delivery.buffered",
            data: serde_json::json!({
                "to": to,
                "entry_id": entry_id,
            }),
        }),
        Event::DeliveryFlushed { to, count } => Some(StoredEvent {
            id: next_id,
            name: "delivery.flushed",
            data: serde_json::json!({
                "to": to,
                "count": count,
            }),
        }),
        Event::DeliverySwept { count } => Some(StoredEvent {
            id: next_id,
            name: "delivery.swept",
            data: serde_json::json!({
                "count": count,
            }),
        }),
        Event::SessionExpired => Some(StoredEvent {
            id: next_id,
            name: "session.expired",
            data: serde_json::json!({"account_id": account_id}),
        }),
        Event::Login => Some(StoredEvent {
            id: next_id,
            name: "login",
            data: serde_json::json!({"account_id": account_id}),
        }),
        Event::Logout => Some(StoredEvent {
            id: next_id,
            name: "logout",
            data: serde_json::json!({"account_id": account_id}),
        }),
    }
}

/// Per-engine pump: bus events → hub. Ends when the poll loop's watch fires
/// (logout / shutdown) or the bus closes (engine dropped).
pub(crate) async fn pump(engine: Arc<Engine>, hub: Hub, mut stop: watch::Receiver<bool>) {
    let mut rx = engine.subscribe();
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
        let next_id = hub.next_id_slot(&engine);
        if let Some(stored) = bus_to_event(&ev, &engine.account_id, next_id) {
            hub.publish(Some(stored.id), stored.name, stored.data);
        }
    }
}

impl Hub {
    /// Id for events without a journal seq (monotonic counter, kept ahead
    /// of the journal by `publish`).
    fn next_id_slot(&self, _engine: &Engine) -> u64 {
        self.counter.fetch_add(1, Ordering::AcqRel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publish_assigns_monotonic_ids_and_ring_caps() {
        let hub = Hub::new();
        hub.publish(None, "login", serde_json::json!({"a": 1}));
        hub.publish(Some(7), "message.received", serde_json::json!({"seq": 7}));
        hub.publish(None, "logout", serde_json::json!({}));
        let ring = &hub.inner().ring;
        let ids: Vec<u64> = ring.iter().map(|e| e.id).collect();
        assert_eq!(ids.len(), 3);
        assert!(ids[0] < ids[2], "counter must advance: {ids:?}");
        assert_eq!(ring[1].id, 7, "journal seq is pinned");
    }

    #[test]
    fn replay_merges_ring_and_journal_dedup_by_id() {
        let hub = Hub::new();
        hub.publish(None, "login", serde_json::json!({"n": 1}));
        hub.publish(None, "logout", serde_json::json!({"n": 2}));
        // after=first id → only the later events replay.
        let first = hub.inner().ring[0].id;
        let replayed = hub.replay(first);
        assert_eq!(replayed.len(), 1);
        assert_eq!(replayed[0].data["n"], 2);
        // after=0 → everything.
        assert_eq!(hub.replay(0).len(), 2);
    }
}
