//! Quote resolution cache (muse ilink.py:87-89,1064-1148; openclaw
//! quote-store.ts:103-106): inbound `ref_msg` carries only ids +
//! `partial_text` — the original text must come from a local cache of
//! previously seen messages. `quotes.json` maps message id → text/media
//! path plus an `svr_id → message id` index (openclaw shape). Bounded
//! (2000 entries) with a 30-day TTL swept on append (muse parity).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{atomic_write, read_optional};

/// Entry cap (flash-friendly; muse keeps 30 days, we bound both).
const CAP: usize = 2000;
const TTL_SECS: u64 = 30 * 24 * 3600;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct QuoteEntry {
    text: Option<String>,
    media_path: Option<String>,
    at: u64,
}

#[derive(Debug, Serialize, Deserialize, Default)]
struct QuoteState {
    /// message_id (as string — JSON-safe u64) → cached content.
    #[serde(default)]
    by_id: HashMap<String, QuoteEntry>,
    /// svr_id → message_id (openclaw quote-store's svr map).
    #[serde(default)]
    svr: HashMap<String, String>,
}

pub struct QuoteStore {
    path: PathBuf,
    state: QuoteState,
}

fn quotes_path(data_dir: &Path) -> PathBuf {
    data_dir.join("quotes.json")
}

impl QuoteStore {
    /// Load `quotes.json`; missing or corrupt → empty store (corrupt bytes
    /// archived as `.bad` for forensics, the cursor.rs pattern).
    pub fn load(data_dir: &Path) -> std::io::Result<Self> {
        let path = quotes_path(data_dir);
        let state = match read_optional(&path)? {
            Some(bytes) => match serde_json::from_slice::<QuoteState>(&bytes) {
                Ok(s) => s,
                Err(e) => {
                    let bad = data_dir.join("quotes.json.bad");
                    log::warn!("corrupt quotes.json ({e}); archiving and starting fresh");
                    let _ = std::fs::rename(&path, &bad);
                    QuoteState::default()
                }
            },
            None => QuoteState::default(),
        };
        Ok(Self { path, state })
    }

    /// Record one inbound message's quotable content. Sweeps expired
    /// entries and evicts oldest past the cap on each append.
    pub fn record(
        &mut self,
        msg_id: u64,
        svr_id: Option<&str>,
        text: Option<&str>,
        media_path: Option<&str>,
        now: u64,
    ) {
        self.sweep(now);
        if text.is_none() && media_path.is_none() {
            return;
        }
        let id = msg_id.to_string();
        if let Some(svr) = svr_id.filter(|s| !s.is_empty()) {
            self.state.svr.insert(svr.to_string(), id.clone());
        }
        self.state.by_id.insert(
            id,
            QuoteEntry {
                text: text.map(str::to_string),
                media_path: media_path.map(str::to_string),
                at: now,
            },
        );
        while self.state.by_id.len() > CAP {
            // Evict the oldest by `at` (linear scan is fine at this size).
            let oldest = self
                .state
                .by_id
                .iter()
                .min_by_key(|(_, e)| e.at)
                .map(|(k, _)| k.clone());
            match oldest {
                Some(k) => {
                    self.state.by_id.remove(&k);
                    self.state.svr.retain(|_, v| v != &k);
                }
                None => break,
            }
        }
        self.persist();
    }

    /// Resolve a quoted reference to display text: exact id match first,
    /// then the svr_id index. `None` = cache miss (callers degrade to
    /// ref_msg's own fields).
    pub fn lookup(&self, svr_id: Option<&str>, msg_id: Option<&str>) -> Option<String> {
        let by_key = |k: &str| {
            self.state
                .by_id
                .get(k)
                .and_then(|e| e.text.clone().or_else(|| e.media_path.clone()))
        };
        if let Some(hit) = msg_id
            .filter(|s| !s.is_empty())
            .and_then(by_key)
        {
            return Some(hit);
        }
        svr_id
            .filter(|s| !s.is_empty())
            .and_then(|s| self.state.svr.get(s).cloned())
            .and_then(|id| by_key(&id))
    }

    fn sweep(&mut self, now: u64) {
        self.state
            .by_id
            .retain(|_, e| now.saturating_sub(e.at) < TTL_SECS);
        let live = self.state.by_id.keys().cloned().collect::<Vec<_>>();
        self.state.svr.retain(|_, v| live.contains(v));
    }

    fn persist(&self) {
        match serde_json::to_vec(&self.state) {
            Ok(bytes) => {
                if let Err(e) = atomic_write(&self.path, &bytes, false) {
                    log::warn!("quotes.json persist failed: {e}");
                }
            }
            Err(e) => log::warn!("quotes.json serialize failed: {e}"),
        }
    }

    /// Resolve an inbound ref_msg to display text (hermes adapter.py:572-608
    /// shape ladder, cache first): cached text → inline message_item text →
    /// title → id marker.
    pub fn resolve_ref(
        &self,
        message_item_text: Option<&str>,
        title: Option<&str>,
        svr_id: Option<&str>,
    ) -> Option<String> {
        if let Some(hit) = self.lookup(svr_id, svr_id) {
            return Some(hit);
        }
        if let Some(t) = message_item_text.map(str::trim).filter(|t| !t.is_empty()) {
            return Some(t.to_string());
        }
        if let Some(t) = title.map(str::trim).filter(|t| !t.is_empty()) {
            return Some(t.to_string());
        }
        svr_id
            .filter(|s| !s.is_empty())
            .map(|s| format!("[引用: msg {s}]"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "wxbr-quotes-{name}-{}-{}",
            std::process::id(),
            crate::net::headers::rand_u32()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn record_lookup_roundtrip_and_svr_index() {
        let d = dir("roundtrip");
        let mut s = QuoteStore::load(&d).unwrap();
        s.record(1001, Some("svr-9"), Some("original text"), None, 1000);
        assert_eq!(s.lookup(None, Some("1001")).as_deref(), Some("original text"));
        assert_eq!(s.lookup(Some("svr-9"), None).as_deref(), Some("original text"));
        assert_eq!(s.lookup(Some("ghost"), None), None);
        // Persists across reload.
        let s2 = QuoteStore::load(&d).unwrap();
        assert_eq!(s2.lookup(Some("svr-9"), None).as_deref(), Some("original text"));
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn ttl_sweep_and_cap_eviction() {
        let d = dir("ttl-cap");
        let mut s = QuoteStore::load(&d).unwrap();
        s.record(1, Some("s1"), Some("old"), None, 0);
        // Past the TTL: a new record sweeps the old one away.
        s.record(2, Some("s2"), Some("new"), None, TTL_SECS + 10);
        assert_eq!(s.lookup(None, Some("1")), None);
        assert_eq!(s.lookup(Some("s1"), None), None);
        assert_eq!(s.lookup(None, Some("2")).as_deref(), Some("new"));
        // Cap: 2100 entries evict down to 2000, newest kept.
        for i in 0..2100u64 {
            s.record(10_000 + i, None, Some(&format!("t{i}")), None, 1);
        }
        assert!(s.state.by_id.len() <= CAP + 1);
        assert!(s.lookup(None, Some("12099")).is_some(), "newest kept");
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn resolve_ref_shape_ladder() {
        let d = dir("ladder");
        let mut s = QuoteStore::load(&d).unwrap();
        s.record(55, Some("svr-55"), Some("cached original"), None, 1);
        // Cache hit wins.
        assert_eq!(
            s.resolve_ref(Some("inline"), Some("title"), Some("svr-55")).as_deref(),
            Some("cached original")
        );
        // Inline message_item text next.
        assert_eq!(
            s.resolve_ref(Some("inline text"), Some("title"), Some("svr-x")).as_deref(),
            Some("inline text")
        );
        // Title-only shape.
        assert_eq!(
            s.resolve_ref(None, Some("title only"), None).as_deref(),
            Some("title only")
        );
        // Id-only shape → marker.
        assert_eq!(
            s.resolve_ref(None, None, Some("svr-z")).as_deref(),
            Some("[引用: msg svr-z]")
        );
        // Nothing at all → None.
        assert_eq!(s.resolve_ref(None, None, None), None);
        std::fs::remove_dir_all(&d).ok();
    }
}
