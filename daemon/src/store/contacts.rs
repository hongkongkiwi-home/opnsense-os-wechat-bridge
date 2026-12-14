//! contacts.json — contacts learned ONLY from inbound messages (§State:
//! iLink has no contact enumeration). The map also carries the per-contact
//! delivery state the engine mirrors (§Delivery protection).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use super::{atomic_write, load_or_init, unix_now};

pub fn contacts_path(data_dir: &Path) -> PathBuf {
    data_dir.join("contacts.json")
}

/// How long a learned context_token stays fresh for proactive sends.
pub const CONTEXT_TOKEN_FRESH_SECS: u64 = 24 * 3600;

/// Per-contact outbound state (§Delivery protection), persisted so a
/// restart cannot forget an active reply limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryStatus {
    /// Under the limit, sends go out directly.
    #[default]
    Normal,
    /// The 10th consecutive send carried the reply-limit warning footer.
    Warned,
    /// Further sends are buffered (quota_10 / api_limit) until a reply.
    Buffering,
}

/// One contact. Every field is learned from inbound traffic or the local
/// delivery engine — never from an upstream enumeration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Contact {
    pub name: String,
    /// User-assigned alias, when an inbound message carries one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remark: Option<String>,
    /// Last context_token seen on an inbound message; echoed outbound so
    /// proactive sends inherit the conversation (absent until one arrives).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_context_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_token_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_inbound_at: Option<u64>,
    /// Consecutive outbound sends since the last inbound (the upstream
    /// ~10-message limit); reset on every inbound.
    pub consecutive_sends: u32,
    pub delivery_status: DeliveryStatus,
    /// Mute expiry (local policy hook; cleared on inbound).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub muted_until: Option<u64>,
    /// Buffered-batch session id (engine bookkeeping for /pull responses).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_session_id: Option<String>,
}

/// In-memory contact map with write-through persistence. Small (one entry
/// per user who ever messaged the bot), rewritten whole on change.
pub struct ContactStore {
    data_dir: PathBuf,
    inner: Mutex<BTreeMap<String, Contact>>,
}

impl ContactStore {
    /// Load contacts.json; missing or corrupt file starts empty (corrupt
    /// bytes are archived as contacts.json.bad by load_or_init).
    pub fn load(data_dir: &Path) -> std::io::Result<Self> {
        let map = load_or_init::<BTreeMap<String, Contact>>(&contacts_path(data_dir), &BTreeMap::new())?;
        Ok(Self {
            data_dir: data_dir.to_path_buf(),
            inner: Mutex::new(map),
        })
    }

    fn persist(&self, map: &BTreeMap<String, Contact>) -> std::io::Result<()> {
        // No fsync: contacts are re-learnable from the journal on replay.
        atomic_write(&contacts_path(&self.data_dir), &serde_json::to_vec_pretty(map)?, false)
    }

    /// Snapshot of one contact.
    pub fn get(&self, user_id: &str) -> Option<Contact> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(user_id)
            .cloned()
    }

    /// Snapshot of all contacts, sorted by user_id (stable for /api/v1/contacts).
    pub fn all(&self) -> Vec<(String, Contact)> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    pub fn count(&self) -> usize {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// Inbound rule (§State): upsert name/remark/context_token, stamp
    /// last_inbound_at, reset consecutive_sends and clear mute recovery.
    pub fn on_inbound(
        &self,
        user_id: &str,
        name: Option<&str>,
        remark: Option<&str>,
        context_token: Option<&str>,
    ) -> std::io::Result<()> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let entry = inner.entry(user_id.to_string()).or_default();
        if let Some(n) = name.filter(|n| !n.is_empty()) {
            entry.name = n.to_string();
        }
        if let Some(r) = remark.filter(|r| !r.is_empty()) {
            entry.remark = Some(r.to_string());
        }
        if let Some(tok) = context_token.filter(|t| !t.is_empty()) {
            entry.last_context_token = Some(tok.to_string());
            entry.context_token_at = Some(unix_now());
        }
        entry.last_inbound_at = Some(unix_now());
        entry.consecutive_sends = 0;
        entry.delivery_status = DeliveryStatus::Normal;
        entry.muted_until = None;
        let map = inner.clone();
        drop(inner);
        self.persist(&map)
    }

    /// Count one successful outbound send and set the resulting delivery
    /// status (Normal → Warned after the warning footer, → Buffering once
    /// sends start being buffered). Returns the new consecutive count.
    pub fn record_send(&self, user_id: &str, status: DeliveryStatus) -> std::io::Result<u32> {
        self.record_sends(user_id, status, 1)
    }

    /// Count `count` successful outbound sends in one go: one API call can
    /// carry several upstream messages (4000-char chunks), and the reply
    /// limit counts MESSAGES, not API calls. Returns the new count.
    pub fn record_sends(&self, user_id: &str, status: DeliveryStatus, count: u32) -> std::io::Result<u32> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let entry = inner.entry(user_id.to_string()).or_default();
        entry.consecutive_sends = entry.consecutive_sends.saturating_add(count);
        entry.delivery_status = status;
        let count = entry.consecutive_sends;
        let map = inner.clone();
        drop(inner);
        self.persist(&map)?;
        Ok(count)
    }

    pub fn set_delivery_status(&self, user_id: &str, status: DeliveryStatus) -> std::io::Result<()> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let entry = inner.entry(user_id.to_string()).or_default();
        entry.delivery_status = status;
        let map = inner.clone();
        drop(inner);
        self.persist(&map)
    }

    pub fn set_muted_until(&self, user_id: &str, until: Option<u64>) -> std::io::Result<()> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.entry(user_id.to_string()).or_default().muted_until = until;
        let map = inner.clone();
        drop(inner);
        self.persist(&map)
    }

    pub fn set_pending_session(&self, user_id: &str, id: Option<String>) -> std::io::Result<()> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.entry(user_id.to_string()).or_default().pending_session_id = id;
        let map = inner.clone();
        drop(inner);
        self.persist(&map)
    }

    /// Resolve a `to` query to a user_id (§Task 2.2 resolution order):
    /// exact id → id containment (`@im.wechat` ids pasted in part) →
    /// case-insensitive name/remark substring. Ambiguous containment or
    /// name matches do not guess — they produce the plan's exact error.
    pub fn find_to(&self, query: &str) -> Result<String, String> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let q = query.trim();
        if inner.contains_key(q) {
            return Ok(q.to_string());
        }
        // Id containment: stored ids carry the "@im.wechat" domain; a
        // consumer often pastes the bare id or a longer substring of it.
        let by_id: Vec<&String> = inner.keys().filter(|id| id.contains(q)).collect();
        if by_id.len() == 1 {
            return Ok(by_id[0].clone());
        }
        let lower = q.to_lowercase();
        let by_name: Vec<&String> = inner
            .iter()
            .filter(|(_, c)| {
                c.name.to_lowercase().contains(&lower)
                    || c.remark
                        .as_deref()
                        .map(|r| r.to_lowercase().contains(&lower))
                        .unwrap_or(false)
            })
            .map(|(id, _)| id)
            .collect();
        if by_name.len() == 1 {
            return Ok(by_name[0].clone());
        }
        Err(format!("contact not found: {q} (user must message the bot first)"))
    }

    /// True when a fresh context_token can carry a proactive (non-reply)
    /// send: context_token_at within the last 24 h (§Task 2.2).
    pub fn can_proactive(&self, user_id: &str) -> bool {
        self.can_proactive_at(user_id, unix_now())
    }

    pub fn can_proactive_at(&self, user_id: &str, now: u64) -> bool {
        match self.get(user_id) {
            Some(c) => matches!(c.context_token_at, Some(at) if at <= now && now - at < CONTEXT_TOKEN_FRESH_SECS),
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    fn tempdir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "wxbr-contacts-{name}-{}-{}",
            std::process::id(),
            crate::net::headers::rand_u32()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn store_with(dir: &Path) -> ContactStore {
        let s = ContactStore::load(dir).unwrap();
        s.on_inbound("user-10001@im.wechat", Some("Alice"), None, Some("ctx-alice")).unwrap();
        s.on_inbound("user-20002@im.wechat", Some("bob"), None, Some("ctx-bob")).unwrap();
        s
    }

    #[test]
    fn resolution_order_exact_id_beats_everything() {
        let dir = tempdir("order");
        let s = store_with(&dir);
        // Exact key wins even though the name "Alice" contains it? No name
        // contains it here; assert the exact hit directly.
        assert_eq!(s.find_to("user-10001@im.wechat").unwrap(), "user-10001@im.wechat");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolution_id_containment_before_name() {
        let dir = tempdir("containment");
        let s = store_with(&dir);
        // Partial id (no domain) resolves by containment, not by name.
        assert_eq!(
            s.find_to("user-10001").unwrap(),
            "user-10001@im.wechat",
            "id containment wins before name substring"
        );
        // Query with the domain but slightly trimmed still contains-matches.
        assert_eq!(s.find_to("10001@im.wechat").unwrap(), "user-10001@im.wechat");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolution_name_substring_case_insensitive() {
        let dir = tempdir("name");
        let s = store_with(&dir);
        assert_eq!(s.find_to("ALIC").unwrap(), "user-10001@im.wechat");
        assert_eq!(s.find_to("Bob").unwrap(), "user-20002@im.wechat");
        // Remark participates in name matching.
        s.on_inbound("user-30003@im.wechat", Some("Carol"), Some("the boss"), None).unwrap();
        assert_eq!(s.find_to("BOSS").unwrap(), "user-30003@im.wechat");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolution_errors_are_exact_and_ambiguous_is_not_found() {
        let dir = tempdir("errors");
        let s = store_with(&dir);
        let err = s.find_to("nobody-here").unwrap_err();
        assert_eq!(err, "contact not found: nobody-here (user must message the bot first)");
        // Two ids contain "user-": ambiguous → exact not-found error.
        let err = s.find_to("user-").unwrap_err();
        assert_eq!(err, "contact not found: user- (user must message the bot first)");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn on_inbound_upserts_and_resets_delivery_state() {
        let dir = tempdir("upsert");
        let s = store_with(&dir);
        // Drive the contact to a buffered, muted state.
        s.record_send("user-10001@im.wechat", DeliveryStatus::Warned).unwrap();
        s.record_send("user-10001@im.wechat", DeliveryStatus::Buffering).unwrap();
        s.record_send("user-10001@im.wechat", DeliveryStatus::Buffering).unwrap();
        s.set_muted_until("user-10001@im.wechat", Some(unix_now() + 3600)).unwrap();
        assert_eq!(s.get("user-10001@im.wechat").unwrap().consecutive_sends, 3);
        // A reply resets everything the plan says it resets.
        s.on_inbound("user-10001@im.wechat", Some("Alice Cooper"), None, Some("ctx-new")).unwrap();
        let c = s.get("user-10001@im.wechat").unwrap();
        assert_eq!(c.name, "Alice Cooper", "name refreshed on inbound");
        assert_eq!(c.consecutive_sends, 0, "counter reset");
        assert_eq!(c.delivery_status, DeliveryStatus::Normal);
        assert_eq!(c.muted_until, None, "mute cleared");
        assert_eq!(c.last_context_token.as_deref(), Some("ctx-new"));
        assert_eq!(c.remark, None);
        assert!(s.can_proactive("user-10001@im.wechat"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn context_token_freshness_window_is_24h() {
        let dir = tempdir("fresh");
        let s = ContactStore::load(&dir).unwrap();
        s.on_inbound("u@im.wechat", Some("X"), None, Some("tok")).unwrap();
        let at = s.get("u@im.wechat").unwrap().context_token_at.unwrap();
        assert!(s.can_proactive_at("u@im.wechat", at));
        assert!(s.can_proactive_at("u@im.wechat", at + CONTEXT_TOKEN_FRESH_SECS - 1));
        assert!(!s.can_proactive_at("u@im.wechat", at + CONTEXT_TOKEN_FRESH_SECS), "24h boundary expires");
        assert!(!s.can_proactive_at("u@im.wechat", at + CONTEXT_TOKEN_FRESH_SECS + 60));
        // Unknown contact and token-less contact are never proactive.
        assert!(!s.can_proactive("ghost@im.wechat"));
        s.on_inbound("b@im.wechat", Some("NoTok"), None, None).unwrap();
        assert!(!s.can_proactive("b@im.wechat"), "no token learned yet");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn contacts_persist_across_reload() {
        let dir = tempdir("persist");
        {
            let s = store_with(&dir);
            s.record_send("user-20002@im.wechat", DeliveryStatus::Buffering).unwrap();
        }
        let reloaded = ContactStore::load(&dir).unwrap();
        assert_eq!(reloaded.count(), 2);
        let bob = reloaded.get("user-20002@im.wechat").unwrap();
        assert_eq!(bob.name, "bob");
        assert_eq!(bob.consecutive_sends, 1);
        assert_eq!(bob.delivery_status, DeliveryStatus::Buffering);
        assert_eq!(bob.last_context_token.as_deref(), Some("ctx-bob"));
        // File is 0600.
        let mode = std::fs::metadata(contacts_path(&dir)).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
