//! Self-Hosting Self-Extracting Archive (`SCPYSFX!`) — Tier 2 Feature T2-1.
//!
//! Zero external crates, Windows 7 SP1+ compatible (`ntdll.dll` LZNT1 / XPRESS compression +
//! CNG SHA-256 verification).
//!
//! Binary layout of a Self-Hosting SFX executable:
//! ```text
//! [stub_exe bytes (typically SuperCopy.exe, stripped of any prior SFX tail)]
//! [SFX payload starting at `payload_offset`:
//!   "SCPYSFX1" (8B)
//!   file_count: u32 LE
//!   dir_count: u32 LE
//!   total_uncompressed_bytes: u64 LE
//!   entries[file_count + dir_count] (lexicographically sorted):
//!     kind: u8 (0 = file, 1 = dir)
//!     rel_path_len: u16 LE
//!     rel_path_utf8: [u8; rel_path_len]
//!     mtime_100ns: u64 LE
//!     uncompressed_size: u64 LE
//!     (if kind == 0):
//!       chunk stream until accumulated == uncompressed_size:
//!         raw_len: u32 LE
//!         stored_len: u32 LE
//!         compression_flag: u8 (CompressionFlag: 0=Raw, 1=Lznt1, 2=Xpress)
//!         payload: [u8; stored_len]
//!       sha256: [u8; 32]
//! ]
//! [16-byte footer at EOF:
//!   payload_offset: u64 LE
//!   b"SCPYSFX!" (8B)
//! ]
//! ```

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::UNIX_EPOCH;

use crate::core::path_utils::to_wide;
use crate::net_transfer::ntdll_compress::{
    decompress_buffer, should_skip_extension, CompressionFlag, NtdllCompressor,
    DEFAULT_MIN_SAVINGS_PCT,
};
use crate::net_transfer::protocol::{resolve_safe_destination_path, sanitize_relative_path, CngSha256};
use crate::net_transfer::small_file_batch::BUILD_CACHE_DIRS;

/// Exact 8-byte trailer magic at the end of a Self-Hosting SFX executable.
pub const SFX_FOOTER_MAGIC: &[u8; 8] = b"SCPYSFX!";
/// Total footer length at EOF (`[payload_offset: u64 LE][b"SCPYSFX!"]`).
pub const SFX_FOOTER_LEN: u64 = 16;
/// Inner stream header magic at `payload_offset`.
pub const SFX_STREAM_MAGIC: &[u8; 8] = b"SCPYSFX1";
/// Maximum chunk size per compressed block (1 MiB keeps memory tiny and Win7 LZNT1 fast).
pub const SFX_CHUNK_BYTES: usize = 1024 * 1024;
/// Anti-DoS upper bound on any single compressed chunk in an untrusted SFX stream.
const SFX_MAX_CHUNK_BYTES: usize = 4 * 1024 * 1024;
/// Anti-DoS upper bound on entry path length.
const SFX_MAX_PATH_BYTES: usize = 4096;

/// Validated metadata parsed from the trailing `SCPYSFX!` footer + inner header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SfxFooter {
    pub payload_offset: u64,
    pub file_count: u32,
    pub dir_count: u32,
    pub total_uncompressed_bytes: u64,
}

/// Progress snapshot emitted during packing or extraction.
#[derive(Debug, Clone)]
pub struct SfxProgress {
    pub current_item: String,
    pub files_done: u64,
    pub total_files: u64,
    pub bytes_done: u64,
    pub total_bytes: u64,
}

/// Summary returned by [`create_sfx_executable`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SfxPackSummary {
    pub stub_bytes: u64,
    pub files_packed: u64,
    pub dirs_packed: u64,
    pub uncompressed_bytes: u64,
    pub compressed_payload_bytes: u64,
    pub total_output_bytes: u64,
}

/// Summary returned by [`extract_sfx_executable`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SfxExtractSummary {
    pub files_extracted: u64,
    pub dirs_created: u64,
    pub bytes_extracted: u64,
}

#[derive(Debug, Clone)]
struct CollectedEntry {
    rel_path: String,
    abs_path: PathBuf,
    is_dir: bool,
    size: u64,
    mtime_100ns: u64,
}

/// Inspects `exe_path` in O(1) time and returns `Ok(Some(SfxFooter))` if it carries a valid
/// `SCPYSFX!` trailer and matching `SCPYSFX1` archive header.
pub fn detect_sfx_footer(exe_path: &Path) -> Result<Option<SfxFooter>, String> {
    let mut file = File::open(exe_path)
        .map_err(|e| format!("Failed to open executable {}: {e}", exe_path.display()))?;
    let file_len = file
        .metadata()
        .map_err(|e| format!("Failed to stat {}: {e}", exe_path.display()))?
        .len();
    if file_len < SFX_FOOTER_LEN + 24 {
        return Ok(None);
    }

    file.seek(SeekFrom::End(-(SFX_FOOTER_LEN as i64)))
        .map_err(|e| format!("Seek footer failed: {e}"))?;
    let mut footer = [0u8; 16];
    file.read_exact(&mut footer)
        .map_err(|e| format!("Read footer failed: {e}"))?;
    if &footer[8..16] != SFX_FOOTER_MAGIC {
        return Ok(None);
    }

    let payload_offset = u64::from_le_bytes(footer[0..8].try_into().unwrap());
    let payload_end = file_len - SFX_FOOTER_LEN;
    if payload_offset >= payload_end || payload_end - payload_offset < 24 {
        return Ok(None);
    }

    file.seek(SeekFrom::Start(payload_offset))
        .map_err(|e| format!("Seek payload header failed: {e}"))?;
    let mut hdr = [0u8; 24];
    file.read_exact(&mut hdr)
        .map_err(|e| format!("Read payload header failed: {e}"))?;
    if &hdr[0..8] != SFX_STREAM_MAGIC {
        return Ok(None);
    }

    let file_count = u32::from_le_bytes(hdr[8..12].try_into().unwrap());
    let dir_count = u32::from_le_bytes(hdr[12..16].try_into().unwrap());
    let total_uncompressed_bytes = u64::from_le_bytes(hdr[16..24].try_into().unwrap());

    Ok(Some(SfxFooter {
        payload_offset,
        file_count,
        dir_count,
        total_uncompressed_bytes,
    }))
}

/// Computes the default extraction folder next to an SFX `.exe`: `<exe_dir>/<exe_stem>`.
pub fn default_sfx_extract_dir(exe_path: &Path) -> PathBuf {
    let parent = exe_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let stem = exe_path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("SuperCopy_Extracted");
    parent.join(stem)
}

/// Packages `sources` into a Self-Hosting SFX executable at `output_exe`.
///
/// - When `stub_exe` is `None`, clones `std::env::current_exe()`.
/// - If the stub itself already has an `SCPYSFX!` tail, only the clean executable prefix up to
///   `old_footer.payload_offset` is copied so repacking never nests payloads.
/// - Uses `ntdll.dll` **LZNT1** compression with Smart Skip so SFX binaries created on Windows 11
///   extract cleanly on Windows 7 SP1 through Windows 11 with zero external dependencies.
pub fn create_sfx_executable(
    sources: &[PathBuf],
    output_exe: &Path,
    stub_exe: Option<&Path>,
    skip_build_caches: bool,
    on_progress: &mut dyn FnMut(SfxProgress),
) -> Result<SfxPackSummary, String> {
    if sources.is_empty() {
        return Err("No source files or folders specified for SFX packaging".to_string());
    }

    let resolved_stub = match stub_exe {
        Some(p) => p.to_path_buf(),
        None => std::env::current_exe()
            .map_err(|e| format!("Failed to resolve current executable path: {e}"))?,
    };
    if !resolved_stub.exists() {
        return Err(format!(
            "SFX stub executable does not exist: {}",
            resolved_stub.display()
        ));
    }

    // Collect entries lexicographically for NTFS MFT locality on extraction.
    let mut entries = collect_sfx_entries(sources, skip_build_caches)?;
    entries.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    if entries.is_empty() {
        return Err("No files or directories found to pack into SFX".to_string());
    }

    let file_count = entries.iter().filter(|e| !e.is_dir).count();
    let dir_count = entries.iter().filter(|e| e.is_dir).count();
    if file_count > u32::MAX as usize || dir_count > u32::MAX as usize {
        return Err("Too many entries for SFX header".to_string());
    }
    let total_uncompressed_bytes: u64 = entries.iter().map(|e| e.size).sum();

    // Determine exact stub length (stripping any previous SFX payload if repacking).
    let stub_meta_len = fs::metadata(&resolved_stub)
        .map_err(|e| format!("Failed to stat stub {}: {e}", resolved_stub.display()))?
        .len();
    let stub_bytes = match detect_sfx_footer(&resolved_stub)? {
        Some(existing) => existing.payload_offset,
        None => stub_meta_len,
    };

    if let Some(parent) = output_exe.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create output directory: {e}"))?;
        }
    }

    let out_file = File::create(output_exe)
        .map_err(|e| format!("Failed to create SFX output {}: {e}", output_exe.display()))?;
    let mut writer = BufWriter::with_capacity(256 * 1024, out_file);

    // 1. Copy stub bytes in 256 KiB chunks.
    {
        let mut stub_reader = BufReader::with_capacity(
            256 * 1024,
            File::open(&resolved_stub)
                .map_err(|e| format!("Failed to open stub {}: {e}", resolved_stub.display()))?,
        );
        let mut copy_buf = vec![0u8; 256 * 1024];
        let mut remaining = stub_bytes;
        while remaining > 0 {
            let to_read = (remaining as usize).min(copy_buf.len());
            let n = stub_reader
                .read(&mut copy_buf[..to_read])
                .map_err(|e| format!("Failed reading stub bytes: {e}"))?;
            if n == 0 {
                return Err("Unexpected EOF while copying stub executable".to_string());
            }
            writer
                .write_all(&copy_buf[..n])
                .map_err(|e| format!("Failed writing stub bytes: {e}"))?;
            remaining -= n as u64;
        }
    }

    let payload_offset = stub_bytes;
    let mut payload_bytes_written: u64 = 0;

    // 2. Write inner SFX stream header (24 bytes).
    let mut hdr = [0u8; 24];
    hdr[0..8].copy_from_slice(SFX_STREAM_MAGIC);
    hdr[8..12].copy_from_slice(&(file_count as u32).to_le_bytes());
    hdr[12..16].copy_from_slice(&(dir_count as u32).to_le_bytes());
    hdr[16..24].copy_from_slice(&total_uncompressed_bytes.to_le_bytes());
    writer
        .write_all(&hdr)
        .map_err(|e| format!("Failed writing SFX stream header: {e}"))?;
    payload_bytes_written += hdr.len() as u64;

    // 3. Stream entries with ntdll LZNT1 Smart-Skip compression + per-file SHA-256.
    let mut compressor = NtdllCompressor::new();
    let mut chunk_buf = vec![0u8; SFX_CHUNK_BYTES];
    let mut comp_buf = Vec::new();
    let mut files_done: u64 = 0;
    let mut bytes_done: u64 = 0;

    for entry in &entries {
        let rel_bytes = entry.rel_path.as_bytes();
        if rel_bytes.len() > SFX_MAX_PATH_BYTES || rel_bytes.len() > u16::MAX as usize {
            return Err(format!("Path too long for SFX archive: {}", entry.rel_path));
        }

        let kind: u8 = if entry.is_dir { 1 } else { 0 };
        writer
            .write_all(&[kind])
            .and_then(|_| writer.write_all(&(rel_bytes.len() as u16).to_le_bytes()))
            .and_then(|_| writer.write_all(rel_bytes))
            .and_then(|_| writer.write_all(&entry.mtime_100ns.to_le_bytes()))
            .and_then(|_| writer.write_all(&entry.size.to_le_bytes()))
            .map_err(|e| format!("Failed writing SFX entry header for {}: {e}", entry.rel_path))?;
        payload_bytes_written += 1 + 2 + rel_bytes.len() as u64 + 8 + 8;

        if entry.is_dir {
            continue;
        }

        let skip_comp = should_skip_extension(&entry.abs_path);
        let mut src = File::open(&entry.abs_path)
            .map_err(|e| format!("Failed to open source file {}: {e}", entry.abs_path.display()))?;
        let mut hasher = CngSha256::new()?;
        let mut remaining = entry.size;

        while remaining > 0 {
            let want = (remaining as usize).min(chunk_buf.len());
            let mut filled = 0usize;
            while filled < want {
                let n = src
                    .read(&mut chunk_buf[filled..want])
                    .map_err(|e| format!("Read failed on {}: {e}", entry.abs_path.display()))?;
                if n == 0 {
                    return Err(format!(
                        "Source file shrank during SFX packing: {}",
                        entry.abs_path.display()
                    ));
                }
                filled += n;
            }
            let raw_slice = &chunk_buf[..filled];
            hasher.update(raw_slice)?;

            // Use universal Win7 SP1+ LZNT1 if compressible by >= 12%, else store raw.
            let (flag, payload_slice): (CompressionFlag, &[u8]) = if !skip_comp && filled >= 128 {
                let max_keep = (filled as u64 * (100 - DEFAULT_MIN_SAVINGS_PCT as u64)) / 100;
                if compressor
                    .compress_with_flag(CompressionFlag::Lznt1, raw_slice, &mut comp_buf)
                    .unwrap_or(false)
                    && (comp_buf.len() as u64) <= max_keep
                {
                    (CompressionFlag::Lznt1, comp_buf.as_slice())
                } else {
                    (CompressionFlag::Raw, raw_slice)
                }
            } else {
                (CompressionFlag::Raw, raw_slice)
            };

            let mut chdr = [0u8; 9];
            chdr[0..4].copy_from_slice(&(filled as u32).to_le_bytes());
            chdr[4..8].copy_from_slice(&(payload_slice.len() as u32).to_le_bytes());
            chdr[8] = flag as u8;
            writer
                .write_all(&chdr)
                .and_then(|_| writer.write_all(payload_slice))
                .map_err(|e| format!("Failed writing SFX chunk for {}: {e}", entry.rel_path))?;
            payload_bytes_written += 9 + payload_slice.len() as u64;

            remaining -= filled as u64;
            bytes_done += filled as u64;
            on_progress(SfxProgress {
                current_item: entry.rel_path.clone(),
                files_done,
                total_files: file_count as u64,
                bytes_done,
                total_bytes: total_uncompressed_bytes,
            });
        }

        let digest = hasher.finalize()?;
        writer
            .write_all(&digest)
            .map_err(|e| format!("Failed writing SHA-256 digest for {}: {e}", entry.rel_path))?;
        payload_bytes_written += 32;

        files_done += 1;
        on_progress(SfxProgress {
            current_item: entry.rel_path.clone(),
            files_done,
            total_files: file_count as u64,
            bytes_done,
            total_bytes: total_uncompressed_bytes,
        });
    }

    // 4. Write exact 16-byte footer: [payload_offset: u64 LE][b"SCPYSFX!"].
    let mut footer = [0u8; 16];
    footer[0..8].copy_from_slice(&payload_offset.to_le_bytes());
    footer[8..16].copy_from_slice(SFX_FOOTER_MAGIC);
    writer
        .write_all(&footer)
        .map_err(|e| format!("Failed writing SFX footer: {e}"))?;
    writer
        .flush()
        .map_err(|e| format!("Failed flushing SFX output: {e}"))?;

    let total_output_bytes = payload_offset + payload_bytes_written + SFX_FOOTER_LEN;
    Ok(SfxPackSummary {
        stub_bytes,
        files_packed: file_count as u64,
        dirs_packed: dir_count as u64,
        uncompressed_bytes: total_uncompressed_bytes,
        compressed_payload_bytes: payload_bytes_written,
        total_output_bytes,
    })
}

/// Extracts a Self-Hosting SFX executable into `dest_dir` with full path-traversal protection
/// and per-file SHA-256 verification.
pub fn extract_sfx_executable(
    exe_path: &Path,
    dest_dir: &Path,
    cancel: Option<&AtomicBool>,
    on_progress: &mut dyn FnMut(SfxProgress),
) -> Result<SfxExtractSummary, String> {
    let footer = detect_sfx_footer(exe_path)?
        .ok_or_else(|| format!("Not a valid SCPYSFX! archive: {}", exe_path.display()))?;

    fs::create_dir_all(dest_dir)
        .map_err(|e| format!("Failed to create destination {}: {e}", dest_dir.display()))?;

    let mut file = BufReader::with_capacity(
        256 * 1024,
        File::open(exe_path)
            .map_err(|e| format!("Failed to open SFX archive {}: {e}", exe_path.display()))?,
    );
    file.seek(SeekFrom::Start(footer.payload_offset + 24))
        .map_err(|e| format!("Failed seeking to SFX entries: {e}"))?;

    let total_entries = footer.file_count as u64 + footer.dir_count as u64;
    let mut dir_cache: HashSet<PathBuf> = HashSet::new();
    let mut files_extracted: u64 = 0;
    let mut dirs_created: u64 = 0;
    let mut bytes_extracted: u64 = 0;

    for _ in 0..total_entries {
        if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
            return Err("SFX extraction cancelled".to_string());
        }

        let mut kind_buf = [0u8; 1];
        file.read_exact(&mut kind_buf)
            .map_err(|e| format!("Truncated SFX entry kind: {e}"))?;
        let kind = kind_buf[0];

        let mut path_len_buf = [0u8; 2];
        file.read_exact(&mut path_len_buf)
            .map_err(|e| format!("Truncated SFX path length: {e}"))?;
        let path_len = u16::from_le_bytes(path_len_buf) as usize;
        if path_len == 0 || path_len > SFX_MAX_PATH_BYTES {
            return Err(format!("Invalid SFX entry path length: {path_len}"));
        }

        let mut rel_raw = vec![0u8; path_len];
        file.read_exact(&mut rel_raw)
            .map_err(|e| format!("Truncated SFX entry path: {e}"))?;
        let rel_path = String::from_utf8(rel_raw)
            .map_err(|_| "Invalid UTF-8 path in SFX archive".to_string())?;

        let mut meta_buf = [0u8; 16];
        file.read_exact(&mut meta_buf)
            .map_err(|e| format!("Truncated SFX entry metadata: {e}"))?;
        let mtime_100ns = u64::from_le_bytes(meta_buf[0..8].try_into().unwrap());
        let expected_size = u64::from_le_bytes(meta_buf[8..16].try_into().unwrap());

        // Strict path traversal & reserved Windows device-name guard.
        let target = resolve_safe_destination_path(dest_dir, &rel_path)?;

        if kind == 1 {
            if dir_cache.insert(target.clone()) {
                fs::create_dir_all(&target)
                    .map_err(|e| format!("Failed creating dir {}: {e}", target.display()))?;
                dirs_created += 1;
            }
            continue;
        }
        if kind != 0 {
            return Err(format!("Unknown SFX entry kind: {kind}"));
        }

        if let Some(parent) = target.parent() {
            if dir_cache.insert(parent.to_path_buf()) {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("Failed creating parent dir {}: {e}", parent.display()))?;
            }
        }

        let out_file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&target)
            .map_err(|e| format!("Failed creating output file {}: {e}", target.display()))?;
        let mut out_writer = BufWriter::with_capacity(256 * 1024, out_file);
        let mut hasher = CngSha256::new()?;
        let mut written_for_file: u64 = 0;

        while written_for_file < expected_size {
            if cancel.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false) {
                drop(out_writer);
                let _ = fs::remove_file(&target);
                return Err("SFX extraction cancelled".to_string());
            }

            let mut chdr = [0u8; 9];
            file.read_exact(&mut chdr)
                .map_err(|e| format!("Truncated SFX chunk header on {rel_path}: {e}"))?;
            let raw_len = u32::from_le_bytes(chdr[0..4].try_into().unwrap()) as usize;
            let stored_len = u32::from_le_bytes(chdr[4..8].try_into().unwrap()) as usize;
            let flag = CompressionFlag::from_u8(chdr[8])?;

            if raw_len == 0
                || raw_len > SFX_MAX_CHUNK_BYTES
                || stored_len == 0
                || stored_len > SFX_MAX_CHUNK_BYTES
                || written_for_file + raw_len as u64 > expected_size
            {
                return Err(format!("Corrupt SFX chunk bounds on {rel_path}"));
            }

            let mut stored = vec![0u8; stored_len];
            file.read_exact(&mut stored)
                .map_err(|e| format!("Truncated SFX chunk payload on {rel_path}: {e}"))?;
            let decoded = decompress_buffer(flag, &stored, raw_len)?;
            hasher.update(&decoded)?;
            out_writer
                .write_all(&decoded)
                .map_err(|e| format!("Write failed on {}: {e}", target.display()))?;

            written_for_file += raw_len as u64;
            bytes_extracted += raw_len as u64;
            on_progress(SfxProgress {
                current_item: rel_path.clone(),
                files_done: files_extracted,
                total_files: footer.file_count as u64,
                bytes_done: bytes_extracted,
                total_bytes: footer.total_uncompressed_bytes,
            });
        }

        let mut expected_sha = [0u8; 32];
        file.read_exact(&mut expected_sha)
            .map_err(|e| format!("Truncated SFX SHA-256 digest on {rel_path}: {e}"))?;
        let actual_sha = hasher.finalize()?;
        if actual_sha != expected_sha {
            drop(out_writer);
            let _ = fs::remove_file(&target);
            return Err(format!("SHA-256 verification failed for {rel_path}"));
        }

        out_writer
            .flush()
            .map_err(|e| format!("Flush failed on {}: {e}", target.display()))?;
        drop(out_writer);
        if mtime_100ns > 0 {
            apply_file_mtime_100ns(&target, mtime_100ns);
        }

        files_extracted += 1;
        on_progress(SfxProgress {
            current_item: rel_path,
            files_done: files_extracted,
            total_files: footer.file_count as u64,
            bytes_done: bytes_extracted,
            total_bytes: footer.total_uncompressed_bytes,
        });
    }

    Ok(SfxExtractSummary {
        files_extracted,
        dirs_created,
        bytes_extracted,
    })
}

fn collect_sfx_entries(
    sources: &[PathBuf],
    skip_build_caches: bool,
) -> Result<Vec<CollectedEntry>, String> {
    let mut out = Vec::new();
    for src in sources {
        if !src.exists() {
            return Err(format!("Source path does not exist: {}", src.display()));
        }
        let root_name = src
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| !n.is_empty())
            .ok_or_else(|| format!("Invalid source name: {}", src.display()))?;

        if src.is_file() {
            let meta = fs::metadata(src)
                .map_err(|e| format!("Failed to stat {}: {e}", src.display()))?;
            let rel = sanitize_relative_path(root_name)?
                .to_string_lossy()
                .replace('\\', "/");
            out.push(CollectedEntry {
                rel_path: rel,
                abs_path: src.clone(),
                is_dir: false,
                size: meta.len(),
                mtime_100ns: metadata_mtime_100ns(&meta),
            });
        } else if src.is_dir() {
            walk_sfx_dir(src, root_name, skip_build_caches, &mut out)?;
        }
    }
    Ok(out)
}

fn walk_sfx_dir(
    dir: &Path,
    prefix: &str,
    skip_build_caches: bool,
    out: &mut Vec<CollectedEntry>,
) -> Result<(), String> {
    let clean_prefix = sanitize_relative_path(prefix)?
        .to_string_lossy()
        .replace('\\', "/");
    let meta = fs::metadata(dir).map_err(|e| format!("Failed to stat {}: {e}", dir.display()))?;
    out.push(CollectedEntry {
        rel_path: clean_prefix.clone(),
        abs_path: dir.to_path_buf(),
        is_dir: true,
        size: 0,
        mtime_100ns: metadata_mtime_100ns(&meta),
    });

    let mut children: Vec<PathBuf> = fs::read_dir(dir)
        .map_err(|e| format!("Failed reading dir {}: {e}", dir.display()))?
        .filter_map(|e| e.ok().map(|d| d.path()))
        .collect();
    children.sort();

    for child in children {
        let Some(name) = child.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if skip_build_caches
            && child.is_dir()
            && BUILD_CACHE_DIRS
                .iter()
                .any(|skip| name.eq_ignore_ascii_case(skip))
        {
            continue;
        }
        let child_rel = format!("{clean_prefix}/{name}");
        if child.is_dir() {
            walk_sfx_dir(&child, &child_rel, skip_build_caches, out)?;
        } else if child.is_file() {
            let cmeta = fs::metadata(&child)
                .map_err(|e| format!("Failed to stat {}: {e}", child.display()))?;
            let sanitized = sanitize_relative_path(&child_rel)?
                .to_string_lossy()
                .replace('\\', "/");
            out.push(CollectedEntry {
                rel_path: sanitized,
                abs_path: child,
                is_dir: false,
                size: cmeta.len(),
                mtime_100ns: metadata_mtime_100ns(&cmeta),
            });
        }
    }
    Ok(())
}

fn metadata_mtime_100ns(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| {
            // Convert Unix epoch duration to Windows FILETIME (100ns ticks since 1601-01-01).
            const WINDOWS_TICK_OFFSET: u64 = 116_444_736_000_000_000;
            d.as_secs()
                .saturating_mul(10_000_000)
                .saturating_add((d.subsec_nanos() / 100) as u64)
                .saturating_add(WINDOWS_TICK_OFFSET)
        })
        .unwrap_or(0)
}

fn apply_file_mtime_100ns(path: &Path, filetime_100ns: u64) {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, FILETIME};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, SetFileTime, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE,
        FILE_WRITE_ATTRIBUTES, OPEN_EXISTING,
    };

    let wide = to_wide(&path.to_string_lossy());
    unsafe {
        if let Ok(handle) = CreateFileW(
            PCWSTR::from_raw(wide.as_ptr()),
            FILE_WRITE_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        ) {
            let ft = FILETIME {
                dwLowDateTime: (filetime_100ns & 0xFFFF_FFFF) as u32,
                dwHighDateTime: (filetime_100ns >> 32) as u32,
            };
            let _ = SetFileTime(handle, None, None, Some(&ft));
            let _ = CloseHandle(handle);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "supercopy_sfx_{label}_{}_{nanos}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn sfx_pack_detect_extract_and_repack_without_nesting() {
        let root = temp_dir("roundtrip");
        let src_dir = root.join("MyProject");
        fs::create_dir_all(src_dir.join("nested\\deep")).unwrap();
        fs::create_dir_all(src_dir.join("empty_dir")).unwrap();
        fs::create_dir_all(src_dir.join("node_modules\\pkg")).unwrap();

        let compressible = b"SuperCopy Self-Hosting SFX compressible source text line.\n".repeat(400);
        let incompressible: Vec<u8> = (0..2048u32)
            .map(|i| ((i.wrapping_mul(1_664_525).wrapping_add(1_013_904_223)) >> 16) as u8)
            .collect();

        fs::write(src_dir.join("readme.txt"), &compressible).unwrap();
        fs::write(src_dir.join("nested\\deep\\random.zip"), &incompressible).unwrap();
        fs::write(src_dir.join("nested\\zero.bin"), b"").unwrap();
        fs::write(src_dir.join("node_modules\\pkg\\skip.js"), b"ignored").unwrap();

        let fake_stub = root.join("stub.exe");
        let stub_bytes = b"MZ_FAKE_SUPERCOPY_STUB_BINARY_PAYLOAD".repeat(64);
        fs::write(&fake_stub, &stub_bytes).unwrap();
        assert!(detect_sfx_footer(&fake_stub).unwrap().is_none());

        let out_sfx = root.join("Project_Package.exe");
        let mut progress_events = 0usize;
        let summary = create_sfx_executable(
            &[src_dir.clone()],
            &out_sfx,
            Some(&fake_stub),
            true,
            &mut |_| progress_events += 1,
        )
        .expect("pack SFX");
        assert_eq!(summary.stub_bytes, stub_bytes.len() as u64);
        assert_eq!(summary.files_packed, 3);
        assert!(progress_events >= 3);
        assert!(summary.compressed_payload_bytes < summary.uncompressed_bytes);

        let footer = detect_sfx_footer(&out_sfx)
            .expect("detect footer")
            .expect("must detect SCPYSFX!");
        assert_eq!(footer.payload_offset, stub_bytes.len() as u64);
        assert_eq!(footer.file_count, 3);

        let extract_dir = root.join("extracted");
        let ext = extract_sfx_executable(&out_sfx, &extract_dir, None, &mut |_| {})
            .expect("extract SFX");
        assert_eq!(ext.files_extracted, 3);
        assert_eq!(
            fs::read(extract_dir.join("MyProject\\readme.txt")).unwrap(),
            compressible
        );
        assert_eq!(
            fs::read(extract_dir.join("MyProject\\nested\\deep\\random.zip")).unwrap(),
            incompressible
        );
        assert_eq!(
            fs::read(extract_dir.join("MyProject\\nested\\zero.bin")).unwrap(),
            b""
        );
        assert!(extract_dir.join("MyProject\\empty_dir").is_dir());
        assert!(!extract_dir.join("MyProject\\node_modules").exists());

        // Repacking using an existing SFX as the stub must strip the old tail (no nesting!).
        let repacked = root.join("Repacked.exe");
        let single_file = root.join("solo.txt");
        fs::write(&single_file, b"hello repacked").unwrap();
        let rep_summary = create_sfx_executable(
            &[single_file],
            &repacked,
            Some(&out_sfx),
            false,
            &mut |_| {},
        )
        .expect("repack SFX");
        assert_eq!(rep_summary.stub_bytes, stub_bytes.len() as u64);
        assert_eq!(rep_summary.files_packed, 1);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn sfx_rejects_corrupted_payload_sha256() {
        let root = temp_dir("corrupt");
        let src = root.join("note.txt");
        fs::write(&src, b"Integrity protected content 1234567890".repeat(32)).unwrap();
        let stub = root.join("stub.exe");
        fs::write(&stub, vec![0x4Du8; 1024]).unwrap();

        let sfx = root.join("tampered.exe");
        create_sfx_executable(&[src], &sfx, Some(&stub), false, &mut |_| {}).unwrap();

        // Flip a byte inside the compressed payload before the 16-byte footer.
        let mut bytes = fs::read(&sfx).unwrap();
        let tamper_idx = bytes.len() - 25;
        bytes[tamper_idx] ^= 0xFF;
        fs::write(&sfx, &bytes).unwrap();

        let out = root.join("out");
        let err = extract_sfx_executable(&sfx, &out, None, &mut |_| {})
            .expect_err("tampered SFX must fail SHA-256 verification");
        assert!(err.contains("SHA-256") || err.contains("Decompress") || err.contains("Corrupt"));

        let _ = fs::remove_dir_all(&root);
    }
}
