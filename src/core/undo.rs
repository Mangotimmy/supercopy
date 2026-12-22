//! Undo / Rollback Transaction Log (Feature #5).
//!
//! Records reversible filesystem operations performed during a transfer (`CreatedFile`,
//! `CreatedDir`, `MovedFile`) as NDJSON and supports safe reverse-order rollback (including
//! dry-run simulation).

use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};

use crate::core::journal::{extract_json_string, json_escape};
use crate::core::path_utils::{directory_exists, ensure_directory_exists, file_exists, get_parent_directory, to_extended_path};

/// One reversible operation recorded during a transfer run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UndoAction {
    /// A brand-new file was created at `dest`; rollback removes `dest`.
    CreatedFile { dest: String },
    /// A brand-new directory was created at `dest`; rollback removes `dest` if empty.
    CreatedDir { dest: String },
    /// A file was moved from `from` to `to`; rollback moves `to` back to `from`.
    MovedFile { from: String, to: String },
}

/// Summary returned by [`rollback_transaction`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UndoReport {
    pub reverted: usize,
    pub skipped: usize,
    pub errors: Vec<String>,
}

/// Append-only transaction writer for reversible operations.
pub struct UndoLog {
    path: PathBuf,
    writer: Option<BufWriter<File>>,
    pending_writes: usize,
}

impl UndoLog {
    /// Creates (truncating any previous transaction) an undo log at `path`.
    pub fn create(path: impl AsRef<Path>) -> Result<Self, String> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("undo: cannot create directory '{}': {e}", parent.display()))?;
            }
        }
        let file = File::create(&path)
            .map_err(|e| format!("undo: cannot create '{}': {e}", path.display()))?;
        Ok(Self {
            path,
            writer: Some(BufWriter::with_capacity(64 * 1024, file)),
            pending_writes: 0,
        })
    }

    /// Flushes any buffered undo records to disk.
    pub fn flush(&mut self) {
        if let Some(ref mut w) = self.writer {
            let _ = w.flush();
        }
        self.pending_writes = 0;
    }

    /// Default path `%APPDATA%\SuperCopy\undo_last.jsonl`.
    pub fn default_path() -> PathBuf {
        let base = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        base.join("SuperCopy").join("undo_last.jsonl")
    }

    /// Records one reversible operation.
    pub fn record(&mut self, action: &UndoAction) -> Result<(), String> {
        let line = match action {
            UndoAction::CreatedFile { dest } => {
                format!("{{\"op\":\"created_file\",\"dest\":\"{}\"}}\n", json_escape(dest))
            }
            UndoAction::CreatedDir { dest } => {
                format!("{{\"op\":\"created_dir\",\"dest\":\"{}\"}}\n", json_escape(dest))
            }
            UndoAction::MovedFile { from, to } => format!(
                "{{\"op\":\"moved_file\",\"from\":\"{}\",\"to\":\"{}\"}}\n",
                json_escape(from),
                json_escape(to)
            ),
        };
        if self.writer.is_none() {
            let file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)
                .map_err(|e| format!("undo: cannot open '{}': {e}", self.path.display()))?;
            self.writer = Some(BufWriter::with_capacity(64 * 1024, file));
        }
        if let Some(ref mut w) = self.writer {
            w.write_all(line.as_bytes())
                .map_err(|e| format!("undo: write failed: {e}"))?;
            self.pending_writes += 1;
            if self.pending_writes >= 256 {
                let _ = w.flush();
                self.pending_writes = 0;
            }
        }
        Ok(())
    }

    /// Reads all recorded actions from `path` in forward order.
    pub fn load_actions(path: impl AsRef<Path>) -> Result<Vec<UndoAction>, String> {
        let path = path.as_ref();
        let ext = to_extended_path(&path.to_string_lossy());
        let file = File::open(&ext)
            .map_err(|e| format!("undo: cannot read '{}': {e}", path.display()))?;
        let mut actions = Vec::new();
        for line in BufReader::new(file).lines().map_while(Result::ok) {
            let trimmed = line.trim();
            if !trimmed.starts_with('{') || !trimmed.ends_with('}') {
                continue;
            }
            let Some(op) = extract_json_string(trimmed, "op") else {
                continue;
            };
            match op.as_str() {
                "created_file" => {
                    if let Some(dest) = extract_json_string(trimmed, "dest") {
                        actions.push(UndoAction::CreatedFile { dest });
                    }
                }
                "created_dir" => {
                    if let Some(dest) = extract_json_string(trimmed, "dest") {
                        actions.push(UndoAction::CreatedDir { dest });
                    }
                }
                "moved_file" => {
                    if let (Some(from), Some(to)) = (
                        extract_json_string(trimmed, "from"),
                        extract_json_string(trimmed, "to"),
                    ) {
                        actions.push(UndoAction::MovedFile { from, to });
                    }
                }
                _ => {}
            }
        }
        Ok(actions)
    }
}

impl Drop for UndoLog {
    fn drop(&mut self) {
        self.flush();
        self.writer = None;
    }
}

fn path_depth(path: &str) -> usize {
    path.bytes().filter(|&b| b == b'\\' || b == b'/').count()
}

/// Rolls back all recorded actions in `log_path`.
///
/// Because `CopyEngine` may execute file and directory items on parallel workers, a `CreatedFile`
/// inside a new subdirectory can be recorded before its parent's `CreatedDir`. Rolling back file
/// actions first (LIFO) and then `CreatedDir` actions deepest-path-first guarantees newly created
/// directories are empty when `fs::remove_dir` runs, while still skipping directories where the
/// user added unrelated files afterwards.
///
/// When `dry_run` is `true`, validates what would be reverted without modifying disk.
pub fn rollback_transaction(log_path: impl AsRef<Path>, dry_run: bool) -> Result<UndoReport, String> {
    let actions = UndoLog::load_actions(log_path)?;
    let mut report = UndoReport::default();

    let mut file_actions = Vec::new();
    let mut dir_actions = Vec::new();
    for action in actions.into_iter().rev() {
        match action {
            UndoAction::CreatedDir { dest } => dir_actions.push(dest),
            other => file_actions.push(other),
        }
    }

    // 1. Revert all files (CreatedFile / MovedFile) in LIFO order.
    for action in file_actions {
        match action {
            UndoAction::CreatedFile { dest } => {
                if !file_exists(&dest) {
                    report.skipped += 1;
                    continue;
                }
                if dry_run {
                    report.reverted += 1;
                    continue;
                }
                let ext = to_extended_path(&dest);
                let _ = crate::core::metadata::clear_read_only(&dest);
                match fs::remove_file(&ext) {
                    Ok(()) => report.reverted += 1,
                    Err(e) => report.errors.push(format!("cannot remove '{}': {e}", dest)),
                }
            }
            UndoAction::MovedFile { from, to } => {
                if !file_exists(&to) {
                    report.skipped += 1;
                    continue;
                }
                let is_case_only = from.eq_ignore_ascii_case(&to) && from != to;
                if !is_case_only && file_exists(&from) {
                    report
                        .errors
                        .push(format!("cannot restore '{}': path already exists", from));
                    continue;
                }
                if dry_run {
                    report.reverted += 1;
                    continue;
                }
                let parent = get_parent_directory(&from);
                if !parent.is_empty() {
                    let _ = ensure_directory_exists(&parent);
                }
                let to_ext = to_extended_path(&to);
                let from_ext = to_extended_path(&from);
                match fs::rename(&to_ext, &from_ext) {
                    Ok(()) => report.reverted += 1,
                    Err(_) => {
                        // Cross-volume fallback: copy back then remove `to` (clearing read-only first).
                        match fs::copy(&to_ext, &from_ext) {
                            Ok(_) => {
                                let _ = crate::core::metadata::clear_read_only(&to);
                                if let Err(e) = fs::remove_file(&to_ext) {
                                    report.errors.push(format!(
                                        "restored '{}' but could not remove '{}': {e}",
                                        from, to
                                    ));
                                } else {
                                    report.reverted += 1;
                                }
                            }
                            Err(e) => report
                                .errors
                                .push(format!("cannot restore '{}' from '{}': {e}", from, to)),
                        }
                    }
                }
            }
            UndoAction::CreatedDir { .. } => unreachable!(),
        }
    }

    // 2. Remove created directories deepest-first (preserving LIFO order for ties).
    dir_actions.sort_by(|a, b| {
        path_depth(b)
            .cmp(&path_depth(a))
            .then_with(|| b.len().cmp(&a.len()))
    });
    for dest in dir_actions {
        if !directory_exists(&dest) {
            report.skipped += 1;
            continue;
        }
        if dry_run {
            report.reverted += 1;
            continue;
        }
        let ext = to_extended_path(&dest);
        match fs::remove_dir(&ext) {
            Ok(()) => report.reverted += 1,
            Err(_) => {
                // Directory is non-empty (user added files since): skip safely.
                report.skipped += 1;
            }
        }
    }

    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rollback_handles_out_of_order_parallel_log_and_nested_dirs() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let base = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("integration-tmp")
            .join(format!(
                "supercopy_undo_order_{}_{}",
                std::process::id(),
                stamp
            ));
        let _ = fs::remove_dir_all(&base);
        let parent_dir = base.join("dst");
        let child_dir = parent_dir.join("sub");
        fs::create_dir_all(&child_dir).unwrap();
        let file_path = child_dir.join("copied.txt");
        fs::write(&file_path, b"payload").unwrap();

        let log_path = base.join("undo.jsonl");
        let mut log = UndoLog::create(&log_path).unwrap();
        // Simulate parallel worker race: file finishes and logs BEFORE its parent/child dirs.
        log.record(&UndoAction::CreatedFile {
            dest: file_path.to_string_lossy().into_owned(),
        })
        .unwrap();
        log.record(&UndoAction::CreatedDir {
            dest: parent_dir.to_string_lossy().into_owned(),
        })
        .unwrap();
        log.record(&UndoAction::CreatedDir {
            dest: child_dir.to_string_lossy().into_owned(),
        })
        .unwrap();
        drop(log);

        let report = rollback_transaction(&log_path, false).unwrap();
        assert_eq!(report.reverted, 3, "errors: {:?}", report.errors);
        assert_eq!(report.skipped, 0);
        assert!(report.errors.is_empty());
        assert!(!file_path.exists());
        assert!(!child_dir.exists());
        assert!(!parent_dir.exists());

        let _ = fs::remove_dir_all(&base);
    }
}
