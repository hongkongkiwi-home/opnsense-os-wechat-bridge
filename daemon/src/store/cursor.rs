//! cursor.json — the upstream getupdates poll cursor (§State). Persisted only
//! when it changes (empty long polls echo the same buf). fsync'd like the
//! session: losing it replay-reads journal overlaps, but staying fresh is
//! cheap.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use super::{atomic_write, read_optional, unix_now};

pub fn cursor_path(data_dir: &Path) -> PathBuf {
    data_dir.join("cursor.json")
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CursorState {
    pub get_updates_buf: String,
    pub updated_at: u64,
}

/// Cursor handle: in-memory current value + write-through persistence on
/// change. Shared between the poller (writer) and the engine/status (reader).
pub struct CursorStore {
    data_dir: PathBuf,
    current: Mutex<String>,
}

impl CursorStore {
    /// Load from `cursor.json`; a missing file means "cursor from scratch".
    /// A corrupt/truncated file is logged, archived as `cursor.json.bad` and
    /// ignored (default cursor) instead of silently falling back.
    pub fn load(data_dir: &Path) -> std::io::Result<Self> {
        let path = cursor_path(data_dir);
        let current = match read_optional(&path)? {
            Some(bytes) => match serde_json::from_slice::<CursorState>(&bytes) {
                Ok(s) => s.get_updates_buf,
                Err(e) => {
                    let bad = data_dir.join("cursor.json.bad");
                    log::warn!(
                        "corrupt cursor.json ({e}); archiving to {} and starting fresh",
                        bad.display()
                    );
                    // Best effort: keep the bad bytes for forensics.
                    let _ = std::fs::rename(&path, &bad);
                    String::new()
                }
            },
            None => String::new(),
        };
        Ok(Self {
            data_dir: data_dir.to_path_buf(),
            current: Mutex::new(current),
        })
    }

    pub fn get(&self) -> String {
        // Poison-recovering lock: a panicking holder must not wedge the
        // poller; the mutex data is always valid.
        self.current
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Last cursor persistence time (§status `last_poll_at`; the cursor is
    /// written through on every poll that changes the buf).
    #[allow(dead_code)] // task 3.2 status endpoint
    pub fn updated_at(&self) -> Option<u64> {
        let bytes = read_optional(&cursor_path(&self.data_dir)).ok()??;
        serde_json::from_slice::<CursorState>(&bytes)
            .ok()
            .map(|s| s.updated_at)
    }

    /// Persist `new_buf` only when it differs from the current cursor
    /// (§getupdates cursor rule). Returns true when it was persisted.
    pub fn update_if_changed(&self, new_buf: &str) -> std::io::Result<bool> {
        let mut current = self.current.lock().unwrap_or_else(|e| e.into_inner());
        if *current == new_buf {
            return Ok(false);
        }
        let state = CursorState {
            get_updates_buf: new_buf.to_string(),
            updated_at: unix_now(),
        };
        let bytes = serde_json::to_vec(&state)?;
        atomic_write(&cursor_path(&self.data_dir), &bytes, true)?;
        *current = new_buf.to_string();
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tempdir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "wxbr-cursor-{name}-{}-{}",
            std::process::id(),
            crate::net::headers::rand_u32()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn corrupt_cursor_file_is_archived_and_reset() {
        let dir = tempdir("corrupt");
        let path = cursor_path(&dir);
        std::fs::write(&path, b"{ truncated json").unwrap();
        let store = CursorStore::load(&dir).unwrap();
        assert_eq!(store.get(), "", "corrupt cursor defaults to empty");
        // The bad file is archived for forensics, the live path is clean.
        let bad = dir.join("cursor.json.bad");
        assert!(!path.exists(), "cursor.json replaced");
        assert_eq!(std::fs::read(&bad).unwrap(), b"{ truncated json");
        // A later persist works from scratch.
        assert!(store.update_if_changed("buf-ok").unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_file_reads_as_empty_cursor() {
        let dir = tempdir("missing");
        let store = CursorStore::load(&dir).unwrap();
        assert_eq!(store.get(), "");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn persists_only_on_change() {
        let dir = tempdir("change");
        let store = CursorStore::load(&dir).unwrap();
        // Empty echo of the initial empty cursor → no write.
        assert!(!store.update_if_changed("").unwrap());
        assert!(!cursor_path(&dir).exists());
        // A real cursor → persisted, file readable.
        assert!(store.update_if_changed("buf-2").unwrap());
        let state: CursorState =
            serde_json::from_slice(&std::fs::read(cursor_path(&dir)).unwrap()).unwrap();
        assert_eq!(state.get_updates_buf, "buf-2");
        assert!(state.updated_at > 0);
        // Same value again → no write.
        assert!(!store.update_if_changed("buf-2").unwrap());
        // And a reload sees it.
        let reloaded = CursorStore::load(&dir).unwrap();
        assert_eq!(reloaded.get(), "buf-2");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
