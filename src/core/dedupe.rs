//! Duplicate file finder & safe NTFS hardlink deduplicator (Feature #3).
//!
//! Two-phase hashing:
//! 1. Group files by exact byte size (skipping files below `min_size` and already-linked files
//!    sharing the same `(volume_serial, file_index)`).
//! 2. Compute a fast partial fingerprint (first 64 KiB + last 64 KiB) to eliminate non-matches.
//! 3. Compute full SHA-256 on remaining candidates.
//! 4. When `dry_run == false`, safely replace each duplicate with a hardlink to the canonical
//!    master using a temporary backup rename so a failed `CreateHardLinkW` never loses data.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use windows::core::PCWSTR;
use windows::Win32::Storage::FileSystem::{
    CreateHardLinkW, GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
};
use std::os::windows::io::AsRawHandle;
use windows::Win32::Foundation::HANDLE;

use crate::core::crypto_hash::Sha256;
use crate::core::path_utils::{to_extended_path, to_wide};

fn hash_file_sha256(path: &Path) -> Result<String, String> {
    let mut f = File::open(path).map_err(|e| format!("{e}"))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf).map_err(|e| format!("{e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        hex.push_str(&format!("{b:02x}"));
    }
    Ok(hex)
}

/// Options controlling duplicate scanning and hardlink deduplication.
#[derive(Debug, Clone)]
pub struct DedupeOptions {
    /// Minimum file size in bytes to consider (default: 1 byte).
    pub min_size: u64,
    /// When `true`, only report duplicate groups without modifying the filesystem.
    pub dry_run: bool,
    /// Recurse into subdirectories (default: `true`).
    pub recursive: bool,
}

impl Default for DedupeOptions {
    fn default() -> Self {
        Self {
            min_size: 1,
            dry_run: true,
            recursive: true,
        }
    }
}

/// A group of byte-identical files sharing the same SHA-256 digest.
#[derive(Debug, Clone)]
pub struct DuplicateGroup {
    pub sha256_hex: String,
    pub size: u64,
    /// Master file kept intact; all other paths in `duplicates` are candidates to link to it.
    pub master: PathBuf,
    pub duplicates: Vec<PathBuf>,
}

/// Result summary of a deduplication scan or apply run.
#[derive(Debug, Clone, Default)]
pub struct DedupeReport {
    pub scanned_files: u64,
    pub duplicate_groups: Vec<DuplicateGroup>,
    pub linked_files: u64,
    pub bytes_reclaimed: u64,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct FileId {
    volume_serial: u32,
    file_index: u64,
}

fn query_file_id(path: &Path) -> Option<FileId> {
    let ext = to_extended_path(&path.to_string_lossy());
    let file = File::open(&ext).ok()?;
    let handle = HANDLE(file.as_raw_handle());
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `handle` is a valid open file handle and `info` is initialized.
    let ok = unsafe { GetFileInformationByHandle(handle, &mut info) }.is_ok();
    if !ok {
        return None;
    }
    let idx = ((info.nFileIndexHigh as u64) << 32) | (info.nFileIndexLow as u64);
    Some(FileId {
        volume_serial: info.dwVolumeSerialNumber,
        file_index: idx,
    })
}

fn partial_fingerprint(path: &Path, size: u64) -> Result<[u8; 32], String> {
    let ext = to_extended_path(&path.to_string_lossy());
    let mut file = File::open(&ext).map_err(|e| format!("open {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let head_len = (size.min(buf.len() as u64)) as usize;
    file.read_exact(&mut buf[..head_len])
        .map_err(|e| format!("read head {}: {e}", path.display()))?;
    hasher.update(&buf[..head_len]);

    if size > (buf.len() as u64) {
        let tail_start = size.saturating_sub(buf.len() as u64);
        let tail_len = (size - tail_start) as usize;
        file.seek(SeekFrom::Start(tail_start))
            .map_err(|e| format!("seek tail {}: {e}", path.display()))?;
        file.read_exact(&mut buf[..tail_len])
            .map_err(|e| format!("read tail {}: {e}", path.display()))?;
        hasher.update(&buf[..tail_len]);
    }
    Ok(hasher.finalize())
}

fn collect_files(dir: &Path, recursive: bool, out: &mut Vec<(PathBuf, u64)>, errors: &mut Vec<String>) {
    let ext = to_extended_path(&dir.to_string_lossy());
    let entries = match fs::read_dir(&ext) {
        Ok(rd) => rd,
        Err(e) => {
            errors.push(format!("read_dir {}: {e}", dir.display()));
            return;
        }
    };
    for entry in entries.flatten() {
        let path = dir.join(entry.file_name());
        let meta = match entry.metadata() {
            Ok(m) => m,
            Err(e) => {
                errors.push(format!("metadata {}: {e}", path.display()));
                continue;
            }
        };
        if meta.is_dir() {
            if recursive && !meta.file_type().is_symlink() {
                collect_files(&path, true, out, errors);
            }
        } else if meta.is_file() {
            out.push((path, meta.len()));
        }
    }
}

fn replace_with_hardlink(master: &Path, duplicate: &Path) -> Result<(), String> {
    let backup = duplicate.with_extension(format!(
        "{}.sc_dedupe_bak",
        duplicate
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("tmp")
    ));
    let dup_ext = to_extended_path(&duplicate.to_string_lossy());
    let bak_ext = to_extended_path(&backup.to_string_lossy());
    let master_ext = to_extended_path(&master.to_string_lossy());

    fs::rename(&dup_ext, &bak_ext)
        .map_err(|e| format!("stage backup for {}: {e}", duplicate.display()))?;

    let link_w = to_wide(&dup_ext);
    let existing_w = to_wide(&master_ext);
    // SAFETY: both wide strings are NUL-terminated for the duration of the call.
    let res = unsafe {
        CreateHardLinkW(
            PCWSTR::from_raw(link_w.as_ptr()),
            PCWSTR::from_raw(existing_w.as_ptr()),
            None,
        )
    };
    if let Err(e) = res {
        // Restore original file on failure so no data is lost.
        let _ = fs::rename(&bak_ext, &dup_ext);
        return Err(format!(
            "CreateHardLinkW({} -> {}): {e}",
            duplicate.display(),
            master.display()
        ));
    }

    if let Err(e) = fs::remove_file(&bak_ext) {
        return Err(format!("cleanup backup {}: {e}", backup.display()));
    }
    Ok(())
}

/// Scans `roots` for duplicate files and optionally replaces duplicates with NTFS hardlinks.
pub fn dedupe_directories(roots: &[PathBuf], options: &DedupeOptions) -> DedupeReport {
    let mut report = DedupeReport::default();
    let mut files = Vec::new();
    for root in roots {
        if root.is_file() {
            if let Ok(meta) = fs::metadata(root) {
                files.push((root.clone(), meta.len()));
            }
        } else if root.is_dir() {
            collect_files(root, options.recursive, &mut files, &mut report.errors);
        }
    }
    report.scanned_files = files.len() as u64;

    // Phase 1: group by size.
    let mut by_size: BTreeMap<u64, Vec<PathBuf>> = BTreeMap::new();
    for (path, size) in files {
        if size >= options.min_size {
            by_size.entry(size).or_default().push(path);
        }
    }

    // Phase 2 + 3: partial fingerprint, then full SHA-256.
    for (size, paths) in by_size {
        if paths.len() < 2 {
            continue;
        }
        let mut by_partial: BTreeMap<[u8; 32], Vec<PathBuf>> = BTreeMap::new();
        for path in paths {
            match partial_fingerprint(&path, size) {
                Ok(fp) => by_partial.entry(fp).or_default().push(path),
                Err(e) => report.errors.push(e),
            }
        }

        for (_, partial_group) in by_partial {
            if partial_group.len() < 2 {
                continue;
            }
            let mut by_full: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
            for path in partial_group {
                let ext = to_extended_path(&path.to_string_lossy());
                match hash_file_sha256(Path::new(&ext)) {
                    Ok(hex) => by_full.entry(hex).or_default().push(path),
                    Err(e) => report.errors.push(format!("sha256 {}: {e}", path.display())),
                }
            }

            for (sha256_hex, mut full_group) in by_full {
                if full_group.len() < 2 {
                    continue;
                }
                full_group.sort();
                let master = full_group.remove(0);
                let master_id = query_file_id(&master);
                let mut unlinked_dups = Vec::new();
                for dup in full_group {
                    let dup_id = query_file_id(&dup);
                    // Skip files already hardlinked to the same NTFS file index.
                    if master_id.is_some() && master_id == dup_id {
                        continue;
                    }
                    // Hardlinks only work within the same volume.
                    if let (Some(mid), Some(did)) = (master_id, dup_id) {
                        if mid.volume_serial != did.volume_serial {
                            continue;
                        }
                    }
                    unlinked_dups.push(dup);
                }
                if unlinked_dups.is_empty() {
                    continue;
                }

                if !options.dry_run {
                    for dup in &unlinked_dups {
                        match replace_with_hardlink(&master, dup) {
                            Ok(()) => {
                                report.linked_files += 1;
                                report.bytes_reclaimed = report.bytes_reclaimed.saturating_add(size);
                            }
                            Err(e) => report.errors.push(e),
                        }
                    }
                } else {
                    report.bytes_reclaimed = report
                        .bytes_reclaimed
                        .saturating_add(size.saturating_mul(unlinked_dups.len() as u64));
                }

                report.duplicate_groups.push(DuplicateGroup {
                    sha256_hex,
                    size,
                    master,
                    duplicates: unlinked_dups,
                });
            }
        }
    }

    report
}
