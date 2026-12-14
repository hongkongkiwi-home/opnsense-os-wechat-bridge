//! Durable state under `data_dir` (§State): JSON files + JSONL journals, all
//! 0600, written via temp-file + rename(2). Expanded in Phase 2.

pub mod contacts;
pub mod cursor;
pub mod journal;
pub mod pending;
pub mod quotes;
pub mod session;

use std::fs::{OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde::{de::DeserializeOwned, Serialize};

/// Current unix time in seconds.
pub fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Atomic write (tmp file in the same directory + rename) with 0600
/// permissions. `fsync` is requested only for files whose loss on power
/// failure would break the session (session.json, cursor.json).
pub fn atomic_write(path: &Path, bytes: &[u8], fsync: bool) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let tmp: PathBuf = dir.join(format!(
        ".{}.tmp-{}-{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("file"),
        std::process::id(),
        crate::net::headers::rand_u32(),
    ));
    {
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(bytes)?;
        if fsync {
            f.sync_all()?;
        }
    }
    std::fs::rename(&tmp, path)
}

/// Best-effort directory permissions (0700) for the data dir.
pub fn ensure_dir(path: &Path) -> std::io::Result<()> {
    if !path.exists() {
        std::fs::create_dir_all(path)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perm = std::fs::metadata(path)?.permissions();
        perm.set_mode(0o700);
        let _ = std::fs::set_permissions(path, perm);
    }
    Ok(())
}

/// Read a file, returning None when it does not exist.
pub fn read_optional(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}


/// Append one value as a JSON line to a size-capped JSONL file (§State:
/// `inbound.jsonl` and friends). When the current file plus the new line
/// would exceed `max_bytes`, the file rotates to `<path>.1` (replacing any
/// previous `.1` — two-generation cap, journal ≤ 2 × max_bytes). Single
/// oversize lines are still appended (rotate first, then write). No fsync:
/// these journals are replay-safe by seq/dedupe, not by durability.
///
/// SAFETY (concurrency): there is deliberately NO internal mutex — the
/// metadata-check + rotate + append sequence is not atomic. The single
/// caller (`Journal::append`) must serialize appends per path (today:
/// the journal owns the only handle; callers that add a second writer to
/// the same path must add a lock here or interleave a rotation with an
/// append, corrupting the .1 generation). Readers (`read_range`) tolerate
/// a concurrent append: `jsonl_values` skips torn lines.
pub fn append_jsonl(path: &Path, value: &serde_json::Value, max_bytes: u64) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(value)?;
    line.push(b'\n');
    let cur = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    if cur > 0 && cur + line.len() as u64 > max_bytes {
        let rotated = rotated_path(path);
        // Replace any previous .1; a vanished current file is fine (nothing to rotate).
        match std::fs::rename(path, &rotated) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    let mut f = OpenOptions::new().create(true).append(true).mode(0o600).open(path)?;
    f.write_all(&line)
}

/// The `.1` rotation sibling of a JSONL path.
pub fn rotated_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file").to_string();
    name.push_str(".1");
    path.with_file_name(name)
}

/// Parse the JSON values from JSONL bytes, newest line last. Malformed or
/// empty lines (a crash-truncated tail) are skipped, so a torn final write
/// never poisons readers.
pub(crate) fn jsonl_values(bytes: &[u8]) -> Vec<serde_json::Value> {
    bytes
        .split(|&b| b == b'\n')
        .filter(|line| !line.is_empty())
        .filter_map(|line| serde_json::from_slice(line).ok())
        .collect()
}

/// Last `n` values of a JSONL file (oldest first); empty when absent.
pub fn read_jsonl_tail(path: &Path, n: usize) -> std::io::Result<Vec<serde_json::Value>> {
    let bytes = match read_optional(path)? {
        Some(bytes) => bytes,
        None => return Ok(Vec::new()),
    };
    let mut all = jsonl_values(&bytes);
    let start = all.len().saturating_sub(n.max(0));
    Ok(all.split_off(start))
}

/// Load a JSON document, persisting `default` when the file is missing or
/// unreadable (a corrupt file is archived as `<path>.bad` for forensics,
/// same policy as the cursor store) and returning the default.
pub fn load_or_init<T: Serialize + DeserializeOwned + Clone>(
    path: &Path,
    default: &T,
) -> std::io::Result<T> {
    match read_optional(path)? {
        Some(bytes) => match serde_json::from_slice::<T>(&bytes) {
            Ok(v) => Ok(v),
            Err(e) => {
                log::warn!(
                    "corrupt {} ({e}); archiving to {}.bad and re-initializing",
                    path.display(),
                    path.display()
                );
                let _ = std::fs::rename(path, path.with_file_name(format!(
                    "{}.bad",
                    path.file_name().and_then(|n| n.to_str()).unwrap_or("file")
                )));
                let bytes = serde_json::to_vec_pretty(default)?;
                atomic_write(path, &bytes, false)?;
                Ok(default.clone())
            }
        },
        None => {
            ensure_dir(path.parent().unwrap_or_else(|| Path::new(".")))?;
            let bytes = serde_json::to_vec_pretty(default)?;
            atomic_write(path, &bytes, false)?;
            Ok(default.clone())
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
            "wxbr-store-{name}-{}-{}",
            std::process::id(),
            crate::net::headers::rand_u32()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn append_jsonl_grows_then_rotates_to_dot_one() {
        let dir = tempdir("rotate");
        let path = dir.join("journal.jsonl");
        let v = |n: u64| serde_json::json!({"seq": n, "text": "x".repeat(40)});
        for n in 1..=5 {
            append_jsonl(&path, &v(n), 200).unwrap();
        }
        // Cap is 200 bytes; a ~55-byte line fits ~3 per file, so rotation
        // must have happened and the newest lines stay in the live file.
        assert!(rotated_path(&path).exists(), ".1 created on overflow");
        let live: Vec<serde_json::Value> = read_jsonl_tail(&path, 100).unwrap();
        assert!(live.len() < 5, "live file was rotated, got {live:?}");
        let old: Vec<serde_json::Value> = read_jsonl_tail(&rotated_path(&path), 100).unwrap();
        assert!(!old.is_empty());
        // Seq continuity: rotation keeps the oldest lines in .1, newest live.
        let all: Vec<u64> = old
            .iter()
            .chain(live.iter())
            .map(|v| v["seq"].as_u64().unwrap())
            .collect();
        assert_eq!(all, vec![1, 2, 3, 4, 5], "append order preserved across rotation");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn appended_jsonl_is_private_0600() {
        let dir = tempdir("mode");
        let path = dir.join("journal.jsonl");
        append_jsonl(&path, &serde_json::json!({"a": 1}), 10_000).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tail_tolerates_truncated_crash_line() {
        let dir = tempdir("crashtail");
        let path = dir.join("journal.jsonl");
        append_jsonl(&path, &serde_json::json!({"seq": 1}), 1_000_000).unwrap();
        append_jsonl(&path, &serde_json::json!({"seq": 2}), 1_000_000).unwrap();
        // Simulate a torn final write (no trailing newline, half a line).
        {
            let mut f = OpenOptions::new().append(true).open(&path).unwrap();
            f.write_all(b"{\"seq\": 3, \"trunc").unwrap();
        }
        let tail = read_jsonl_tail(&path, 10).unwrap();
        assert_eq!(tail.len(), 2, "torn line skipped");
        assert_eq!(tail[1]["seq"].as_u64(), Some(2));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_jsonl_tail_bounds_and_missing_file() {
        let dir = tempdir("tailbounds");
        let path = dir.join("journal.jsonl");
        assert!(read_jsonl_tail(&path, 5).unwrap().is_empty());
        for n in 1..=4u64 {
            append_jsonl(&path, &serde_json::json!({"seq": n}), 1_000_000).unwrap();
        }
        let tail = read_jsonl_tail(&path, 2).unwrap();
        let seqs: Vec<u64> = tail.iter().map(|v| v["seq"].as_u64().unwrap()).collect();
        assert_eq!(seqs, vec![3, 4]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_or_init_writes_default_when_missing() {
        let dir = tempdir("init-missing");
        let path = dir.join("state.json");
        let default = serde_json::json!({"initialized": true});
        let loaded: serde_json::Value = load_or_init(&path, &default).unwrap();
        assert_eq!(loaded, default);
        // Persisted for the next boot.
        let on_disk: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(on_disk, default);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_or_init_archives_corrupt_file() {
        let dir = tempdir("init-corrupt");
        let path = dir.join("state.json");
        std::fs::write(&path, b"{ truncated").unwrap();
        let default = serde_json::json!({"initialized": true});
        let loaded: serde_json::Value = load_or_init(&path, &default).unwrap();
        assert_eq!(loaded, default);
        let bad = dir.join("state.json.bad");
        assert_eq!(std::fs::read(&bad).unwrap(), b"{ truncated", "original bytes archived");
        let on_disk: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(on_disk, default);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_or_init_round_trips_stored_value() {
        let dir = tempdir("init-roundtrip");
        let path = dir.join("state.json");
        let first: serde_json::Value = load_or_init(&path, &serde_json::json!({"n": 0})).unwrap();
        assert_eq!(first["n"], 0);
        // A stored document wins over the default on the next load.
        let second: serde_json::Value = load_or_init(&path, &serde_json::json!({"n": 99})).unwrap();
        assert_eq!(second["n"], 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
