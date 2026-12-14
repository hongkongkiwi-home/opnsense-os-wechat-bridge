//! inbound.jsonl (+ `.1` rotated) — one line per inbound message (§State):
//! `{seq, ts, raw: <verbatim upstream Message as Value>, parsed: {from,
//! from_name, type, text?, media?, quote?}}`. Powers SSE `Last-Event-ID`
//! replay, facade cursors and `/api/v1/messages`; the seq is the SSE event
//! id. Size-capped at 5 MB × 2; the last-500 message_ids dedupe upstream
//! redeliveries (muse / `wechat-acp` behavior).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use super::{append_jsonl, jsonl_values, read_optional, rotated_path, unix_now};
use crate::ilink::poll::DedupeSet;
use crate::ilink::types::{item_type, Message};

pub fn journal_path(data_dir: &Path) -> PathBuf {
    data_dir.join("inbound.jsonl")
}

/// Per-file size cap before rotation to `.1` (§State: 5 MB × 2).
pub const JOURNAL_MAX_BYTES: u64 = 5 * 1024 * 1024;
/// Dedupe window: upstream redelivers; last 500 ids are remembered.
pub const DEDUPE_CAP: usize = 500;
/// How many tail entries are re-read on start (seq recovery + dedupe
/// rebuild); bounded by the dedupe window in practice.
const RECOVER_SCAN: usize = DEDUPE_CAP;

/// The parsed projection stored alongside the verbatim upstream message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParsedMessage {
    pub from: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_name: Option<String>,
    #[serde(rename = "type")]
    pub msg_type: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote: Option<serde_json::Value>,
}

/// One journal line. `raw` is the whole upstream `Message` serialized
/// verbatim (unknown fields included) — journal fidelity for later phases
/// (media keys, facade passthrough).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JournalEntry {
    pub seq: u64,
    pub ts: u64,
    pub raw: serde_json::Value,
    pub parsed: ParsedMessage,
}

/// Extract the §State `parsed` projection from an upstream message. Unknown
/// upstream nick spellings are probed in the flattened extras.
pub fn parse_message(m: &Message) -> ParsedMessage {
    let text = m
        .item_list
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .filter_map(|item| item.text_content())
        .collect::<Vec<_>>();
    let media = m.item_list.as_deref().unwrap_or(&[]).iter().find_map(|item| {
        matches!(item.r#type, item_type::IMAGE | item_type::VIDEO | item_type::FILE | item_type::VOICE)
            .then(|| serde_json::to_value(item).ok())
            .flatten()
    });
    let quote = m
        .item_list
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .find_map(|item| item.ref_msg.as_ref())
        .and_then(|r| serde_json::to_value(r).ok());
    let name_keys = ["from_nick", "fromNick", "nick_name", "nickName", "from_name", "sender_name"];
    let from_name = m
        .extra
        .iter()
        .find_map(|(k, v)| name_keys.contains(&k.as_str()).then_some(v).and_then(|v| v.as_str()))
        .map(str::to_string);
    ParsedMessage {
        from: m.from_user_id.clone().unwrap_or_default(),
        from_name,
        msg_type: m.message_type.unwrap_or(0),
        text: (!text.is_empty()).then(|| text.join("\n")),
        media,
        quote,
    }
}

/// The inbound journal: append-only JSONL with monotonic seq, in-memory
/// dedupe (last 500 ids, rebuilt from the file tail on start) and
/// `read_range` for SSE replay / facade / pull consumers.
pub struct Journal {
    path: PathBuf,
    max_bytes: u64,
    /// Next seq to assign (highest on disk + 1).
    seq: AtomicU64,
    dedupe: Mutex<DedupeSet>,
}

impl Journal {
    /// Open (or create) the journal under `data_dir`. Recovers the seq
    /// counter and dedupe set from the file tail, tolerating a torn crash
    /// line and duplicate seq lines.
    pub fn open(data_dir: &Path) -> std::io::Result<Self> {
        Self::open_with_limits(data_dir, JOURNAL_MAX_BYTES, DEDUPE_CAP)
    }

    pub fn open_with_limits(data_dir: &Path, max_bytes: u64, dedupe_cap: usize) -> std::io::Result<Self> {
        super::ensure_dir(data_dir)?;
        let path = journal_path(data_dir);
        let rotated = rotated_path(&path);
        // .1 holds the older half, the live file the newer half.
        let mut tail = read_optional(&rotated)
            .map(|b| b.map(|b| jsonl_values(&b)).unwrap_or_default())
            .unwrap_or_default();
        if let Some(bytes) = read_optional(&path)? {
            tail.extend(jsonl_values(&bytes));
        }
        let start = tail.len().saturating_sub(RECOVER_SCAN);
        let tail = &tail[start..];
        let mut highest: u64 = 0;
        let mut dedupe = DedupeSet::new(dedupe_cap.max(1));
        for v in tail {
            // Duplicate seq lines (crash between append and rotation) are
            // tolerated: the max wins; torn lines never parse at all.
            if let Some(seq) = v.get("seq").and_then(serde_json::Value::as_u64) {
                highest = highest.max(seq);
            }
            if let Some(id) = v.pointer("/raw/message_id").and_then(serde_json::Value::as_u64) {
                dedupe.check_and_record(id);
            }
        }
        Ok(Self {
            path,
            max_bytes: max_bytes.max(1),
            seq: AtomicU64::new(highest.saturating_add(1)),
            dedupe: Mutex::new(dedupe),
        })
    }

    /// Append one inbound message. `raw` must be the verbatim upstream
    /// message `Value` (the poller's parsed `Message` re-serialized keeps
    /// unknown fields via the flattened extras). Returns the entry, or None
    /// when the message_id was a redelivery already journaled. Seq gaps can
    /// occur when a disk append fails after allocation — harmless for
    /// consumers that read by range.
    pub fn append(&self, message: &Message, raw: &serde_json::Value) -> std::io::Result<Option<JournalEntry>> {
        if let Some(id) = message.message_id.as_ref() {
            let is_new = self.dedupe.lock().unwrap_or_else(|e| e.into_inner()).check_and_record(id.0);
            if !is_new {
                return Ok(None);
            }
        }
        let seq = self.seq.fetch_add(1, Ordering::AcqRel);
        let entry = JournalEntry {
            seq,
            ts: unix_now(),
            raw: raw.clone(),
            parsed: parse_message(message),
        };
        append_jsonl(&self.path, &serde_json::to_value(&entry)?, self.max_bytes)?;
        Ok(Some(entry))
    }

    /// Next seq that will be assigned (SSE/facade cursor bookkeeping).
    pub fn next_seq(&self) -> u64 {
        self.seq.load(Ordering::Acquire)
    }

    /// Entries with `seq >= from_seq`, oldest first, capped at `limit`,
    /// reading the rotated `.1` before the live file.
    ///
    /// Concurrency: safe against a concurrent `append` (a mid-write line
    /// is skipped by `jsonl_values`); the snapshot may be one line stale,
    /// never torn. No lock is taken — see `append_jsonl`'s SAFETY note.
    pub fn read_range(&self, from_seq: u64, limit: usize) -> std::io::Result<Vec<JournalEntry>> {
        let mut out = Vec::new();
        if limit == 0 {
            return Ok(out);
        }
        for path in [rotated_path(&self.path), self.path.clone()] {
            let bytes = match read_optional(&path)? {
                Some(bytes) => bytes,
                None => continue,
            };
            for v in jsonl_values(&bytes) {
                let seq = v.get("seq").and_then(serde_json::Value::as_u64);
                if seq.is_none_or(|s| s < from_seq) {
                    continue;
                }
                if let Ok(entry) = serde_json::from_value::<JournalEntry>(v) {
                    out.push(entry);
                    if out.len() >= limit {
                        return Ok(out);
                    }
                }
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ilink::types::Item;
    use std::io::Write as _;

    fn tempdir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "wxbr-journal-{name}-{}-{}",
            std::process::id(),
            crate::net::headers::rand_u32()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn msg(id: u64, text: &str) -> (Message, serde_json::Value) {
        let raw = serde_json::json!({
            "seq": id,
            "message_id": id,
            "from_user_id": "user-10001@im.wechat",
            "message_type": 1,
            "item_list": [{"type": 1, "text_item": {"text": text}}],
            "context_token": "ctx-1",
            "from_nick": "Alice",
            "unknown_field": {"kept": true},
        });
        let m: Message = serde_json::from_value(raw.clone()).unwrap();
        (m, raw)
    }

    fn append_ok(j: &Journal, id: u64, text: &str) -> JournalEntry {
        let (m, raw) = msg(id, text);
        j.append(&m, &raw).unwrap().expect("fresh message id")
    }

    #[test]
    fn parse_message_extracts_projection() {
        let (m, _) = msg(7, "hello\nworld");
        let p = parse_message(&m);
        assert_eq!(p.from, "user-10001@im.wechat");
        assert_eq!(p.from_name.as_deref(), Some("Alice"));
        assert_eq!(p.msg_type, 1);
        assert_eq!(p.text.as_deref(), Some("hello\nworld"));
        assert_eq!(p.media, None);
        assert_eq!(p.quote, None);
        // Media and quote items surface as verbatim item Values.
        let mut m2 = m.clone();
        m2.item_list = Some(vec![
            Item {
                r#type: item_type::IMAGE,
                text_item: None,
                image_item: None,
                video_item: None,
                file_item: None,
                voice_item: None,
                ref_msg: Some(crate::ilink::types::RefMsg {
                    message_item: None,
                    title: Some("quoted".into()),
                    svr_id: None,
                    partial_text: None,
                }),
                extra: Default::default(),
            },
            Item::text("body"),
        ]);
        let p2 = parse_message(&m2);
        assert!(p2.media.is_some(), "media item captured");
        assert!(p2.quote.is_some(), "ref_msg captured as quote");
    }

    #[test]
    fn append_assigns_monotonic_seq_and_raw_is_verbatim() {
        let dir = tempdir("monotonic");
        let j = Journal::open(&dir).unwrap();
        let e1 = append_ok(&j, 1, "one");
        let e2 = append_ok(&j, 2, "two");
        assert_eq!((e1.seq, e2.seq), (1, 2));
        assert_eq!(j.next_seq(), 3);
        // Raw preserved verbatim: every original key survives the round trip.
        let (m, raw) = msg(3, "three");
        let e3 = j.append(&m, &raw).unwrap().unwrap();
        assert_eq!(e3.raw, raw, "raw upstream Value untouched");
        assert_eq!(e3.raw["unknown_field"]["kept"], serde_json::json!(true));
        assert_eq!(e3.parsed.text.as_deref(), Some("three"));
        // File is one JSON line per entry.
        let lines = std::fs::read_to_string(journal_path(&dir)).unwrap();
        assert_eq!(lines.lines().count(), 3);
        assert_eq!(lines.lines().last().unwrap().parse::<serde_json::Value>().unwrap(), serde_json::to_value(&e3).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dedupe_drops_redelivered_ids() {
        let dir = tempdir("dedupe");
        let j = Journal::open(&dir).unwrap();
        append_ok(&j, 1, "one");
        let (m, raw) = msg(1, "one again");
        assert!(j.append(&m, &raw).unwrap().is_none(), "redelivery dropped");
        assert_eq!(j.next_seq(), 2, "seq not consumed by a dup");
        // A distinct id passes.
        append_ok(&j, 2, "two");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reopen_recovers_seq_and_dedupe_after_crash_tail() {
        let dir = tempdir("crash");
        {
            let j = Journal::open(&dir).unwrap();
            append_ok(&j, 11, "one");
            append_ok(&j, 22, "two");
            append_ok(&j, 33, "three");
        }
        {
            // Crash artifacts: a torn line (trailing newline keeps it one
            // parseable-boundary unit), then a duplicated valid line.
            let mut f = std::fs::OpenOptions::new().append(true).open(journal_path(&dir)).unwrap();
            f.write_all(b"{\"seq\": 99, \"torn\n").unwrap();
            let (m, raw) = msg(33, "three");
            let dup = serde_json::json!({
                "seq": 3, "ts": 0, // duplicate of the real third line
                "raw": raw,
                "parsed": parse_message(&m),
            });
            f.write_all(format!("{dup}\n").as_bytes()).unwrap();
        }
        let j = Journal::open(&dir).unwrap();
        // Torn line ignored, duplicate tolerated: max seq 3 → next is 4.
        assert_eq!(j.next_seq(), 4);
        // Dedupe set rebuilt: id 33 is already known.
        let (m, raw) = msg(33, "replay");
        assert!(j.append(&m, &raw).unwrap().is_none(), "redelivery across restart dropped");
        let e = append_ok(&j, 44, "four");
        assert_eq!(e.seq, 4);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rotation_keeps_seq_continuity_and_range_spans_files() {
        let dir = tempdir("rotation");
        let j = Journal::open_with_limits(&dir, 300, DEDUPE_CAP).unwrap();
        for n in 1..=12u64 {
            append_ok(&j, n, &"x".repeat(30));
        }
        let rotated = rotated_path(&journal_path(&dir));
        assert!(rotated.exists(), "rotated after cap");
        // Entries continue seq across the rotation boundary.
        let e = append_ok(&j, 100, "after rotation");
        assert!(e.seq > 1);
        // A fresh Journal (restart) recovers the true tail seq.
        let j2 = Journal::open_with_limits(&dir, 300, DEDUPE_CAP).unwrap();
        let last = append_ok(&j2, 13, "after restart");
        assert_eq!(last.seq, e.seq + 1, "seq continuity across restart + rotation");
        // read_range spans .1 → live in seq order: every surviving line of
        // BOTH files comes back (old generations legitimately rotate away
        // with the tiny test cap — the 5 MB production cap keeps ~50k).
        let all = j2.read_range(1, 100).unwrap();
        let seqs: Vec<u64> = all.iter().map(|e| e.seq).collect();
        let mut sorted = seqs.clone();
        sorted.sort_unstable();
        assert_eq!(seqs, sorted, "oldest first across files");
        let expected: usize = [&rotated, &journal_path(&dir)]
            .iter()
            .map(|p| crate::store::jsonl_values(&std::fs::read(p).unwrap()).len())
            .sum();
        assert_eq!(seqs.len(), expected, "range covers .1 AND live file fully");
        assert!(!rotated.exists() || seqs.len() > 1, "entries came from both generations");
        // Pagination: from_seq mid-stream.
        let page = j2.read_range(seqs[seqs.len() - 2], 1).unwrap();
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].seq, seqs[seqs.len() - 2]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_range_respects_limit() {
        let dir = tempdir("limit");
        let j = Journal::open(&dir).unwrap();
        for n in 1..=5u64 {
            append_ok(&j, n, "m");
        }
        assert_eq!(j.read_range(2, 2).unwrap().iter().map(|e| e.seq).collect::<Vec<_>>(), vec![2, 3]);
        assert!(j.read_range(99, 10).unwrap().is_empty());
        assert_eq!(j.read_range(1, 0).unwrap().len(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
