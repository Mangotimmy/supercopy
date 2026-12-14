//! Crash-tolerant "last session" snapshot: the transfer queue and the page the user was on.
//!
//! Saved on a normal close (and whenever the queue is cleared) to
//! `%APPDATA%\SuperCopy\session.dat`. The format is deliberately line-oriented and escaped so a
//! corrupt/truncated file can never crash startup or inject a bogus path; restoring never starts a
//! transfer automatically.

use std::path::{Path, PathBuf};

use crate::platform::settings::Settings;

const MAGIC: &str = "SCSESSION1";
const MAX_SESSION_BYTES: u64 = 1024 * 1024;

/// One queued source row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionEntry {
    pub path: String,
    pub is_directory: bool,
    pub size: u64,
}

/// Everything restored on the next start (never a live transfer/share session).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionSnapshot {
    pub entries: Vec<SessionEntry>,
    pub destination: String,
    pub tab: u8,
    pub lan_queued: Vec<PathBuf>,
    pub lan_right_tab: u8,
    pub receive_dir: String,
}

/// `%APPDATA%\SuperCopy\session.dat` (same directory as settings.json, portable-aware).
pub fn session_file_path() -> PathBuf {
    PathBuf::from(Settings::default_config_directory()).join("session.dat")
}

fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '|' => out.push_str("\\p"),
            '\r' => out.push_str("\\r"),
            '\n' => out.push_str("\\n"),
            _ => out.push(ch),
        }
    }
    out
}

fn unescape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('\\') => out.push('\\'),
            Some('p') => out.push('|'),
            Some('r') => out.push('\r'),
            Some('n') => out.push('\n'),
            Some(other) => out.push(other),
            None => break,
        }
    }
    out
}

impl SessionSnapshot {
    /// Encodes the snapshot into the line format written to disk.
    pub fn encode(&self) -> String {
        let mut out = String::new();
        out.push_str(MAGIC);
        out.push('\n');
        out.push_str(&format!("tab={}\n", self.tab));
        out.push_str(&format!("lantab={}\n", self.lan_right_tab));
        out.push_str(&format!("dest={}\n", escape(&self.destination)));
        out.push_str(&format!("recv={}\n", escape(&self.receive_dir)));
        for entry in &self.entries {
            out.push_str(&format!(
                "q|{}|{}|{}\n",
                if entry.is_directory { 1 } else { 0 },
                entry.size,
                escape(&entry.path)
            ));
        }
        for path in &self.lan_queued {
            out.push_str(&format!("lan|{}\n", escape(&path.to_string_lossy())));
        }
        out
    }

    /// Tolerant decoder: unknown lines are ignored and a wrong magic returns `None`.
    pub fn decode(text: &str) -> Option<SessionSnapshot> {
        let mut lines = text.lines();
        if lines.next()?.trim() != MAGIC {
            return None;
        }
        let mut snapshot = SessionSnapshot::default();
        for line in lines {
            let line = line.trim_end_matches('\r');
            if let Some(rest) = line.strip_prefix("q|") {
                let mut parts = rest.splitn(3, '|');
                let dir = parts.next()? == "1";
                let size = parts.next()?.parse::<u64>().unwrap_or(0);
                let path = unescape(parts.next()?);
                if !path.trim().is_empty() {
                    snapshot.entries.push(SessionEntry {
                        path,
                        is_directory: dir,
                        size,
                    });
                }
            } else if let Some(rest) = line.strip_prefix("lan|") {
                let path = unescape(rest);
                if !path.trim().is_empty() {
                    snapshot.lan_queued.push(PathBuf::from(path));
                }
            } else if let Some(rest) = line.strip_prefix("tab=") {
                snapshot.tab = rest.parse::<u8>().unwrap_or(0).min(5);
            } else if let Some(rest) = line.strip_prefix("lantab=") {
                snapshot.lan_right_tab = rest.parse::<u8>().unwrap_or(0).min(1);
            } else if let Some(rest) = line.strip_prefix("dest=") {
                snapshot.destination = unescape(rest);
            } else if let Some(rest) = line.strip_prefix("recv=") {
                snapshot.receive_dir = unescape(rest);
            }
        }
        Some(snapshot)
    }
}

/// Atomically writes the snapshot (temp sibling + rename); failure is non-fatal for the caller.
pub fn save(snapshot: &SessionSnapshot) -> Result<(), String> {
    let path = session_file_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create session dir: {e}"))?;
    }
    let text = snapshot.encode();
    if text.len() as u64 > MAX_SESSION_BYTES {
        return Err("session snapshot too large".to_string());
    }
    let tmp = path.with_extension("dat.tmp");
    std::fs::write(&tmp, text.as_bytes()).map_err(|e| format!("write session: {e}"))?;
    std::fs::rename(&tmp, &path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("commit session: {e}")
    })
}

/// Loads the snapshot; returns `None` for missing, oversized or corrupt files.
pub fn load() -> Option<SessionSnapshot> {
    load_from_path(&session_file_path())
}

pub fn load_from_path(path: &Path) -> Option<SessionSnapshot> {
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() == 0 || meta.len() > MAX_SESSION_BYTES {
        return None;
    }
    let text = std::fs::read_to_string(path).ok()?;
    SessionSnapshot::decode(&text)
}

/// Deletes the snapshot (empty queue / explicit clear).
pub fn clear() {
    let _ = std::fs::remove_file(session_file_path());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> SessionSnapshot {
        SessionSnapshot {
            entries: vec![
                SessionEntry {
                    path: "C:\\Users\\me\\a b\\file|1.txt".to_string(),
                    is_directory: false,
                    size: 42,
                },
                SessionEntry {
                    path: "D:\\photos".to_string(),
                    is_directory: true,
                    size: 0,
                },
            ],
            destination: "E:\\backup\\nested".to_string(),
            tab: 5,
            lan_queued: vec![PathBuf::from("D:\\photos"), PathBuf::from("\\\\nas\\share\\x")],
            lan_right_tab: 1,
            receive_dir: "C:\\Users\\me\\Downloads".to_string(),
        }
    }

    #[test]
    fn snapshot_roundtrips_with_escaped_paths() {
        let decoded = SessionSnapshot::decode(&sample().encode()).expect("decode");
        assert_eq!(decoded, sample());
    }

    #[test]
    fn corrupt_or_unknown_sessions_are_ignored() {
        assert!(SessionSnapshot::decode("not a session").is_none());
        assert!(SessionSnapshot::decode("").is_none());
        let partial = "SCSESSION1\ntab=2\nq|0|5|\nlan|\n";
        let decoded = SessionSnapshot::decode(partial).expect("tolerant decode");
        assert_eq!(decoded.tab, 2);
        assert!(decoded.entries.is_empty(), "empty paths must be dropped");
        assert!(decoded.lan_queued.is_empty());
    }

    #[test]
    fn encoded_size_is_bounded_for_a_normal_queue() {
        let mut snapshot = sample();
        snapshot.entries = (0..2000)
            .map(|i| SessionEntry {
                path: format!("C:\\very\\long\\path\\with\\segments\\file-{i}.bin"),
                is_directory: false,
                size: 1024 * 1024,
            })
            .collect();
        assert!(snapshot.encode().len() < MAX_SESSION_BYTES as usize);
    }
}
