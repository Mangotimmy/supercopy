//! Bit-Rot Scrubber & Hash Manifest (Feature #16).
//!
//! Creates a portable NDJSON hash manifest for a backup directory tree (atomic write) and scrubs
//! the tree later to detect silent bit-rot (corrupted hashes), missing files, unreadable files,
//! and newly added untracked files.

use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::core::engine::hash_file;
use crate::core::hash::{to_hex, HashAlgo};
use crate::core::journal::{extract_json_string, extract_json_u64, json_escape};
use crate::core::path_utils::{
    combine_path, directory_exists, normalize_path, scan_directory, strip_extended_prefix,
    to_extended_path,
};
use crate::core::types::JobKind;

/// One file entry in a backup hash manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestEntry {
    pub relative_path: String,
    pub size: u64,
    pub algo: String,
    pub hash_hex: String,
}

/// Corruption detail reported by [`scrub_manifest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorruptedFile {
    pub relative_path: String,
    pub expected_hash: String,
    pub actual_hash: String,
}

/// Outcome of scrubbing a directory against a saved manifest.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScrubReport {
    pub verified_ok: usize,
    pub corrupted: Vec<CorruptedFile>,
    pub missing: Vec<String>,
    pub added: Vec<String>,
    pub unreadable: Vec<(String, String)>,
    pub cancelled: bool,
}

impl ScrubReport {
    /// True when every manifest entry matched with zero corruption, missing, or unreadable files.
    pub fn is_clean(&self) -> bool {
        !self.cancelled
            && self.corrupted.is_empty()
            && self.missing.is_empty()
            && self.unreadable.is_empty()
    }
}

/// Generates a hash manifest for every file under `root_dir` and writes it atomically to
/// `manifest_path` (excluding `manifest_path` itself if it resides inside `root_dir`).
pub fn create_manifest<F>(
    root_dir: &str,
    manifest_path: &Path,
    algo: HashAlgo,
    cancel: Option<&AtomicBool>,
    mut on_progress: F,
) -> Result<usize, String>
where
    F: FnMut(usize, usize, &str),
{
    if !directory_exists(root_dir) {
        return Err(format!("manifest: root directory '{}' does not exist", root_dir));
    }
    let clean_root = strip_extended_prefix(&normalize_path(root_dir, false));
    let root_trim = clean_root.trim_end_matches(['\\', '/']);
    let manifest_key = canonical_key(&manifest_path.to_string_lossy());

    let mut items = Vec::new();
    let mut next_id = 1u64;
    if !scan_directory(root_trim, root_trim, JobKind::Copy, &mut items, &mut next_id, cancel) {
        return Err("manifest: cancelled during scan".to_owned());
    }

    let files: Vec<_> = items
        .into_iter()
        .filter(|i| !i.is_directory && canonical_key(&i.source) != manifest_key)
        .collect();
    let total = files.len();

    let mut entries: Vec<ManifestEntry> = Vec::with_capacity(total);
    for (idx, item) in files.iter().enumerate() {
        if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            return Err("manifest: cancelled".to_owned());
        }
        let rel = relative_under(root_trim, &item.source);
        on_progress(idx + 1, total, &rel);
        let digest = hash_file(&item.source, algo).map_err(|code| {
            format!(
                "manifest: failed to hash '{}': {}",
                item.source,
                crate::core::handle::format_error_message(code)
            )
        })?;
        entries.push(ManifestEntry {
            relative_path: rel,
            size: item.size,
            algo: algo.key().to_owned(),
            hash_hex: to_hex(&digest),
        });
    }
    entries.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));

    if let Some(parent) = manifest_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("manifest: cannot create directory '{}': {e}", parent.display()))?;
        }
    }
    let tmp_path = manifest_path.with_extension(format!("tmp_{}", std::process::id()));
    {
        let mut out = File::create(&tmp_path)
            .map_err(|e| format!("manifest: cannot create '{}': {e}", tmp_path.display()))?;
        writeln!(
            out,
            "{{\"manifest_version\":1,\"algo\":\"{}\",\"count\":{}}}",
            algo.key(),
            entries.len()
        )
        .map_err(|e| format!("manifest: write failed: {e}"))?;
        for e in &entries {
            writeln!(
                out,
                "{{\"path\":\"{}\",\"size\":{},\"algo\":\"{}\",\"hash\":\"{}\"}}",
                json_escape(&e.relative_path),
                e.size,
                json_escape(&e.algo),
                json_escape(&e.hash_hex),
            )
            .map_err(|err| format!("manifest: write failed: {err}"))?;
        }
        out.sync_all()
            .map_err(|e| format!("manifest: flush failed: {e}"))?;
    }
    if manifest_path.exists() {
        let _ = fs::remove_file(manifest_path);
    }
    fs::rename(&tmp_path, manifest_path)
        .map_err(|e| format!("manifest: cannot commit '{}': {e}", manifest_path.display()))?;

    Ok(entries.len())
}

/// Scrubs `root_dir` against `manifest_path`, verifying every recorded hash and detecting missing,
/// corrupted, unreadable, and newly added files.
pub fn scrub_manifest<F>(
    root_dir: &str,
    manifest_path: &Path,
    cancel: Option<&AtomicBool>,
    mut on_progress: F,
) -> Result<ScrubReport, String>
where
    F: FnMut(usize, usize, &str),
{
    if !directory_exists(root_dir) {
        return Err(format!("scrub: root directory '{}' does not exist", root_dir));
    }
    let ext = to_extended_path(&manifest_path.to_string_lossy());
    let file = File::open(&ext)
        .map_err(|e| format!("scrub: cannot open manifest '{}': {e}", manifest_path.display()))?;

    let mut expected: BTreeMap<String, ManifestEntry> = BTreeMap::new();
    for line in BufReader::new(file).lines().map_while(Result::ok) {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') || !trimmed.ends_with('}') {
            continue;
        }
        if let (Some(path), Some(hash)) = (
            extract_json_string(trimmed, "path"),
            extract_json_string(trimmed, "hash"),
        ) {
            let size = extract_json_u64(trimmed, "size").unwrap_or(0);
            let algo = extract_json_string(trimmed, "algo").unwrap_or_else(|| "sha256".to_owned());
            expected.insert(
                path.to_lowercase(),
                ManifestEntry {
                    relative_path: path,
                    size,
                    algo,
                    hash_hex: hash,
                },
            );
        }
    }

    let clean_root = strip_extended_prefix(&normalize_path(root_dir, false));
    let root_trim = clean_root.trim_end_matches(['\\', '/']);
    let manifest_key = canonical_key(&manifest_path.to_string_lossy());

    let mut report = ScrubReport::default();
    let total = expected.len();
    for (idx, entry) in expected.values().enumerate() {
        if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            report.cancelled = true;
            return Ok(report);
        }
        on_progress(idx + 1, total, &entry.relative_path);
        let full = combine_path(root_trim, &entry.relative_path);
        if !crate::core::path_utils::file_exists(&full) {
            report.missing.push(entry.relative_path.clone());
            continue;
        }
        let algo = HashAlgo::parse(&entry.algo);
        match hash_file(&full, algo) {
            Ok(digest) => {
                let actual_hex = to_hex(&digest);
                if actual_hex.eq_ignore_ascii_case(&entry.hash_hex) {
                    report.verified_ok += 1;
                } else {
                    report.corrupted.push(CorruptedFile {
                        relative_path: entry.relative_path.clone(),
                        expected_hash: entry.hash_hex.clone(),
                        actual_hash: actual_hex,
                    });
                }
            }
            Err(code) => {
                report.unreadable.push((
                    entry.relative_path.clone(),
                    crate::core::handle::format_error_message(code),
                ));
            }
        }
    }

    // Detect newly added untracked files in `root_dir`.
    let mut current_items = Vec::new();
    let mut next_id = 1u64;
    if scan_directory(root_trim, root_trim, JobKind::Copy, &mut current_items, &mut next_id, cancel) {
        let mut seen_added = HashSet::new();
        for item in current_items {
            if item.is_directory || canonical_key(&item.source) == manifest_key {
                continue;
            }
            let rel = relative_under(root_trim, &item.source);
            let key = rel.to_lowercase();
            if !expected.contains_key(&key) && seen_added.insert(key) {
                report.added.push(rel);
            }
        }
        report.added.sort();
    }

    Ok(report)
}

fn relative_under(root_trim: &str, full_path: &str) -> String {
    let clean = strip_extended_prefix(&normalize_path(full_path, false));
    if clean.len() > root_trim.len()
        && clean[..root_trim.len()].eq_ignore_ascii_case(root_trim)
    {
        clean[root_trim.len()..]
            .trim_start_matches(['\\', '/'])
            .replace('/', "\\")
    } else {
        clean
    }
}

fn canonical_key(path: &str) -> String {
    let mut k = strip_extended_prefix(&normalize_path(path, false)).replace('/', "\\");
    while k.ends_with('\\') {
        k.pop();
    }
    k.to_lowercase()
}
