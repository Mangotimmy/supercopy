//! Daily / Frequent & Recent Folder History Store (`src/platform/recent_folders.rs`).
//!
//! UI-free, atomic JSON persistence at `%APPDATA%\SuperCopy\folder_history.json`.
//! Tracks folder usage counts, last-used Unix timestamps, and user-pinned favorites so users
//! can jump to their daily destination or recently browsed folders with one click (`Ctrl+R`).

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_FOLDER_HISTORY_ENTRIES: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderUsageEntry {
    pub path: String,
    pub use_count: u32,
    pub last_used_unix: u64,
    pub pinned: bool,
}

#[derive(Debug, Clone, Default)]
pub struct FolderHistoryStore {
    entries: Vec<FolderUsageEntry>,
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn normalize_folder_key(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.len() <= 3 && trimmed.ends_with(":\\") {
        return trimmed.to_ascii_lowercase();
    }
    trimmed.trim_end_matches(['\\', '/']).to_ascii_lowercase()
}

fn clean_display_path(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.len() <= 3 && trimmed.ends_with(":\\") {
        return trimmed.to_string();
    }
    trimmed.trim_end_matches(['\\', '/']).to_string()
}

impl FolderHistoryStore {
    pub fn entries(&self) -> &[FolderUsageEntry] {
        &self.entries
    }

    /// Records a folder visit / transfer destination, incrementing `use_count` and updating
    /// `last_used_unix`. Enforces the `MAX_FOLDER_HISTORY_ENTRIES` cap by evicting the oldest
    /// unpinned entry.
    pub fn record_use(&mut self, path: &str, now_unix: u64) {
        let display = clean_display_path(path);
        if display.is_empty() {
            return;
        }
        let key = normalize_folder_key(&display);
        if let Some(existing) = self
            .entries
            .iter_mut()
            .find(|e| normalize_folder_key(&e.path) == key)
        {
            existing.path = display;
            existing.use_count = existing.use_count.saturating_add(1);
            existing.last_used_unix = existing.last_used_unix.max(now_unix);
        } else {
            self.entries.push(FolderUsageEntry {
                path: display,
                use_count: 1,
                last_used_unix: now_unix,
                pinned: false,
            });
        }
        self.trim_to_cap();
    }

    pub fn toggle_pin(&mut self, path: &str) -> bool {
        let key = normalize_folder_key(path);
        if let Some(entry) = self
            .entries
            .iter_mut()
            .find(|e| normalize_folder_key(&e.path) == key)
        {
            entry.pinned = !entry.pinned;
            return entry.pinned;
        }
        false
    }

    pub fn remove(&mut self, path: &str) -> bool {
        let key = normalize_folder_key(path);
        let before = self.entries.len();
        self.entries
            .retain(|e| normalize_folder_key(&e.path) != key);
        self.entries.len() != before
    }

    pub fn clear_unpinned(&mut self) {
        self.entries.retain(|e| e.pinned);
    }

    /// Returns folders ranked for the **Daily / Frequent** tab:
    /// pinned items first, then highest `use_count`, breaking ties by most recent `last_used_unix`.
    pub fn daily_frequent(&self, limit: usize) -> Vec<FolderUsageEntry> {
        let mut out = self.entries.clone();
        out.sort_by(|a, b| {
            b.pinned
                .cmp(&a.pinned)
                .then_with(|| b.use_count.cmp(&a.use_count))
                .then_with(|| b.last_used_unix.cmp(&a.last_used_unix))
                .then_with(|| a.path.cmp(&b.path))
        });
        out.truncate(limit);
        out
    }

    /// Returns folders ranked for the **Recent** tab:
    /// strictly most recently used (`last_used_unix` descending), breaking ties by `use_count`.
    pub fn recent(&self, limit: usize) -> Vec<FolderUsageEntry> {
        let mut out = self.entries.clone();
        out.sort_by(|a, b| {
            b.last_used_unix
                .cmp(&a.last_used_unix)
                .then_with(|| b.use_count.cmp(&a.use_count))
                .then_with(|| a.path.cmp(&b.path))
        });
        out.truncate(limit);
        out
    }

    fn trim_to_cap(&mut self) {
        while self.entries.len() > MAX_FOLDER_HISTORY_ENTRIES {
            // Evict the oldest unpinned entry; if all are pinned, evict oldest overall.
            let evict_idx = self
                .entries
                .iter()
                .enumerate()
                .filter(|(_, e)| !e.pinned)
                .min_by_key(|(_, e)| (e.last_used_unix, e.use_count))
                .map(|(i, _)| i)
                .or_else(|| {
                    self.entries
                        .iter()
                        .enumerate()
                        .min_by_key(|(_, e)| (e.last_used_unix, e.use_count))
                        .map(|(i, _)| i)
                });
            match evict_idx {
                Some(i) => {
                    self.entries.remove(i);
                }
                None => break,
            }
        }
    }

    pub fn to_json(&self) -> String {
        let mut s = String::from("[\n");
        for (idx, e) in self.entries.iter().enumerate() {
            s.push_str("  {\"path\":\"");
            for ch in e.path.chars() {
                match ch {
                    '\\' => s.push_str("\\\\"),
                    '"' => s.push_str("\\\""),
                    '\n' => s.push_str("\\n"),
                    '\r' => s.push_str("\\r"),
                    '\t' => s.push_str("\\t"),
                    c if (c as u32) < 0x20 => {}
                    c => s.push(c),
                }
            }
            s.push_str(&format!(
                "\",\"use_count\":{},\"last_used_unix\":{},\"pinned\":{}}}",
                e.use_count, e.last_used_unix, e.pinned
            ));
            if idx + 1 < self.entries.len() {
                s.push(',');
            }
            s.push('\n');
        }
        s.push(']');
        s
    }

    pub fn from_json(text: &str) -> Self {
        let mut store = Self::default();
        let trimmed = text.trim().trim_start_matches('\u{feff}');
        for line in trimmed.lines() {
            let line = line.trim().trim_end_matches(',');
            if !line.starts_with('{') || !line.ends_with('}') {
                continue;
            }
            let Some(path) = extract_json_string(line, "path") else {
                continue;
            };
            if path.trim().is_empty() {
                continue;
            }
            let use_count = extract_json_u64(line, "use_count").unwrap_or(1) as u32;
            let last_used_unix = extract_json_u64(line, "last_used_unix").unwrap_or(0);
            let pinned = extract_json_bool(line, "pinned").unwrap_or(false);
            store.entries.push(FolderUsageEntry {
                path: clean_display_path(&path),
                use_count: use_count.max(1),
                last_used_unix,
                pinned,
            });
        }
        store.trim_to_cap();
        store
    }

    pub fn load_from(path: &Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::from_json(&text),
            Err(_) => Self::default(),
        }
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, self.to_json())?;
        if let Err(_) = std::fs::rename(&tmp, path) {
            let _ = std::fs::copy(&tmp, path);
            let _ = std::fs::remove_file(&tmp);
        }
        Ok(())
    }
}

fn extract_json_string(obj: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\":\"");
    let start = obj.find(&needle)? + needle.len();
    let mut out = String::new();
    let mut chars = obj[start..].chars();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                '\\' => out.push('\\'),
                '"' => out.push('"'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                other => out.push(other),
            },
            other => out.push(other),
        }
    }
    None
}

fn extract_json_u64(obj: &str, key: &str) -> Option<u64> {
    let needle = format!("\"{key}\":");
    let start = obj.find(&needle)? + needle.len();
    let rest = obj[start..].trim_start();
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse::<u64>().ok()
}

fn extract_json_bool(obj: &str, key: &str) -> Option<bool> {
    let needle = format!("\"{key}\":");
    let start = obj.find(&needle)? + needle.len();
    let rest = obj[start..].trim_start();
    if rest.starts_with("true") {
        Some(true)
    } else if rest.starts_with("false") {
        Some(false)
    } else {
        None
    }
}

/// Default persistence location: `%APPDATA%\SuperCopy\folder_history.json`.
pub fn default_history_path() -> PathBuf {
    if let Ok(appdata) = std::env::var("APPDATA") {
        if !appdata.trim().is_empty() {
            return PathBuf::from(appdata)
                .join("SuperCopy")
                .join("folder_history.json");
        }
    }
    PathBuf::from("folder_history.json")
}

/// Loads the global folder history store from `%APPDATA%\SuperCopy\folder_history.json`.
pub fn load_default() -> FolderHistoryStore {
    FolderHistoryStore::load_from(&default_history_path())
}

/// Records a folder usage into `%APPDATA%\SuperCopy\folder_history.json` (best-effort).
pub fn record_folder_use(path: &str) {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return;
    }
    let store_path = default_history_path();
    let mut store = FolderHistoryStore::load_from(&store_path);
    store.record_use(trimmed, now_unix_secs());
    let _ = store.save_to(&store_path);
}

/// Toggles pin state for `path` in `%APPDATA%\SuperCopy\folder_history.json`.
pub fn toggle_pin_default(path: &str) -> bool {
    let store_path = default_history_path();
    let mut store = FolderHistoryStore::load_from(&store_path);
    let pinned = store.toggle_pin(path);
    let _ = store.save_to(&store_path);
    pinned
}

/// Clears all unpinned entries in `%APPDATA%\SuperCopy\folder_history.json`.
pub fn clear_unpinned_default() {
    let store_path = default_history_path();
    let mut store = FolderHistoryStore::load_from(&store_path);
    store.clear_unpinned();
    let _ = store.save_to(&store_path);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_ranking_pin_clear_and_json_roundtrip() {
        let mut store = FolderHistoryStore::default();
        store.record_use(r"D:\Backups\Daily\", 100);
        store.record_use(r"D:\Backups\Daily", 200);
        store.record_use(r"D:\Backups\Daily", 300);
        store.record_use(r"C:\Users\alice\Downloads", 500);
        store.record_use(r"E:\Archive", 150);
        assert!(store.toggle_pin(r"E:\Archive"));

        // Daily/Frequent: pinned first, then highest count.
        let daily = store.daily_frequent(10);
        assert_eq!(daily.len(), 3);
        assert_eq!(daily[0].path, r"E:\Archive");
        assert!(daily[0].pinned);
        assert_eq!(daily[1].path, r"D:\Backups\Daily");
        assert_eq!(daily[1].use_count, 3);
        assert_eq!(daily[2].path, r"C:\Users\alice\Downloads");

        // Recent: strictly newest timestamp first.
        let recent = store.recent(10);
        assert_eq!(recent[0].path, r"C:\Users\alice\Downloads");
        assert_eq!(recent[1].path, r"D:\Backups\Daily");
        assert_eq!(recent[2].path, r"E:\Archive");

        // JSON round-trip preserves unicode, backslashes, counts, timestamps, and pin flags.
        store.record_use(r"D:\資料夾\專案 A", 600);
        let json = store.to_json();
        let reloaded = FolderHistoryStore::from_json(&json);
        assert_eq!(reloaded.entries().len(), 4);
        assert_eq!(reloaded.recent(1)[0].path, r"D:\資料夾\專案 A");

        // Clear unpinned keeps only pinned entries.
        let mut cleared = reloaded;
        cleared.clear_unpinned();
        assert_eq!(cleared.entries().len(), 1);
        assert_eq!(cleared.entries()[0].path, r"E:\Archive");
    }

    #[test]
    fn cap_evicts_oldest_unpinned_first() {
        let mut store = FolderHistoryStore::default();
        store.record_use(r"C:\PinnedOld", 1);
        assert!(store.toggle_pin(r"C:\PinnedOld"));
        for i in 0..(MAX_FOLDER_HISTORY_ENTRIES + 5) {
            store.record_use(&format!(r"C:\Folder_{i}"), 10 + i as u64);
        }
        assert_eq!(store.entries().len(), MAX_FOLDER_HISTORY_ENTRIES);
        assert!(store.entries().iter().any(|e| e.path == r"C:\PinnedOld"));
    }
}
