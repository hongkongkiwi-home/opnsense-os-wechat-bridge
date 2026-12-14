//! session.json — the login credential (§State). Treat as a password: 0600,
//! atomic writes, fsync on save (the one file whose loss breaks the session).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{atomic_write, read_optional};

/// Full path of the session file under a data dir.
pub fn session_path(data_dir: &Path) -> PathBuf {
    data_dir.join("session.json")
}

/// Root of the per-account store namespaces (§Phase 7: every engine roots
/// its stores — journal, cursor, contacts, pending, quotes, media — at its
/// own `accounts/<account_id>/`).
pub fn accounts_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("accounts")
}

/// Filesystem-safe directory name for an account id: the ilink user id is
/// `[A-Za-z0-9_-]` + `@im.wechat`-style suffixes, so keep those verbatim and
/// fold anything else to `_` (defense against path surprises, not hostility).
pub fn sanitize_account_id(account_id: &str) -> String {
    account_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '@' | '.' | '_' | '-') { c } else { '_' })
        .collect()
}

/// Per-account store root.
pub fn account_dir(data_dir: &Path, account_id: &str) -> PathBuf {
    accounts_dir(data_dir).join(sanitize_account_id(account_id))
}

/// Full path of one account's session file.
pub fn session_path_for(data_dir: &Path, account_id: &str) -> PathBuf {
    account_dir(data_dir, account_id).join("session.json")
}

/// Persist one account's session (0600, atomic tmp+rename, fsync).
pub fn save_session_for(data_dir: &Path, session: &Session) -> std::io::Result<()> {
    let dir = account_dir(data_dir, &session.account_id);
    super::ensure_dir(&dir)?;
    let bytes = serde_json::to_vec_pretty(session)?;
    atomic_write(&session_path_for(data_dir, &session.account_id), &bytes, true)
}

/// Load one account's session; None when absent.
pub fn load_session_for(data_dir: &Path, account_id: &str) -> std::io::Result<Option<Session>> {
    match read_optional(&session_path_for(data_dir, account_id))? {
        Some(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        None => Ok(None),
    }
}

/// Delete one account's session file (logout without purging stores).
pub fn delete_session_for(data_dir: &Path, account_id: &str) -> std::io::Result<()> {
    match std::fs::remove_file(session_path_for(data_dir, account_id)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Account ids that have a persisted session, sorted. The id comes from the
/// session file itself (authoritative), not the directory name.
pub fn list_account_ids(data_dir: &Path) -> std::io::Result<Vec<String>> {
    let mut out = Vec::new();
    let root = accounts_dir(data_dir);
    let entries = match std::fs::read_dir(&root) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let entry = entry?;
        let path = entry.path().join("session.json");
        if let Some(bytes) = read_optional(&path)?
            && let Ok(session) = serde_json::from_slice::<Session>(&bytes)
        {
            out.push(session.account_id);
        }
    }
    out.sort();
    Ok(out)
}

/// One-time migration from the single-account layout: a legacy
/// `<data_dir>/session.json` moves under `accounts/<id>/session.json`.
/// Idempotent — a no-op when the legacy file is absent.
pub fn migrate_legacy_session(data_dir: &Path) -> std::io::Result<Option<Session>> {
    let Some(bytes) = read_optional(&session_path(data_dir))? else {
        return Ok(None);
    };
    let session: Session = serde_json::from_slice(&bytes)?;
    save_session_for(data_dir, &session)?;
    std::fs::remove_file(session_path(data_dir))?;
    Ok(Some(session))
}


/// The login credential persisted after a confirmed QR login.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Session {
    /// Stable account key (Phase 1 single-account: the ilink_user_id; Phase 7
    /// namespaces all stores under accounts/<account_id>/).
    pub account_id: String,
    pub ilink_user_id: String,
    pub ilink_bot_id: String,
    /// Bearer bot token for every authenticated iLink call.
    pub token: String,
    /// API base (switched by QR confirm `baseurl`).
    pub base_url: String,
    pub cdn_base_url: String,
    pub created_at: u64,
    pub last_refresh_at: u64,
    /// Updated by the poller; None until the first successful poll.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_poll_at: Option<u64>,
    /// bot_spam_ticket (openclaw bind-to-other-owner flow; Phase 8, unused).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spam_ticket: Option<String>,
}

/// Persist the session (0600, atomic tmp+rename, fsync).
pub fn save_session(data_dir: &Path, session: &Session) -> std::io::Result<()> {
    super::ensure_dir(data_dir)?;
    let bytes = serde_json::to_vec_pretty(session)?;
    atomic_write(&session_path(data_dir), &bytes, true)
}

/// Load the session; None when absent.
pub fn load_session(data_dir: &Path) -> std::io::Result<Option<Session>> {
    match read_optional(&session_path(data_dir))? {
        Some(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        None => Ok(None),
    }
}

/// Logout: delete the session file.
pub fn delete_session(data_dir: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(session_path(data_dir)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Best-effort re-read of the stored session with its exact file mode
/// (test helper; also handy for audits).
#[cfg(test)]
pub(crate) fn read_session_file_mode(path: &Path) -> std::io::Result<(Vec<u8>, u32)> {
    use std::io::Read as _;
    use std::os::unix::fs::PermissionsExt;
    let mut f = std::fs::File::open(path)?;
    let mut bytes = Vec::new();
    f.read_to_end(&mut bytes)?;
    let mode = f.metadata()?.permissions().mode() & 0o777;
    Ok((bytes, mode))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tempdir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "wxbr-session-{name}-{}-{}",
            std::process::id(),
            crate::net::headers::rand_u32()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample() -> Session {
        Session {
            account_id: "user-10001".into(),
            ilink_user_id: "user-10001".into(),
            ilink_bot_id: "bot-10001".into(),
            token: "tok".into(),
            base_url: "https://ilinkai.weixin.qq.com".into(),
            cdn_base_url: "https://novac2c.cdn.weixin.qq.com/c2c".into(),
            created_at: 1765700000,
            last_refresh_at: 1765700000,
            last_poll_at: None,
            spam_ticket: None,
        }
    }

    #[test]
    fn save_load_delete_round_trip() {
        let dir = tempdir("roundtrip");
        assert!(load_session(&dir).unwrap().is_none());
        save_session(&dir, &sample()).unwrap();
        let loaded = load_session(&dir).unwrap().unwrap();
        assert_eq!(loaded, sample());
        delete_session(&dir).unwrap();
        assert!(load_session(&dir).unwrap().is_none());
        // Deleting again is fine (logout is idempotent).
        delete_session(&dir).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn saved_file_is_private_0600() {
        let dir = tempdir("mode");
        save_session(&dir, &sample()).unwrap();
        let (_, mode) = read_session_file_mode(&session_path(&dir)).unwrap();
        assert_eq!(mode, 0o600);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn per_account_round_trip_is_namespaced() {
        let dir = tempdir("per-account");
        let mut b = sample();
        b.account_id = "o9cq808T5ClC-MwTCqM943ZHxZX8@im.wechat".into();
        b.ilink_user_id = b.account_id.clone();
        save_session_for(&dir, &b).unwrap();
        // Rooted under accounts/<sanitized id>/, not the data dir itself.
        assert!(session_path_for(&dir, &b.account_id).exists());
        assert!(!session_path(&dir).exists());
        let (_, mode) =
            read_session_file_mode(&session_path_for(&dir, &b.account_id)).unwrap();
        assert_eq!(mode, 0o600, "account sessions are secrets too");
        let mut c = sample();
        c.account_id = "user-20002".into();
        c.ilink_user_id = c.account_id.clone();
        save_session_for(&dir, &c).unwrap();
        assert_eq!(
            list_account_ids(&dir).unwrap(),
            vec![b.account_id.clone(), c.account_id.clone()],
            "sorted, ids from the session files"
        );
        assert_eq!(load_session_for(&dir, &b.account_id).unwrap().unwrap(), b);
        delete_session_for(&dir, &b.account_id).unwrap();
        assert!(load_session_for(&dir, &b.account_id).unwrap().is_none());
        assert_eq!(list_account_ids(&dir).unwrap(), vec![c.account_id.clone()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn migrate_moves_legacy_session_under_accounts() {
        let dir = tempdir("migrate");
        let s = sample();
        save_session(&dir, &s).unwrap();
        assert!(session_path(&dir).exists());
        migrate_legacy_session(&dir).unwrap().unwrap();
        // Legacy file gone; the account copy is in place and identical.
        assert!(!session_path(&dir).exists());
        assert_eq!(load_session_for(&dir, &s.account_id).unwrap().unwrap(), s);
        assert_eq!(list_account_ids(&dir).unwrap(), vec![s.account_id.clone()]);
        // Idempotent: second run is a no-op.
        assert!(migrate_legacy_session(&dir).unwrap().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sanitize_folds_path_surprises() {
        assert_eq!(
            sanitize_account_id("a/b\\c:d*e"),
            "a_b_c_d_e",
            "separators fold to _"
        );
        assert_eq!(
            sanitize_account_id("o9cq808T5-MwTC@im.wechat"),
            "o9cq808T5-MwTC@im.wechat",
            "ilink-shaped ids pass through"
        );
    }
}
