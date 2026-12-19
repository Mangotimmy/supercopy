//! Bit-Rot Scrubber & Hash Manifest (Feature #16).
//!
//! Creates a portable NDJSON hash manifest for a backup directory tree (atomic write) and scrubs
//! the tree later to detect silent bit-rot (corrupted hashes), missing files, unreadable files,
//! and newly added untracked files.

use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::core::engine::hash_file;
use crate::core::hash::{to_hex, HashAlgo};
use crate::core::journal::{extract_json_string, extract_json_u64, json_escape};
use crate::core::path_utils::{
    directory_exists, normalize_path, scan_directory, strip_extended_prefix,
    to_extended_path,
};
use crate::core::types::JobKind;

fn dual_hash(path: &str, size: u64, cancel: Option<&AtomicBool>) -> Result<(String, String), String> {
    let mut source = File::open(to_extended_path(path)).map_err(|e| e.to_string())?;
    let mut hash = super::hash::HashPipeline::default();
    let mut offset = 0;
    let mut buf = vec![0; 256 * 1024];
    loop {
        if cancel.is_some_and(|v| v.load(Ordering::Acquire)) { return Err("Cancelled".into()); }
        let n = source.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 { break; }
        hash.push(offset, &buf[..n])?;
        offset += n as u64;
    }
    hash.finish(size)
}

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

    let dual = manifest_path.extension().is_some_and(|x| x.eq_ignore_ascii_case("scmanifest"));
    let conventional = manifest_path.extension().is_some_and(|x| x.eq_ignore_ascii_case("sha256"))
        && !manifest_path.file_name().is_some_and(|v| v.eq_ignore_ascii_case(".supercopy.sha256"));
    let algo = if dual || conventional { HashAlgo::Sha256 } else { algo };
    let mut extras = BTreeMap::new();
    let mut entries: Vec<ManifestEntry> = Vec::with_capacity(total);
    for (idx, item) in files.iter().enumerate() {
        if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            return Err("manifest: cancelled".to_owned());
        }
        let rel = relative_under(root_trim, &item.source);
        on_progress(idx + 1, total, &rel);
        let digest = if dual {
            let (blake, sha) = dual_hash(&item.source, item.size, cancel)?;
            use std::os::windows::fs::MetadataExt;
            let timestamp = fs::metadata(to_extended_path(&item.source)).map_err(|e| e.to_string())?.last_write_time();
            extras.insert(rel.clone(), (blake, timestamp));
            sha
        } else {
            to_hex(&hash_file(&item.source, algo).map_err(|code|
                format!("manifest: failed to hash '{}': {}", item.source, crate::core::handle::format_error_message(code)))?)
        };
        entries.push(ManifestEntry {
            relative_path: rel,
            size: item.size,
            algo: algo.key().to_owned(),
            hash_hex: digest,
        });
    }
    entries.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));

    if let Some(parent) = manifest_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("manifest: cannot create directory '{}': {e}", parent.display()))?;
        }
    }
    let mut nonce = [0; 16];
    crate::core::remote::ssh::cng::random_bytes(&mut nonce)?;
    let tmp_path = manifest_path.with_extension(format!("tmp_{:032x}", u128::from_ne_bytes(nonce)));
    let mut out = File::create_new(&tmp_path).map_err(|e| e.to_string())?;
    let result = (|| -> std::io::Result<()> {
        if !conventional {
            writeln!(out, "{{\"manifest_version\":{},\"algo\":\"{}\",\"count\":{}}}",
                if dual { 2 } else { 1 }, algo.key(), entries.len())?;
        }
        for e in &entries {
            if cancel.is_some_and(|v| v.load(Ordering::Acquire)) { return Err(std::io::Error::other("Cancelled")); }
            if conventional {
                writeln!(out, "{}  {}", e.hash_hex, e.relative_path.replace('\\', "/"))?;
            } else {
                let extra = extras.get(&e.relative_path).map(|(hash, timestamp)|
                    format!(",\"blake3\":\"{hash}\",\"mtime_100ns\":{timestamp},\"verified\":null")).unwrap_or_default();
                writeln!(out, "{{\"path\":\"{}\",\"size\":{},\"algo\":\"{}\",\"hash\":\"{}\"{}}}",
                    json_escape(&e.relative_path), e.size, e.algo, e.hash_hex, extra)?;
            }
        }
        out.sync_all()
    })();
    drop(out);
    if let Err(e) = result.and_then(|_| fs::rename(&tmp_path, manifest_path)) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("manifest: cannot commit '{}': {e}", manifest_path.display()));
    }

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
    let mut duals = BTreeMap::new();
    let mut count = None;
    let mut dual = false;
    for line in BufReader::new(file).lines() {
        let line = line.map_err(|e| e.to_string())?;
        if line.trim().is_empty() { continue; }
        let (path, hash, size, algo) = if line.starts_with('{') {
            if let Some(version) = extract_json_u64(&line, "manifest_version") {
                if version != 1 && version != 2 { return Err("Unsupported manifest version".into()); }
                count = Some(extract_json_u64(&line, "count").ok_or("Missing manifest count")?);
                dual = version == 2;
                continue;
            }
            (extract_json_string(&line, "path").ok_or("Missing path")?,
             extract_json_string(&line, "hash").ok_or("Missing hash")?,
             extract_json_u64(&line, "size").ok_or("Missing size")?,
             extract_json_string(&line, "algo").ok_or("Missing hash algorithm")?)
        } else {
            let (hash, name) = line.split_once("  ").or_else(|| line.split_once(" *")).ok_or("Invalid checksum line")?;
            if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err("Invalid SHA-256".into());
            }
            (name.replace('/', "\\"), hash.to_string(), 0, "sha256".to_owned())
        };
        crate::net_transfer::protocol::sanitize_relative_path(&path)?;
        let path = path.replace('/', "\\");
        let key = path.to_lowercase();
        if dual {
            duals.insert(key.clone(), extract_json_string(&line, "blake3").ok_or("Missing BLAKE3")?);
        }
        if expected.insert(key, ManifestEntry { relative_path: path, size, algo, hash_hex: hash }).is_some() {
            return Err("Duplicate manifest path".into());
        }
    }
    if count.is_some_and(|n| n != expected.len() as u64) { return Err("Incomplete manifest".into()); }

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
        let full = match crate::net_transfer::protocol::resolve_safe_destination_path(
            Path::new(root_dir), &entry.relative_path,
        ) {
            Ok(path) => path.to_string_lossy().into_owned(),
            Err(error) => {
                report.unreadable.push((entry.relative_path.clone(), error));
                continue;
            }
        };
        if !crate::core::path_utils::file_exists(&full) {
            report.missing.push(entry.relative_path.clone());
            continue;
        }
        if let Some(blake) = duals.get(&entry.relative_path.to_lowercase()) {
            match dual_hash(&full, fs::metadata(&full).map(|m| m.len()).unwrap_or(entry.size), cancel) {
                Ok((b, s)) if b == *blake && s == entry.hash_hex => report.verified_ok += 1,
                Ok((b, s)) => report.corrupted.push(CorruptedFile {
                    relative_path: entry.relative_path.clone(),
                    expected_hash: format!("{} {blake}", entry.hash_hex),
                    actual_hash: format!("{s} {b}"),
                }),
                Err(e) => report.unreadable.push((entry.relative_path.clone(), e)),
            }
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
        && clean.get(..root_trim.len()).is_some_and(|v| v.eq_ignore_ascii_case(root_trim))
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


#[cfg(test)]
mod export_tests {
    use super::*;
    use crate::core::handle::test_support::TestDir;

    #[test]
    fn dual_and_conventional_exports_round_trip_and_detect_changes() {
        for extension in ["scmanifest", "sha256"] {
            let temp = TestDir::new(extension);
            let root = temp.path().to_string_lossy();
            fs::create_dir(temp.path().join("sub")).unwrap();
            let data = temp.path().join("sub").join("檔案.txt");
            fs::write(&data, b"before").unwrap();
            let manifest = temp.path().join(format!("snapshot.{extension}"));
            assert_eq!(create_manifest(&root, &manifest, HashAlgo::Sha256, None, |_, _, _| {}).unwrap(), 1);
            let result = scrub_manifest(&root, &manifest, None, |_, _, _| {}).unwrap();
            assert!(result.is_clean());
            assert_eq!(result.verified_ok, 1);
            fs::write(&data, b"after!").unwrap();
            let result = scrub_manifest(&root, &manifest, None, |_, _, _| {}).unwrap();
            assert_eq!(result.corrupted.len(), 1);
        }
    }
}
