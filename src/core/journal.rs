//! Crash-safe resume journal for multi-terabyte or interruptible transfers (Feature #1).
//!
//! Records completed item checkpoints as newline-delimited JSON (NDJSON) flushed with `sync_data`
//! so a sudden power cut, process kill, or crash loses at most the in-flight item. On restart,
//! torn/incomplete trailing lines are ignored automatically, already-completed items whose
//! destination still matches `(size)` are skipped, and the journal is deleted on clean completion.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::core::path_utils::{
    file_exists, get_file_size, normalize_path, strip_extended_prefix, to_extended_path,
};
use crate::core::remote::mask_url_password;
use crate::core::types::JobItem;

/// One completed-item checkpoint stored in a resume journal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalEntry {
    pub source_key: String,
    pub destination_key: String,
    pub size: u64,
    pub bytes_transferred: u64,
    pub completed_at_unix: u64,
}

/// Append-only crash-safe resume journal.
pub struct ResumeJournal {
    path: PathBuf,
    completed: HashMap<String, JournalEntry>,
    writer: Option<BufWriter<File>>,
    pending_writes: usize,
}

impl ResumeJournal {
    /// Opens an existing journal (loading valid completed checkpoints and tolerating a torn
    /// trailing line from a power cut) or creates a new one at `path`.
    pub fn open_or_create(path: impl AsRef<Path>) -> Result<Self, String> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("journal: cannot create directory '{}': {e}", parent.display()))?;
            }
        }
        let completed = if path.exists() {
            load_entries(&path)?
        } else {
            HashMap::new()
        };
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|e| format!("journal: cannot open '{}': {e}", path.display()))?;
        Ok(Self {
            path,
            completed,
            writer: Some(BufWriter::with_capacity(64 * 1024, file)),
            pending_writes: 0,
        })
    }

    /// Flushes any buffered checkpoint records to disk.
    pub fn flush(&mut self) {
        if let Some(ref mut w) = self.writer {
            let _ = w.flush();
        }
        self.pending_writes = 0;
    }

    /// Default per-job journal location under `%APPDATA%\SuperCopy\journals\<hash>.journal`.
    pub fn default_path_for_job(job_key: &str) -> PathBuf {
        let base = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let hash = fnv1a_64(job_key.as_bytes());
        base.join("SuperCopy")
            .join("journals")
            .join(format!("job_{hash:016x}.journal"))
    }

    /// Path of the underlying journal file on disk.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Number of completed items already recorded in this journal.
    pub fn completed_count(&self) -> usize {
        self.completed.len()
    }

    /// Returns `true` if `item` was already checkpointed AND (for local non-directory files) its
    /// destination still exists with the recorded size.
    pub fn is_item_completed(&self, item: &JobItem) -> bool {
        let masked_src = crate::core::remote::mask_url_password(&item.source);
        let masked_dst = crate::core::remote::mask_url_password(&item.destination);
        let key = item_checkpoint_key(&masked_src, &masked_dst);
        let Some(entry) = self.completed.get(&key) else {
            return false;
        };
        if item.is_directory {
            return true;
        }
        if entry.size != item.size {
            return false;
        }
        if !crate::core::path_utils::is_remote_url(&item.destination) {
            if !file_exists(&item.destination) {
                return false;
            }
            if get_file_size(&item.destination) != item.size {
                return false;
            }
        }
        true
    }

    /// Filters `items` to only the remaining uncompleted items, returning `(remaining, skipped_count)`.
    pub fn filter_remaining(&self, items: &[JobItem]) -> (Vec<JobItem>, usize) {
        let mut remaining = Vec::with_capacity(items.len());
        let mut skipped = 0usize;
        for item in items {
            if self.is_item_completed(item) {
                skipped += 1;
            } else {
                remaining.push(item.clone());
            }
        }
        (remaining, skipped)
    }

    /// Appends one completed-item checkpoint and flushes it to disk (`sync_data`).
    pub fn record_completed(&mut self, item: &JobItem) -> Result<(), String> {
        let source_key = canonical_key(&item.source);
        let destination_key = canonical_key(&item.destination);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let entry = JournalEntry {
            source_key: source_key.clone(),
            destination_key: destination_key.clone(),
            size: item.size,
            bytes_transferred: item.bytes_transferred,
            completed_at_unix: now,
        };
        let line = format!(
            "{{\"v\":1,\"src\":\"{}\",\"dst\":\"{}\",\"size\":{},\"bytes\":{},\"ts\":{}}}\n",
            json_escape(&mask_url_password(&source_key)),
            json_escape(&mask_url_password(&destination_key)),
            entry.size,
            entry.bytes_transferred,
            entry.completed_at_unix
        );
        if self.writer.is_none() {
            let file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)
                .map_err(|e| format!("journal: cannot append '{}': {e}", self.path.display()))?;
            self.writer = Some(BufWriter::with_capacity(64 * 1024, file));
        }
        if let Some(ref mut w) = self.writer {
            w.write_all(line.as_bytes())
                .map_err(|e| format!("journal: write failed: {e}"))?;
            self.pending_writes += 1;
        }
        let key = item_checkpoint_key(&item.source, &item.destination);
        self.completed.insert(key, entry);
        // Amortize flush + physical disk sync_data() to every 256 items instead of stalling on every small file.
        if self.pending_writes >= 256 {
            if let Some(ref mut w) = self.writer {
                let _ = w.flush();
                let _ = w.get_ref().sync_data();
            }
            self.pending_writes = 0;
        }
        Ok(())
    }

    /// Marks the run cleanly finished by deleting the journal file.
    pub fn finish_and_remove(mut self) -> Result<(), String> {
        self.flush();
        self.writer = None;
        if self.path.exists() {
            fs::remove_file(&self.path)
                .map_err(|e| format!("journal: cannot remove '{}': {e}", self.path.display()))?;
        }
        Ok(())
    }

    /// Lists incomplete `.journal` files inside `dir` (for recovery UI / CLI inspection).
    pub fn list_incomplete_in(dir: &Path) -> Vec<PathBuf> {
        let Ok(entries) = fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("journal") {
                out.push(p);
            }
        }
        out.sort();
        out
    }
}

impl Drop for ResumeJournal {
    fn drop(&mut self) {
        self.flush();
        self.writer = None;
    }
}

fn canonical_key(path: &str) -> String {
    if crate::core::path_utils::is_remote_url(path) {
        return path.trim().to_owned();
    }
    let mut k = strip_extended_prefix(&normalize_path(path, false)).replace('/', "\\");
    while k.ends_with('\\') {
        k.pop();
    }
    k.to_lowercase()
}

fn item_checkpoint_key(source: &str, destination: &str) -> String {
    format!("{}|{}", canonical_key(source), canonical_key(destination))
}

fn load_entries(path: &Path) -> Result<HashMap<String, JournalEntry>, String> {
    let ext = to_extended_path(&path.to_string_lossy());
    let file = File::open(&ext)
        .map_err(|e| format!("journal: cannot read '{}': {e}", path.display()))?;
    let mut out = HashMap::new();
    for line in BufReader::new(file).lines().map_while(Result::ok) {
        let trimmed = line.trim();
        // Ignore blank lines or torn trailing lines that lack a closing `}`.
        if !trimmed.starts_with('{') || !trimmed.ends_with('}') {
            continue;
        }
        if let Some(entry) = parse_entry_line(trimmed) {
            let key = format!("{}|{}", entry.source_key, entry.destination_key);
            out.insert(key, entry);
        }
    }
    Ok(out)
}

fn parse_entry_line(line: &str) -> Option<JournalEntry> {
    let src = extract_json_string(line, "src")?;
    let dst = extract_json_string(line, "dst")?;
    let size = extract_json_u64(line, "size")?;
    let bytes = extract_json_u64(line, "bytes").unwrap_or(size);
    let ts = extract_json_u64(line, "ts").unwrap_or(0);
    Some(JournalEntry {
        source_key: src,
        destination_key: dst,
        size,
        bytes_transferred: bytes,
        completed_at_unix: ts,
    })
}

pub(crate) fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

pub(crate) fn extract_json_string(line: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\":\"");
    let start = line.find(&needle)? + needle.len();
    let rest = &line[start..];
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                'u' => {
                    let mut hex = String::with_capacity(4);
                    for _ in 0..4 {
                        hex.push(chars.next()?);
                    }
                    if let Ok(code) = u32::from_str_radix(&hex, 16) {
                        if let Some(decoded) = char::from_u32(code) {
                            out.push(decoded);
                        }
                    }
                }
                other => out.push(other),
            },
            other => out.push(other),
        }
    }
    None
}

pub(crate) fn extract_json_u64(line: &str, key: &str) -> Option<u64> {
    let needle = format!("\"{key}\":");
    let start = line.find(&needle)? + needle.len();
    let rest = line[start..].trim_start();
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse::<u64>().ok()
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}
