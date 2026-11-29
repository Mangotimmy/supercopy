//! Pre-flight Preview Diff Tree (Feature #4).
//!
//! Computes an exact, zero-mutation preview of what a transfer run will create, update, skip,
//! verify, or delete (including Sync orphan pruning, case-insensitively on NTFS) before Execute.

use std::collections::HashSet;

use crate::core::journal::json_escape;
use crate::core::metadata::get_timestamps;
use crate::core::path_utils::{
    directory_exists, file_exists, get_file_size, get_parent_directory, is_remote_url,
    normalize_path, scan_directory_with_policy_and_progress_large_fetch, strip_extended_prefix,
};
use crate::core::types::{ConflictPolicy, CopyOptions, JobItem, JobKind, SymlinkPolicy, TransferMode};

/// Planned action for one file or directory in a diff preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffAction {
    /// Destination does not exist and will be created.
    Create,
    /// Destination exists and will be overwritten/updated.
    Update,
    /// Item will be skipped (identical, excluded by mode, or conflict policy Skip).
    Skip,
    /// Source item will be deleted (DeleteAll mode).
    DeleteSource,
    /// Destination orphan will be pruned (Sync modes).
    DeleteOrphan,
    /// Item will be checksum-verified without modifying files (VerifyOnly mode).
    Verify,
    /// Destination exists and requires interactive conflict resolution (ConflictPolicy::Ask).
    Conflict,
}

impl DiffAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Update => "update",
            Self::Skip => "skip",
            Self::DeleteSource => "delete_source",
            Self::DeleteOrphan => "delete_orphan",
            Self::Verify => "verify",
            Self::Conflict => "conflict",
        }
    }

    pub fn symbol(self) -> &'static str {
        match self {
            Self::Create => "+",
            Self::Update => "~",
            Self::Skip => "=",
            Self::DeleteSource => "-",
            Self::DeleteOrphan => "x",
            Self::Verify => "?",
            Self::Conflict => "!",
        }
    }
}

/// One row in a pre-flight [`DiffPreview`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffEntry {
    pub action: DiffAction,
    pub source: String,
    pub destination: String,
    pub is_directory: bool,
    pub source_size: u64,
    pub dest_size: u64,
    pub reason: String,
}

/// Aggregate summary and per-item plan produced by [`compute_diff_preview`].
#[derive(Debug, Clone, Default)]
pub struct DiffPreview {
    pub entries: Vec<DiffEntry>,
    pub to_create: usize,
    pub to_update: usize,
    pub to_skip: usize,
    pub to_delete: usize,
    pub to_verify: usize,
    pub conflicts: usize,
    pub bytes_to_transfer: u64,
    pub bytes_saved_by_skip: u64,
    pub bytes_to_delete: u64,
}

impl DiffPreview {
    /// Formats a concise human-readable diff tree suitable for preview dialogs or CLI output.
    pub fn format_text(&self, max_entries: usize) -> String {
        let mut out = format!(
            "Preview: +{} create, ~{} update, ={} skip, -{} delete, ?{} verify, !{} conflict | transfer {} bytes (saved {})\n",
            self.to_create,
            self.to_update,
            self.to_skip,
            self.to_delete,
            self.to_verify,
            self.conflicts,
            self.bytes_to_transfer,
            self.bytes_saved_by_skip
        );
        for entry in self.entries.iter().take(max_entries) {
            let target = if entry.destination.is_empty() {
                &entry.source
            } else {
                &entry.destination
            };
            out.push_str(&format!(
                "  [{}] {} ({})\n",
                entry.action.symbol(),
                target,
                entry.reason
            ));
        }
        if self.entries.len() > max_entries {
            out.push_str(&format!(
                "  ... and {} more items\n",
                self.entries.len() - max_entries
            ));
        }
        out
    }

    /// Serializes the summary + entries as compact JSON (zero external crates).
    pub fn to_json(&self) -> String {
        let mut out = format!(
            "{{\"to_create\":{},\"to_update\":{},\"to_skip\":{},\"to_delete\":{},\"to_verify\":{},\"conflicts\":{},\"bytes_to_transfer\":{},\"bytes_saved_by_skip\":{},\"bytes_to_delete\":{},\"entries\":[",
            self.to_create,
            self.to_update,
            self.to_skip,
            self.to_delete,
            self.to_verify,
            self.conflicts,
            self.bytes_to_transfer,
            self.bytes_saved_by_skip,
            self.bytes_to_delete
        );
        for (i, e) in self.entries.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(&format!(
                "{{\"action\":\"{}\",\"source\":\"{}\",\"destination\":\"{}\",\"is_dir\":{},\"src_size\":{},\"dst_size\":{},\"reason\":\"{}\"}}",
                e.action.as_str(),
                json_escape(&e.source),
                json_escape(&e.destination),
                e.is_directory,
                e.source_size,
                e.dest_size,
                json_escape(&e.reason),
            ));
        }
        out.push_str("]}");
        out
    }
}

fn canonical_key(path: &str) -> String {
    let mut k = strip_extended_prefix(&normalize_path(path, false)).replace('/', "\\");
    while k.ends_with('\\') {
        k.pop();
    }
    k.to_lowercase()
}

fn filetime_u64(ft: &windows::Win32::Foundation::FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

fn compare_local_meta(item: &JobItem, options: &CopyOptions) -> (bool, bool, u64) {
    let dst_size = get_file_size(&item.destination);
    let src_ts = get_timestamps(&item.source);
    let dst_ts = get_timestamps(&item.destination);
    let (Some(s), Some(d)) = (src_ts, dst_ts) else {
        return (false, true, dst_size);
    };
    let s_mt = filetime_u64(&s.last_write);
    let d_mt = filetime_u64(&d.last_write);
    let tolerance = 20_000_000i64 + options.timestamp_tolerance_ms as i64 * 10_000;
    let diff = s_mt as i64 - d_mt as i64;
    let mut same_time = diff.abs() <= tolerance;
    const ONE_HOUR: i64 = 36_000_000_000;
    if !same_time && options.dst_grace && (diff.abs() - ONE_HOUR).abs() <= tolerance {
        same_time = true;
    }
    let same_size_and_mtime = item.size == dst_size && same_time;
    let source_is_newer = diff > tolerance;
    (same_size_and_mtime, source_is_newer, dst_size)
}

/// Computes a zero-mutation pre-flight diff preview directly from raw source paths and a
/// destination directory.
pub fn compute_diff_preview_for_sources(
    sources: &[String],
    destination: &str,
    options: &CopyOptions,
) -> DiffPreview {
    let mut items = Vec::new();
    let mut next_id = 1u64;
    let dst_trim = destination.trim_end_matches(['\\', '/']);
    for src in sources {
        let p = std::path::Path::new(src);
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let target = if name.is_empty() {
            dst_trim.to_string()
        } else {
            format!("{dst_trim}\\{name}")
        };
        if p.is_dir() {
            let _ = crate::core::path_utils::scan_directory(
                src,
                &target,
                crate::core::types::JobKind::Copy,
                &mut items,
                &mut next_id,
                None,
            );
        } else {
            let size = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
            items.push(JobItem {
                id: next_id,
                source: src.clone(),
                destination: target,
                size,
                is_directory: false,
                ..JobItem::default()
            });
            next_id += 1;
        }
    }
    compute_diff_preview(&items, options)
}

/// Computes a zero-mutation pre-flight diff preview for `items` under `options`.
pub fn compute_diff_preview(items: &[JobItem], options: &CopyOptions) -> DiffPreview {
    let mut preview = DiffPreview::default();
    let mut expected_files = HashSet::new();
    let mut expected_dirs = HashSet::new();
    let mut sync_roots = Vec::new();
    let mut sync_root_keys = HashSet::new();

    for item in items {
        if options.transfer_mode.is_sync() && !is_remote_url(&item.destination) {
            let norm = normalize_path(&item.destination, false);
            let key = canonical_key(&norm);
            if item.is_directory {
                expected_dirs.insert(key.clone());
                if sync_root_keys.insert(key) {
                    sync_roots.push(norm);
                }
            } else {
                expected_files.insert(key);
                let parent = get_parent_directory(&norm);
                if !parent.is_empty() {
                    expected_dirs.insert(canonical_key(&parent));
                }
            }
        }

        if options.transfer_mode.is_delete() {
            preview.to_delete += 1;
            preview.bytes_to_delete = preview.bytes_to_delete.saturating_add(item.size);
            preview.entries.push(DiffEntry {
                action: DiffAction::DeleteSource,
                source: item.source.clone(),
                destination: String::new(),
                is_directory: item.is_directory,
                source_size: item.size,
                dest_size: 0,
                reason: "DeleteAll mode".to_owned(),
            });
            continue;
        }

        if options.transfer_mode.is_verify() {
            preview.to_verify += 1;
            preview.entries.push(DiffEntry {
                action: DiffAction::Verify,
                source: item.source.clone(),
                destination: item.destination.clone(),
                is_directory: item.is_directory,
                source_size: item.size,
                dest_size: if !item.is_directory && !is_remote_url(&item.destination) {
                    get_file_size(&item.destination)
                } else {
                    0
                },
                reason: "Verify checksum".to_owned(),
            });
            continue;
        }

        let dst_remote = is_remote_url(&item.destination);
        let dst_exists = if dst_remote {
            false
        } else if item.is_directory {
            directory_exists(&item.destination)
        } else {
            file_exists(&item.destination)
        };

        if item.is_directory {
            let (action, reason) = if dst_exists {
                preview.to_skip += 1;
                (DiffAction::Skip, "Directory exists".to_owned())
            } else {
                preview.to_create += 1;
                (DiffAction::Create, "Create directory".to_owned())
            };
            preview.entries.push(DiffEntry {
                action,
                source: item.source.clone(),
                destination: item.destination.clone(),
                is_directory: true,
                source_size: 0,
                dest_size: 0,
                reason,
            });
            continue;
        }

        if !dst_exists {
            if matches!(
                options.transfer_mode,
                TransferMode::ExistSizeDate | TransferMode::ExistNewer
            ) {
                preview.to_skip += 1;
                preview.bytes_saved_by_skip = preview.bytes_saved_by_skip.saturating_add(item.size);
                preview.entries.push(DiffEntry {
                    action: DiffAction::Skip,
                    source: item.source.clone(),
                    destination: item.destination.clone(),
                    is_directory: false,
                    source_size: item.size,
                    dest_size: 0,
                    reason: "Absent in destination (Exist-only mode)".to_owned(),
                });
            } else {
                preview.to_create += 1;
                preview.bytes_to_transfer = preview.bytes_to_transfer.saturating_add(item.size);
                preview.entries.push(DiffEntry {
                    action: DiffAction::Create,
                    source: item.source.clone(),
                    destination: item.destination.clone(),
                    is_directory: false,
                    source_size: item.size,
                    dest_size: 0,
                    reason: "New file".to_owned(),
                });
            }
            continue;
        }

        // Destination exists locally.
        let (same_size_and_mtime, source_is_newer, dst_size) = compare_local_meta(item, options);
        let mode_skips = match options.transfer_mode {
            TransferMode::DiffNoOverwrite | TransferMode::MoveNoOverwrite => {
                Some("Destination exists (No overwrite)")
            }
            TransferMode::DiffSizeDate
            | TransferMode::ExistSizeDate
            | TransferMode::SyncSizeDate
                if same_size_and_mtime =>
            {
                Some("Identical size and timestamp")
            }
            TransferMode::DiffNewer | TransferMode::ExistNewer | TransferMode::SyncNewer
                if !source_is_newer =>
            {
                Some("Destination is same age or newer")
            }
            _ => None,
        };

        if let Some(reason) = mode_skips {
            preview.to_skip += 1;
            preview.bytes_saved_by_skip = preview.bytes_saved_by_skip.saturating_add(item.size);
            preview.entries.push(DiffEntry {
                action: DiffAction::Skip,
                source: item.source.clone(),
                destination: item.destination.clone(),
                is_directory: false,
                source_size: item.size,
                dest_size: dst_size,
                reason: reason.to_owned(),
            });
            continue;
        }

        match options.conflict {
            ConflictPolicy::Skip => {
                preview.to_skip += 1;
                preview.bytes_saved_by_skip = preview.bytes_saved_by_skip.saturating_add(item.size);
                preview.entries.push(DiffEntry {
                    action: DiffAction::Skip,
                    source: item.source.clone(),
                    destination: item.destination.clone(),
                    is_directory: false,
                    source_size: item.size,
                    dest_size: dst_size,
                    reason: "Conflict policy: Skip".to_owned(),
                });
            }
            ConflictPolicy::Ask => {
                preview.conflicts += 1;
                preview.bytes_to_transfer = preview.bytes_to_transfer.saturating_add(item.size);
                preview.entries.push(DiffEntry {
                    action: DiffAction::Conflict,
                    source: item.source.clone(),
                    destination: item.destination.clone(),
                    is_directory: false,
                    source_size: item.size,
                    dest_size: dst_size,
                    reason: "Conflict policy: Ask".to_owned(),
                });
            }
            ConflictPolicy::Overwrite
            | ConflictPolicy::OverwriteIfOlderOrDiff
            | ConflictPolicy::Rename => {
                preview.to_update += 1;
                preview.bytes_to_transfer = preview.bytes_to_transfer.saturating_add(item.size);
                let reason = match options.conflict {
                    ConflictPolicy::Rename => "Create renamed copy".to_owned(),
                    ConflictPolicy::OverwriteIfOlderOrDiff => {
                        "Overwrite if older or size differs".to_owned()
                    }
                    _ => "Overwrite existing file".to_owned(),
                };
                preview.entries.push(DiffEntry {
                    action: DiffAction::Update,
                    source: item.source.clone(),
                    destination: item.destination.clone(),
                    is_directory: false,
                    source_size: item.size,
                    dest_size: dst_size,
                    reason,
                });
            }
        }
    }

    // Sync orphan discovery (case-insensitive on NTFS, zero mutation).
    if options.transfer_mode.is_sync() {
        for root in sync_roots {
            if !directory_exists(&root) {
                continue;
            }
            let mut scanned = Vec::new();
            let mut next_id = 0u64;
            let mut issues = Vec::new();
            let _ = scan_directory_with_policy_and_progress_large_fetch(
                &root,
                "",
                JobKind::Copy,
                SymlinkPolicy::Skip,
                &mut scanned,
                &mut next_id,
                None,
                &mut issues,
                None,
                options.large_fetch,
            );
            for orphan in &scanned {
                let norm = normalize_path(&orphan.source, false);
                let key = canonical_key(&norm);
                let is_orphan = if orphan.is_directory {
                    !expected_dirs.contains(&key)
                } else {
                    !expected_files.contains(&key)
                };
                if is_orphan {
                    preview.to_delete += 1;
                    preview.bytes_to_delete = preview.bytes_to_delete.saturating_add(orphan.size);
                    preview.entries.push(DiffEntry {
                        action: DiffAction::DeleteOrphan,
                        source: String::new(),
                        destination: norm,
                        is_directory: orphan.is_directory,
                        source_size: 0,
                        dest_size: orphan.size,
                        reason: "Orphan in destination (Sync prune)".to_owned(),
                    });
                }
            }
        }
    }

    preview
}
