//! session.json — the login credential (§State). Treat as a password: 0600,
//! atomic writes, fsync on save (the one file whose loss breaks the session).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{atomic_write, read_optional};

/// Full path of the session file under a data dir.
pub fn session_path(data_dir: &Path) -> PathBuf {
    data_dir.join("session.json")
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
}
