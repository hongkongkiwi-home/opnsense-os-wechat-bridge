//! pending.jsonl — buffered outbound messages (§State): `{id, to, kind,
//! payload, source, state: pending|pulled|uncertain|discarded,
//! blocked_reason, created_at, updated_at}`. Small: rewritten whole-file on
//! change (atomic tmp+rename, one JSON object per line).

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use super::{atomic_write, jsonl_values, read_optional, unix_now};

pub fn pending_path(data_dir: &Path) -> PathBuf {
    data_dir.join("pending.jsonl")
}

/// Lifecycle of a buffered outbound message (§State). `Failed` hard sends
/// are surfaced as Discarded + `blocked_reason=send_error`; the delivery
/// stage map (in-memory) carries the `failed` stage for /api/v1/delivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PendingState {
    #[default]
    Pending,
    Pulled,
    Uncertain,
    Discarded,
}

/// Why a message is buffered / was not delivered (§Delivery protection).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockedReason {
    /// The ~10-consecutive-send upstream limit (§State spelling quota_10).
    #[serde(rename = "quota_10")]
    Quota10,
    /// Upstream -2 (context/session hard failure) — kept ordered.
    ApiLimit,
    /// Local mute policy.
    Muted,
    /// Hard upstream failure other than the rate limit.
    SendError,
}

/// One buffered outbound message. `payload` is the send parameters as a
/// JSON object ({"text": …} today; media kinds land with the send API).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PendingEntry {
    pub id: String,
    pub to: String,
    /// "text" | "image" | "video" | "file" (voice is dropped upstream).
    pub kind: String,
    pub payload: serde_json::Value,
    /// Who buffered it: "api", "flush", "compat", …
    pub source: String,
    pub state: PendingState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_reason: Option<BlockedReason>,
    pub created_at: u64,
    pub updated_at: u64,
    /// Caller idempotency key, preserved for /api/v1/delivery lookups.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// sha256 fingerprint (user_id\0text\0source) for idempotency rebuilds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
    /// Time-sensitive content expires faster (24 h vs the 72 h default).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub time_sensitive: bool,
}

impl PendingEntry {
    pub fn new(to: &str, kind: &str, payload: serde_json::Value, source: &str) -> Self {
        let now = unix_now();
        Self {
            id: format!("pnd-{}", uuid::Uuid::new_v4()),
            to: to.to_string(),
            kind: kind.to_string(),
            payload,
            source: source.to_string(),
            state: PendingState::Pending,
            blocked_reason: None,
            created_at: now,
            updated_at: now,
            request_id: None,
            fingerprint: None,
            time_sensitive: false,
        }
    }

    /// Media kinds flush with the long media TTL (168 h).
    pub fn is_media(&self) -> bool {
        matches!(self.kind.as_str(), "image" | "video" | "file")
    }
}

/// In-memory pending queue with whole-file persistence on change.
pub struct PendingStore {
    data_dir: PathBuf,
    inner: Mutex<Vec<PendingEntry>>,
}

impl PendingStore {
    /// Load pending.jsonl; corrupt lines are skipped (never fatal).
    pub fn load(data_dir: &Path) -> std::io::Result<Self> {
        let entries = match read_optional(&pending_path(data_dir))? {
            Some(bytes) => jsonl_values(&bytes)
                .into_iter()
                .filter_map(|v| serde_json::from_value::<PendingEntry>(v).ok())
                .collect(),
            None => Vec::new(),
        };
        Ok(Self {
            data_dir: data_dir.to_path_buf(),
            inner: Mutex::new(entries),
        })
    }

    fn persist(&self, entries: &[PendingEntry]) -> std::io::Result<()> {
        let mut buf = Vec::new();
        for e in entries {
            serde_json::to_writer(&mut buf, e)?;
            buf.push(b'\n');
        }
        // No fsync: buffered messages are best-effort by design (TTL).
        atomic_write(&pending_path(&self.data_dir), &buf, false)
    }

    /// Append one entry (oldest-first order = insertion order).
    pub fn add(&self, mut entry: PendingEntry) -> std::io::Result<PendingEntry> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        entry.created_at = unix_now();
        entry.updated_at = entry.created_at;
        inner.push(entry.clone());
        self.persist(&inner)?;
        Ok(entry)
    }

    pub fn get(&self, id: &str) -> Option<PendingEntry> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|e| e.id == id)
            .cloned()
    }

    /// Mutate one entry; persists only when the closure reports a change.
    pub fn update(
        &self,
        id: &str,
        f: impl FnOnce(&mut PendingEntry) -> bool,
    ) -> std::io::Result<Option<PendingEntry>> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut changed = false;
        let snapshot = inner.iter_mut().find(|e| e.id == id).map(|e| {
            changed = f(e);
            if changed {
                e.updated_at = unix_now();
            }
            e.clone()
        });
        if changed {
            self.persist(&inner)?;
        }
        Ok(snapshot)
    }

    /// Filtered snapshot, oldest first (queue order).
    pub fn list(&self, f: impl Fn(&PendingEntry) -> bool) -> Vec<PendingEntry> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|e| f(e))
            .cloned()
            .collect()
    }

    /// Buffered (never sent) entries for one contact, oldest first.
    pub fn pending_for(&self, user_id: &str) -> Vec<PendingEntry> {
        self.list(|e| e.to == user_id && e.state == PendingState::Pending)
    }

    /// Remove every entry for which `keep` returns false (housekeeping:
    /// the TTL sweeper prunes long-dead terminal-state entries). Returns
    /// how many were removed; persists only on actual removal.
    pub fn prune(&self, keep: impl Fn(&PendingEntry) -> bool) -> std::io::Result<usize> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let before = inner.len();
        inner.retain(|e| keep(e));
        let removed = before - inner.len();
        if removed > 0 {
            self.persist(&inner)?;
        }
        Ok(removed)
    }

    pub fn total(&self) -> usize {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tempdir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "wxbr-pending-{name}-{}-{}",
            std::process::id(),
            crate::net::headers::rand_u32()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn entry(to: &str, text: &str) -> PendingEntry {
        let mut e = PendingEntry::new(to, "text", serde_json::json!({"text": text}), "api");
        e.blocked_reason = Some(BlockedReason::Quota10);
        e
    }

    #[test]
    fn add_list_keeps_oldest_first_order() {
        let dir = tempdir("order");
        let s = PendingStore::load(&dir).unwrap();
        s.add(entry("u", "first")).unwrap();
        s.add(entry("u", "second")).unwrap();
        s.add(entry("other", "third")).unwrap();
        let q = s.pending_for("u");
        assert_eq!(q.len(), 2);
        assert_eq!(q[0].payload["text"], "first");
        assert_eq!(q[1].payload["text"], "second");
        assert_eq!(s.total(), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn update_marks_state_and_persists() {
        let dir = tempdir("update");
        let s = PendingStore::load(&dir).unwrap();
        let e = s.add(entry("u", "m")).unwrap();
        s.update(&e.id, |p| {
            p.state = PendingState::Pulled;
            true
        })
        .unwrap();
        let got = s.get(&e.id).unwrap();
        assert_eq!(got.state, PendingState::Pulled);
        assert!(got.updated_at >= got.created_at);
        // Reload sees the change (whole-file rewrite works).
        let reloaded = PendingStore::load(&dir).unwrap();
        assert_eq!(reloaded.get(&e.id).unwrap().state, PendingState::Pulled);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_lines_are_skipped_on_load() {
        let dir = tempdir("corrupt");
        let s = PendingStore::load(&dir).unwrap();
        let e = s.add(entry("u", "good")).unwrap();
        {
            let mut f = std::fs::OpenOptions::new()
                .append(true)
                .open(pending_path(&dir))
                .unwrap();
            use std::io::Write as _;
            f.write_all(b"{ torn line\n").unwrap();
        }
        let reloaded = PendingStore::load(&dir).unwrap();
        assert_eq!(reloaded.total(), 1);
        assert_eq!(reloaded.get(&e.id).unwrap().payload["text"], "good");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn serde_shape_matches_plan_state_table() {
        // §State pending.jsonl field names + the state/reason spellings.
        let e = entry("u@im.wechat", "hi");
        let v = serde_json::to_value(&e).unwrap();
        for key in ["id", "to", "kind", "payload", "source", "state", "blocked_reason", "created_at", "updated_at"] {
            assert!(v.get(key).is_some(), "missing §State field {key}");
        }
        assert_eq!(v["state"], "pending");
        assert_eq!(v["blocked_reason"], "quota_10");
        let parsed: PendingEntry = serde_json::from_value(v).unwrap();
        assert_eq!(parsed, e);
    }
}
