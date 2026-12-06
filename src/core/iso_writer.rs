//! Pure-Rust ISO 9660 + Joliet Level 3 Virtual Optical Disc (`.iso`) Packager — Tier 2 Feature T2-3.
//!
//! Zero external crates, zero admin privileges required. Generates standard 2048-byte-sector
//! `.iso` images with:
//! - Primary Volume Descriptor (PVD, Sector 16) with deterministic unique ISO-9660 names
//! - Joliet Level 3 Supplementary Volume Descriptor (SVD, Sector 17, `%/E` UCS-2BE) so Windows 8/10/11
//!   native double-click mounting displays full Unicode / Chinese / mixed-case long filenames
//! - L-Path & M-Path Tables for both ISO 9660 and Joliet trees
//! - Sector-boundary-aligned Directory Extents and ISO-9660 Level 3 multi-extent support for files > 4 GiB
//! - Streaming 256 KiB disk reads (zero full-file RAM buffering)
//! - Built-in pure-Rust ISO/Joliet inspector & reader for verification.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::net_transfer::small_file_batch::BUILD_CACHE_DIRS;

/// Standard ISO 9660 logical sector size (2048 bytes).
pub const ISO_SECTOR_SIZE: usize = 2048;
/// Maximum single extent length for ISO 9660 Level 3 multi-extent splitting (4 GiB - 2048 B).
const MAX_SINGLE_EXTENT_BYTES: u64 = 0xFFFF_F800;

/// Options controlling `.iso` image generation.
#[derive(Debug, Clone)]
pub struct IsoOptions {
    /// Volume label shown in Windows Explorer when mounted (default `"SUPERCOPY"`).
    pub volume_label: String,
    /// When `true`, skips common build-cache directories (`node_modules`, `target`, `.vs`, etc.).
    pub skip_build_caches: bool,
}

impl Default for IsoOptions {
    fn default() -> Self {
        Self {
            volume_label: "SUPERCOPY".to_string(),
            skip_build_caches: false,
        }
    }
}

/// Summary returned by [`create_iso_image`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IsoWriteSummary {
    pub files_written: u64,
    pub directories_written: u64,
    pub total_file_bytes: u64,
    pub iso_bytes: u64,
    pub total_sectors: u32,
}

/// One file entry discovered by [`inspect_iso_image`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IsoInspectedFile {
    pub path: String,
    pub size: u64,
    pub extents: Vec<(u32, u32)>,
}

/// Report returned by [`inspect_iso_image`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IsoInspectReport {
    pub volume_label_iso: String,
    pub volume_label_joliet: String,
    pub volume_sectors: u32,
    pub has_joliet_level3: bool,
    pub files: Vec<IsoInspectedFile>,
}

#[derive(Debug, Clone)]
struct IsoFileNode {
    abs_path: PathBuf,
    size: u64,
    mtime_utc: [u8; 7],
    iso_ident: Vec<u8>,    // e.g. b"README.TXT;1"
    joliet_ident: Vec<u8>, // UTF-16BE ending in ";1"
    first_lba: u32,
}

#[derive(Debug, Clone)]
struct IsoDirNode {
    parent_idx: usize,
    iso_ident: Vec<u8>,    // empty for root, uppercase ASCII for subdirs
    joliet_ident: Vec<u8>, // empty for root, UTF-16BE for subdirs
    mtime_utc: [u8; 7],
    child_dirs: Vec<usize>,
    files: Vec<IsoFileNode>,
    iso_lba: u32,
    iso_size: u32,
    joliet_lba: u32,
    joliet_size: u32,
}

/// Packages one or more source files/directories into a mountable ISO 9660 + Joliet `.iso` image.
pub fn create_iso_image(
    sources: &[PathBuf],
    output_iso: &Path,
    options: &IsoOptions,
    on_progress: &mut dyn FnMut(u64, u64),
) -> Result<IsoWriteSummary, String> {
    if sources.is_empty() {
        return Err("No source files or folders specified for ISO packaging".to_string());
    }

    let now_rec = system_time_to_dir_date(SystemTime::now());
    let mut dirs = build_bfs_directory_tree(sources, options.skip_build_caches, now_rec)?;
    if dirs.len() > u16::MAX as usize {
        return Err("ISO 9660 path table supports at most 65535 directories".to_string());
    }

    let total_files: u64 = dirs.iter().map(|d| d.files.len() as u64).sum();
    let total_file_bytes: u64 = dirs
        .iter()
        .flat_map(|d| d.files.iter())
        .map(|f| f.size)
        .sum();

    // Pass 1: Measure exact sector sizes for every ISO and Joliet directory extent.
    for i in 0..dirs.len() {
        let iso_sz = measure_dir_extent(&dirs, i, false);
        let jol_sz = measure_dir_extent(&dirs, i, true);
        dirs[i].iso_size = iso_sz;
        dirs[i].joliet_size = jol_sz;
    }

    // Measure Path Tables (both L and M have identical byte lengths).
    let iso_pt_len = measure_path_table(&dirs, false);
    let jol_pt_len = measure_path_table(&dirs, true);
    let iso_pt_sectors = bytes_to_sectors(iso_pt_len as u64);
    let jol_pt_sectors = bytes_to_sectors(jol_pt_len as u64);

    // Assign exact LBAs:
    //   0..16  System Area (zeros)
    //   16     Primary Volume Descriptor (PVD)
    //   17     Joliet Supplementary Volume Descriptor (SVD)
    //   18     Volume Descriptor Set Terminator (VDST)
    //   19..   Path Tables -> ISO Dirs -> Joliet Dirs -> File Data Extents
    let mut next_lba: u32 = 19;
    let iso_l_pt_lba = next_lba;
    next_lba = next_lba
        .checked_add(iso_pt_sectors)
        .ok_or_else(|| "ISO sector overflow".to_string())?;
    let iso_m_pt_lba = next_lba;
    next_lba = next_lba
        .checked_add(iso_pt_sectors)
        .ok_or_else(|| "ISO sector overflow".to_string())?;
    let jol_l_pt_lba = next_lba;
    next_lba = next_lba
        .checked_add(jol_pt_sectors)
        .ok_or_else(|| "ISO sector overflow".to_string())?;
    let jol_m_pt_lba = next_lba;
    next_lba = next_lba
        .checked_add(jol_pt_sectors)
        .ok_or_else(|| "ISO sector overflow".to_string())?;

    for dir in &mut dirs {
        dir.iso_lba = next_lba;
        next_lba = next_lba
            .checked_add(bytes_to_sectors(dir.iso_size as u64))
            .ok_or_else(|| "ISO sector overflow".to_string())?;
    }
    for dir in &mut dirs {
        dir.joliet_lba = next_lba;
        next_lba = next_lba
            .checked_add(bytes_to_sectors(dir.joliet_size as u64))
            .ok_or_else(|| "ISO sector overflow".to_string())?;
    }
    for dir in &mut dirs {
        for f in &mut dir.files {
            if f.size == 0 {
                f.first_lba = 0;
            } else {
                f.first_lba = next_lba;
                let sectors = bytes_to_sectors(f.size);
                next_lba = next_lba
                    .checked_add(sectors)
                    .ok_or_else(|| "ISO volume exceeds 4 GiB sector address space".to_string())?;
            }
        }
    }
    let total_sectors = next_lba;

    if let Some(parent) = output_iso.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed creating ISO output directory: {e}"))?;
        }
    }
    let out_file = File::create(output_iso)
        .map_err(|e| format!("Failed creating ISO image {}: {e}", output_iso.display()))?;
    let mut writer = BufWriter::with_capacity(256 * 1024, out_file);

    // 1. Sectors 0..16: System Area (32 KiB zeros).
    let zero_sector = [0u8; ISO_SECTOR_SIZE];
    for _ in 0..16 {
        writer
            .write_all(&zero_sector)
            .map_err(|e| format!("Failed writing ISO system area: {e}"))?;
    }

    // 2. Sector 16: Primary Volume Descriptor (PVD).
    let pvd = build_volume_descriptor(
        1,
        &options.volume_label,
        total_sectors,
        iso_pt_len as u32,
        iso_l_pt_lba,
        iso_m_pt_lba,
        &dirs[0],
        false,
    );
    writer
        .write_all(&pvd)
        .map_err(|e| format!("Failed writing PVD: {e}"))?;

    // 3. Sector 17: Joliet Level 3 Supplementary Volume Descriptor (SVD).
    let svd = build_volume_descriptor(
        2,
        &options.volume_label,
        total_sectors,
        jol_pt_len as u32,
        jol_l_pt_lba,
        jol_m_pt_lba,
        &dirs[0],
        true,
    );
    writer
        .write_all(&svd)
        .map_err(|e| format!("Failed writing Joliet SVD: {e}"))?;

    // 4. Sector 18: Volume Descriptor Set Terminator (VDST).
    let mut vdst = [0u8; ISO_SECTOR_SIZE];
    vdst[0] = 255;
    vdst[1..6].copy_from_slice(b"CD001");
    vdst[6] = 1;
    writer
        .write_all(&vdst)
        .map_err(|e| format!("Failed writing VDST: {e}"))?;

    // 5. Path tables (ISO L, ISO M, Joliet L, Joliet M).
    for (joliet, big_endian) in [(false, false), (false, true), (true, false), (true, true)] {
        let pt = build_path_table(&dirs, joliet, big_endian);
        writer
            .write_all(&pt)
            .map_err(|e| format!("Failed writing ISO path table: {e}"))?;
        write_sector_padding(&mut writer, pt.len())?;
    }

    // 6. ISO 9660 directory extents.
    for i in 0..dirs.len() {
        let extent = build_dir_extent(&dirs, i, false);
        debug_assert_eq!(extent.len() as u32, dirs[i].iso_size);
        writer
            .write_all(&extent)
            .map_err(|e| format!("Failed writing ISO directory extent: {e}"))?;
    }

    // 7. Joliet directory extents.
    for i in 0..dirs.len() {
        let extent = build_dir_extent(&dirs, i, true);
        debug_assert_eq!(extent.len() as u32, dirs[i].joliet_size);
        writer
            .write_all(&extent)
            .map_err(|e| format!("Failed writing Joliet directory extent: {e}"))?;
    }

    // 8. Stream file data extents directly from disk in 256 KiB chunks.
    let mut copy_buf = vec![0u8; 256 * 1024];
    let mut bytes_written_total: u64 = 0;
    for dir in &dirs {
        for f in &dir.files {
            if f.size == 0 {
                continue;
            }
            let mut src = BufReader::with_capacity(
                256 * 1024,
                File::open(&f.abs_path)
                    .map_err(|e| format!("Failed opening {}: {e}", f.abs_path.display()))?,
            );
            let mut rem = f.size;
            while rem > 0 {
                let want = (rem as usize).min(copy_buf.len());
                let n = src
                    .read(&mut copy_buf[..want])
                    .map_err(|e| format!("Read failed on {}: {e}", f.abs_path.display()))?;
                if n == 0 {
                    return Err(format!(
                        "Source file shrank during ISO packaging: {}",
                        f.abs_path.display()
                    ));
                }
                writer
                    .write_all(&copy_buf[..n])
                    .map_err(|e| format!("Write failed on ISO image: {e}"))?;
                rem -= n as u64;
                bytes_written_total += n as u64;
                on_progress(bytes_written_total, total_file_bytes);
            }
            let tail = (f.size % ISO_SECTOR_SIZE as u64) as usize;
            if tail != 0 {
                writer
                    .write_all(&zero_sector[..ISO_SECTOR_SIZE - tail])
                    .map_err(|e| format!("Failed writing sector padding: {e}"))?;
            }
        }
    }

    writer
        .flush()
        .map_err(|e| format!("Failed flushing ISO image: {e}"))?;

    Ok(IsoWriteSummary {
        files_written: total_files,
        directories_written: dirs.len().saturating_sub(1) as u64,
        total_file_bytes,
        iso_bytes: total_sectors as u64 * ISO_SECTOR_SIZE as u64,
        total_sectors,
    })
}

/// Inspects an `.iso` file by parsing its PVD and Joliet Level 3 SVD and enumerating all files.
pub fn inspect_iso_image(iso_path: &Path) -> Result<IsoInspectReport, String> {
    let mut file = File::open(iso_path)
        .map_err(|e| format!("Failed opening ISO {}: {e}", iso_path.display()))?;

    let mut pvd = [0u8; ISO_SECTOR_SIZE];
    file.seek(SeekFrom::Start(16 * ISO_SECTOR_SIZE as u64))
        .and_then(|_| file.read_exact(&mut pvd))
        .map_err(|e| format!("Failed reading PVD: {e}"))?;
    if pvd[0] != 1 || &pvd[1..6] != b"CD001" {
        return Err("Missing valid ISO 9660 Primary Volume Descriptor".to_string());
    }
    let volume_label_iso = String::from_utf8_lossy(&pvd[40..72]).trim().to_string();
    let volume_sectors = u32::from_le_bytes(pvd[80..84].try_into().unwrap());

    // Scan subsequent volume descriptors until VDST (255) for Joliet SVD (type 2).
    let mut joliet_root: Option<(u32, u32)> = None;
    let mut volume_label_joliet = String::new();
    let mut has_joliet_level3 = false;
    let mut sector_idx = 17u64;
    loop {
        let mut vd = [0u8; ISO_SECTOR_SIZE];
        file.seek(SeekFrom::Start(sector_idx * ISO_SECTOR_SIZE as u64))
            .and_then(|_| file.read_exact(&mut vd))
            .map_err(|e| format!("Failed reading volume descriptor {sector_idx}: {e}"))?;
        if &vd[1..6] != b"CD001" {
            return Err(format!("Invalid volume descriptor magic at sector {sector_idx}"));
        }
        if vd[0] == 255 {
            break;
        }
        if vd[0] == 2 && (&vd[88..91] == b"%/E" || &vd[88..91] == b"%/@" || &vd[88..91] == b"%/C")
        {
            has_joliet_level3 = &vd[88..91] == b"%/E";
            volume_label_joliet = decode_utf16be(&vd[40..72]).trim().to_string();
            let root_lba = u32::from_le_bytes(vd[156 + 2..156 + 6].try_into().unwrap());
            let root_len = u32::from_le_bytes(vd[156 + 10..156 + 14].try_into().unwrap());
            joliet_root = Some((root_lba, root_len));
        }
        sector_idx += 1;
        if sector_idx > 64 {
            return Err("Volume descriptor terminator not found".to_string());
        }
    }

    let (root_lba, root_len, use_joliet) = match joliet_root {
        Some((lba, len)) => (lba, len, true),
        None => (
            u32::from_le_bytes(pvd[156 + 2..156 + 6].try_into().unwrap()),
            u32::from_le_bytes(pvd[156 + 10..156 + 14].try_into().unwrap()),
            false,
        ),
    };

    let mut files = Vec::new();
    walk_iso_reader_dir(&mut file, root_lba, root_len, "", use_joliet, &mut files)?;

    Ok(IsoInspectReport {
        volume_label_iso,
        volume_label_joliet,
        volume_sectors,
        has_joliet_level3,
        files,
    })
}

/// Reads back the complete byte contents of a file at `rel_path` (using `/` separators) from an `.iso`.
pub fn read_iso_file(iso_path: &Path, rel_path: &str) -> Result<Vec<u8>, String> {
    let norm = rel_path.replace('\\', "/");
    let norm = norm.trim_start_matches('/');
    let report = inspect_iso_image(iso_path)?;
    let entry = report
        .files
        .iter()
        .find(|f| f.path == norm)
        .ok_or_else(|| format!("File not found in ISO image: {norm}"))?;

    let mut file = File::open(iso_path)
        .map_err(|e| format!("Failed opening ISO {}: {e}", iso_path.display()))?;
    let mut out = Vec::with_capacity(entry.size as usize);
    for &(lba, len) in &entry.extents {
        if len == 0 {
            continue;
        }
        file.seek(SeekFrom::Start(lba as u64 * ISO_SECTOR_SIZE as u64))
            .map_err(|e| format!("Seek failed on ISO extent: {e}"))?;
        let mut chunk = vec![0u8; len as usize];
        file.read_exact(&mut chunk)
            .map_err(|e| format!("Read failed on ISO extent: {e}"))?;
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Internal ISO 9660 + Joliet Tree & Binary Serialization Helpers
// ---------------------------------------------------------------------------

struct RawTreeDir {
    name: String,
    mtime_utc: [u8; 7],
    subdirs: Vec<RawTreeDir>,
    files: Vec<(String, PathBuf, u64, [u8; 7])>,
}

fn build_bfs_directory_tree(
    sources: &[PathBuf],
    skip_build_caches: bool,
    now_rec: [u8; 7],
) -> Result<Vec<IsoDirNode>, String> {
    let mut root = RawTreeDir {
        name: String::new(),
        mtime_utc: now_rec,
        subdirs: Vec::new(),
        files: Vec::new(),
    };

    for src in sources {
        if !src.exists() {
            return Err(format!("Source path does not exist: {}", src.display()));
        }
        let name = src
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| !n.is_empty())
            .ok_or_else(|| format!("Invalid source name: {}", src.display()))?
            .to_string();
        if src.is_file() {
            let meta = fs::metadata(src)
                .map_err(|e| format!("Failed to stat {}: {e}", src.display()))?;
            root.files.push((
                name,
                src.clone(),
                meta.len(),
                metadata_to_dir_date(&meta, now_rec),
            ));
        } else if src.is_dir() {
            root.subdirs
                .push(collect_raw_dir(src, name, skip_build_caches, now_rec)?);
        }
    }

    // Flatten RawTreeDir into BFS Vec<IsoDirNode> as mandated by ISO 9660 Path Tables.
    let mut flat: Vec<IsoDirNode> = Vec::new();
    flat.push(IsoDirNode {
        parent_idx: 0,
        iso_ident: Vec::new(),
        joliet_ident: Vec::new(),
        mtime_utc: root.mtime_utc,
        child_dirs: Vec::new(),
        files: build_iso_files(&root.files),
        iso_lba: 0,
        iso_size: 0,
        joliet_lba: 0,
        joliet_size: 0,
    });

    let mut queue: std::collections::VecDeque<(usize, Vec<RawTreeDir>)> =
        std::collections::VecDeque::new();
    queue.push_back((0, root.subdirs));

    while let Some((parent_idx, mut subdirs)) = queue.pop_front() {
        subdirs.sort_by(|a, b| a.name.cmp(&b.name));
        let mut used_iso_names: HashSet<String> = HashSet::new();
        for f in &flat[parent_idx].files {
            if let Ok(s) = std::str::from_utf8(&f.iso_ident) {
                used_iso_names.insert(s.trim_end_matches(";1").to_string());
            }
        }
        for sub in subdirs {
            let iso_name = make_unique_iso_dir_name(&sub.name, &mut used_iso_names);
            let jol_name = encode_joliet_name(&sub.name, false);
            let child_idx = flat.len();
            flat[parent_idx].child_dirs.push(child_idx);
            flat.push(IsoDirNode {
                parent_idx,
                iso_ident: iso_name.into_bytes(),
                joliet_ident: jol_name,
                mtime_utc: sub.mtime_utc,
                child_dirs: Vec::new(),
                files: build_iso_files(&sub.files),
                iso_lba: 0,
                iso_size: 0,
                joliet_lba: 0,
                joliet_size: 0,
            });
            queue.push_back((child_idx, sub.subdirs));
        }
    }

    Ok(flat)
}

fn collect_raw_dir(
    path: &Path,
    name: String,
    skip_build_caches: bool,
    now_rec: [u8; 7],
) -> Result<RawTreeDir, String> {
    let meta = fs::metadata(path).map_err(|e| format!("Failed to stat {}: {e}", path.display()))?;
    let mut node = RawTreeDir {
        name,
        mtime_utc: metadata_to_dir_date(&meta, now_rec),
        subdirs: Vec::new(),
        files: Vec::new(),
    };
    let mut entries: Vec<PathBuf> = fs::read_dir(path)
        .map_err(|e| format!("Failed reading dir {}: {e}", path.display()))?
        .filter_map(|e| e.ok().map(|d| d.path()))
        .collect();
    entries.sort();

    for child in entries {
        let Some(cname) = child.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if skip_build_caches
            && child.is_dir()
            && BUILD_CACHE_DIRS
                .iter()
                .any(|skip| cname.eq_ignore_ascii_case(skip))
        {
            continue;
        }
        if child.is_dir() {
            node.subdirs.push(collect_raw_dir(
                &child,
                cname.to_string(),
                skip_build_caches,
                now_rec,
            )?);
        } else if child.is_file() {
            let cmeta = fs::metadata(&child)
                .map_err(|e| format!("Failed to stat {}: {e}", child.display()))?;
            node.files.push((
                cname.to_string(),
                child,
                cmeta.len(),
                metadata_to_dir_date(&cmeta, now_rec),
            ));
        }
    }
    Ok(node)
}

fn build_iso_files(raw_files: &[(String, PathBuf, u64, [u8; 7])]) -> Vec<IsoFileNode> {
    let mut sorted = raw_files.to_vec();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    let mut used_iso: HashSet<String> = HashSet::new();
    let mut out = Vec::with_capacity(sorted.len());
    for (name, abs_path, size, mtime_utc) in sorted {
        let iso_name = make_unique_iso_file_name(&name, &mut used_iso);
        let joliet_ident = encode_joliet_name(&name, true);
        out.push(IsoFileNode {
            abs_path,
            size,
            mtime_utc,
            iso_ident: iso_name.into_bytes(),
            joliet_ident,
            first_lba: 0,
        });
    }
    out
}

fn sanitize_iso_dchars(s: &str, max_len: usize) -> String {
    let mut out = String::new();
    for ch in s.chars() {
        if out.len() >= max_len {
            break;
        }
        let up = ch.to_ascii_uppercase();
        if up.is_ascii_uppercase() || up.is_ascii_digit() || up == '_' {
            out.push(up);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        out.push('F');
    }
    out
}

fn make_unique_iso_dir_name(raw: &str, used: &mut HashSet<String>) -> String {
    let base = sanitize_iso_dchars(raw, 8);
    if used.insert(base.clone()) {
        return base;
    }
    for n in 1..100_000u32 {
        let suffix = format!("_{n}");
        let prefix_len = 8usize.saturating_sub(suffix.len());
        let cand = format!("{}{}", &base[..base.len().min(prefix_len)], suffix);
        if used.insert(cand.clone()) {
            return cand;
        }
    }
    format!("D{:07}", used.len())
}

fn make_unique_iso_file_name(raw: &str, used: &mut HashSet<String>) -> String {
    let (stem_raw, ext_raw) = match raw.rfind('.') {
        Some(dot) if dot > 0 => (&raw[..dot], &raw[dot + 1..]),
        _ => (raw, ""),
    };
    let stem = sanitize_iso_dchars(stem_raw, 8);
    let ext = if ext_raw.is_empty() {
        String::new()
    } else {
        sanitize_iso_dchars(ext_raw, 3)
    };
    let fmt = |s: &str, e: &str| {
        if e.is_empty() {
            format!("{s}.;1")
        } else {
            format!("{s}.{e};1")
        }
    };
    let key = if ext.is_empty() {
        stem.clone()
    } else {
        format!("{stem}.{ext}")
    };
    if used.insert(key) {
        return fmt(&stem, &ext);
    }
    for n in 1..100_000u32 {
        let suffix = format!("_{n}");
        let prefix_len = 8usize.saturating_sub(suffix.len());
        let s = format!("{}{}", &stem[..stem.len().min(prefix_len)], suffix);
        let k = if ext.is_empty() {
            s.clone()
        } else {
            format!("{s}.{ext}")
        };
        if used.insert(k) {
            return fmt(&s, &ext);
        }
    }
    format!("F{:07}.BIN;1", used.len())
}

fn encode_joliet_name(name: &str, is_file: bool) -> Vec<u8> {
    // Joliet Level 3 allows up to 64 UCS-2 characters (128 bytes). Reserve 2 chars for ";1" on files.
    let max_u16 = if is_file { 62 } else { 64 };
    let mut u16s: Vec<u16> = name.encode_utf16().take(max_u16).collect();
    if is_file {
        u16s.push(';' as u16);
        u16s.push('1' as u16);
    }
    let mut out = Vec::with_capacity(u16s.len() * 2);
    for w in u16s {
        out.extend_from_slice(&w.to_be_bytes());
    }
    out
}

fn decode_utf16be(bytes: &[u8]) -> String {
    let mut u16s = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        let w = u16::from_be_bytes([pair[0], pair[1]]);
        if w == 0 {
            break;
        }
        u16s.push(w);
    }
    String::from_utf16_lossy(&u16s)
}

fn dir_record_len(ident_len: usize) -> usize {
    let raw = 33 + ident_len;
    if raw % 2 == 1 {
        raw + 1
    } else {
        raw
    }
}

fn file_extent_count(size: u64) -> usize {
    if size == 0 {
        1
    } else {
        ((size - 1) / MAX_SINGLE_EXTENT_BYTES + 1) as usize
    }
}

fn measure_dir_extent(dirs: &[IsoDirNode], idx: usize, joliet: bool) -> u32 {
    let mut pos = 0usize;
    let push_len = |pos: &mut usize, rec_len: usize| {
        let rem = ISO_SECTOR_SIZE - (*pos % ISO_SECTOR_SIZE);
        if rec_len > rem {
            *pos += rem;
        }
        *pos += rec_len;
    };
    push_len(&mut pos, dir_record_len(1)); // "."
    push_len(&mut pos, dir_record_len(1)); // ".."
    for &cidx in &dirs[idx].child_dirs {
        let ilen = if joliet {
            dirs[cidx].joliet_ident.len()
        } else {
            dirs[cidx].iso_ident.len()
        };
        push_len(&mut pos, dir_record_len(ilen));
    }
    for f in &dirs[idx].files {
        let ilen = if joliet {
            f.joliet_ident.len()
        } else {
            f.iso_ident.len()
        };
        for _ in 0..file_extent_count(f.size) {
            push_len(&mut pos, dir_record_len(ilen));
        }
    }
    let sectors = bytes_to_sectors(pos.max(1) as u64);
    sectors * ISO_SECTOR_SIZE as u32
}

fn push_dir_record(
    buf: &mut Vec<u8>,
    lba: u32,
    size: u32,
    mtime: [u8; 7],
    flags: u8,
    ident: &[u8],
) {
    let rec_len = dir_record_len(ident.len());
    let rem = ISO_SECTOR_SIZE - (buf.len() % ISO_SECTOR_SIZE);
    if rec_len > rem {
        buf.resize(buf.len() + rem, 0);
    }
    let start = buf.len();
    buf.resize(start + rec_len, 0);
    let rec = &mut buf[start..start + rec_len];
    rec[0] = rec_len as u8;
    rec[1] = 0; // extended attribute record length
    write_both32(&mut rec[2..10], lba);
    write_both32(&mut rec[10..18], size);
    rec[18..25].copy_from_slice(&mtime);
    rec[25] = flags;
    rec[26] = 0; // file unit size
    rec[27] = 0; // interleave gap
    write_both16(&mut rec[28..32], 1); // volume sequence number
    rec[32] = ident.len() as u8;
    rec[33..33 + ident.len()].copy_from_slice(ident);
}

fn build_dir_extent(dirs: &[IsoDirNode], idx: usize, joliet: bool) -> Vec<u8> {
    let dir = &dirs[idx];
    let parent = &dirs[dir.parent_idx];
    let (self_lba, self_sz) = if joliet {
        (dir.joliet_lba, dir.joliet_size)
    } else {
        (dir.iso_lba, dir.iso_size)
    };
    let (par_lba, par_sz) = if joliet {
        (parent.joliet_lba, parent.joliet_size)
    } else {
        (parent.iso_lba, parent.iso_size)
    };

    let mut buf = Vec::with_capacity(self_sz as usize);
    push_dir_record(&mut buf, self_lba, self_sz, dir.mtime_utc, 0x02, &[0x00]);
    push_dir_record(&mut buf, par_lba, par_sz, parent.mtime_utc, 0x02, &[0x01]);

    for &cidx in &dir.child_dirs {
        let child = &dirs[cidx];
        let (clba, csz, ident) = if joliet {
            (child.joliet_lba, child.joliet_size, child.joliet_ident.as_slice())
        } else {
            (child.iso_lba, child.iso_size, child.iso_ident.as_slice())
        };
        push_dir_record(&mut buf, clba, csz, child.mtime_utc, 0x02, ident);
    }

    for f in &dir.files {
        let ident = if joliet {
            f.joliet_ident.as_slice()
        } else {
            f.iso_ident.as_slice()
        };
        if f.size == 0 {
            push_dir_record(&mut buf, 0, 0, f.mtime_utc, 0x00, ident);
            continue;
        }
        let mut remaining = f.size;
        let mut cur_lba = f.first_lba;
        while remaining > 0 {
            let chunk = remaining.min(MAX_SINGLE_EXTENT_BYTES);
            let more = remaining > MAX_SINGLE_EXTENT_BYTES;
            let flags = if more { 0x80 } else { 0x00 };
            push_dir_record(&mut buf, cur_lba, chunk as u32, f.mtime_utc, flags, ident);
            cur_lba = cur_lba.saturating_add(bytes_to_sectors(chunk));
            remaining -= chunk;
        }
    }

    let rem = buf.len() % ISO_SECTOR_SIZE;
    if rem != 0 {
        buf.resize(buf.len() + (ISO_SECTOR_SIZE - rem), 0);
    }
    buf
}

fn measure_path_table(dirs: &[IsoDirNode], joliet: bool) -> usize {
    let mut len = 0usize;
    for (i, d) in dirs.iter().enumerate() {
        let ilen = if i == 0 {
            1
        } else if joliet {
            d.joliet_ident.len()
        } else {
            d.iso_ident.len()
        };
        len += 8 + ilen + (ilen % 2);
    }
    len
}

fn build_path_table(dirs: &[IsoDirNode], joliet: bool, big_endian: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(measure_path_table(dirs, joliet));
    for (i, d) in dirs.iter().enumerate() {
        let ident: &[u8] = if i == 0 {
            &[0x00]
        } else if joliet {
            &d.joliet_ident
        } else {
            &d.iso_ident
        };
        let lba = if joliet { d.joliet_lba } else { d.iso_lba };
        let parent_num = (d.parent_idx + 1) as u16;
        out.push(ident.len() as u8);
        out.push(0); // extended attribute record length
        if big_endian {
            out.extend_from_slice(&lba.to_be_bytes());
            out.extend_from_slice(&parent_num.to_be_bytes());
        } else {
            out.extend_from_slice(&lba.to_le_bytes());
            out.extend_from_slice(&parent_num.to_le_bytes());
        }
        out.extend_from_slice(ident);
        if ident.len() % 2 == 1 {
            out.push(0);
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn build_volume_descriptor(
    vd_type: u8,
    volume_label: &str,
    total_sectors: u32,
    pt_size: u32,
    l_pt_lba: u32,
    m_pt_lba: u32,
    root: &IsoDirNode,
    joliet: bool,
) -> [u8; ISO_SECTOR_SIZE] {
    let mut vd = [0u8; ISO_SECTOR_SIZE];
    vd[0] = vd_type;
    vd[1..6].copy_from_slice(b"CD001");
    vd[6] = 1; // version

    if joliet {
        // Joliet UCS-2 Level 3 escape sequence at offset 88: "%/E"
        vd[88..91].copy_from_slice(b"%/E");
        write_utf16be_padded(&mut vd[8..40], "WINDOWS");
        write_utf16be_padded(&mut vd[40..72], volume_label);
        write_utf16be_padded(&mut vd[190..318], "");
        write_utf16be_padded(&mut vd[318..446], "SuperCopy");
        write_utf16be_padded(&mut vd[446..574], "SuperCopy");
        write_utf16be_padded(&mut vd[574..702], "SuperCopy ISO Packager");
    } else {
        write_ascii_padded(&mut vd[8..40], "WINDOWS");
        let label_iso = sanitize_iso_dchars(volume_label, 32);
        write_ascii_padded(&mut vd[40..72], &label_iso);
        vd[190..813].fill(b' ');
        write_ascii_padded(&mut vd[318..446], "SUPERCOPY");
        write_ascii_padded(&mut vd[446..574], "SUPERCOPY");
        write_ascii_padded(&mut vd[574..702], "SUPERCOPY ISO PACKAGER");
    }

    write_both32(&mut vd[80..88], total_sectors);
    write_both16(&mut vd[120..124], 1); // volume set size
    write_both16(&mut vd[124..128], 1); // volume sequence number
    write_both16(&mut vd[128..132], ISO_SECTOR_SIZE as u16);
    write_both32(&mut vd[132..140], pt_size);
    vd[140..144].copy_from_slice(&l_pt_lba.to_le_bytes());
    vd[148..152].copy_from_slice(&m_pt_lba.to_be_bytes());

    // Root directory record (34 bytes at offset 156..190).
    let (rlba, rsize) = if joliet {
        (root.joliet_lba, root.joliet_size)
    } else {
        (root.iso_lba, root.iso_size)
    };
    let mut root_rec = Vec::with_capacity(34);
    push_dir_record(&mut root_rec, rlba, rsize, root.mtime_utc, 0x02, &[0x00]);
    vd[156..156 + 34].copy_from_slice(&root_rec[..34]);

    let ts = b"2026010100000000\x00";
    vd[813..830].copy_from_slice(ts); // creation date
    vd[830..847].copy_from_slice(ts); // modification date
    vd[847..864].copy_from_slice(b"0000000000000000\x00");
    vd[864..881].copy_from_slice(b"0000000000000000\x00");
    vd[881] = 1; // file structure version
    vd
}

fn walk_iso_reader_dir(
    file: &mut File,
    lba: u32,
    size: u32,
    prefix: &str,
    joliet: bool,
    out_files: &mut Vec<IsoInspectedFile>,
) -> Result<(), String> {
    let mut buf = vec![0u8; size as usize];
    file.seek(SeekFrom::Start(lba as u64 * ISO_SECTOR_SIZE as u64))
        .and_then(|_| file.read_exact(&mut buf))
        .map_err(|e| format!("Failed reading ISO directory extent at LBA {lba}: {e}"))?;

    let mut pos = 0usize;
    let mut pending_extents: Option<(String, u64, Vec<(u32, u32)>)> = None;

    while pos < buf.len() {
        let rec_len = buf[pos] as usize;
        if rec_len == 0 {
            // Padding until next 2048-byte sector boundary.
            let next_sec = ((pos / ISO_SECTOR_SIZE) + 1) * ISO_SECTOR_SIZE;
            pos = next_sec;
            continue;
        }
        if pos + rec_len > buf.len() || rec_len < 34 {
            return Err("Corrupt ISO directory record length".to_string());
        }
        let rec = &buf[pos..pos + rec_len];
        let ext_lba = u32::from_le_bytes(rec[2..6].try_into().unwrap());
        let ext_len = u32::from_le_bytes(rec[10..14].try_into().unwrap());
        let flags = rec[25];
        let id_len = rec[32] as usize;
        if 33 + id_len > rec_len {
            return Err("Corrupt ISO identifier length".to_string());
        }
        let ident = &rec[33..33 + id_len];
        pos += rec_len;

        // Skip "." and "..".
        if ident == [0x00] || ident == [0x01] {
            continue;
        }

        let raw_name = if joliet {
            decode_utf16be(ident)
        } else {
            String::from_utf8_lossy(ident).into_owned()
        };
        let clean_name = raw_name
            .split(';')
            .next()
            .unwrap_or(&raw_name)
            .trim_end_matches('.')
            .to_string();
        let full_path = if prefix.is_empty() {
            clean_name
        } else {
            format!("{prefix}/{clean_name}")
        };

        if (flags & 0x02) != 0 {
            walk_iso_reader_dir(file, ext_lba, ext_len, &full_path, joliet, out_files)?;
        } else {
            let is_multi_more = (flags & 0x80) != 0;
            if let Some((ref mut p_path, ref mut p_size, ref mut p_exts)) = pending_extents {
                if *p_path == full_path {
                    *p_size += ext_len as u64;
                    p_exts.push((ext_lba, ext_len));
                    if !is_multi_more {
                        let (path, size, extents) = pending_extents.take().unwrap();
                        out_files.push(IsoInspectedFile {
                            path,
                            size,
                            extents,
                        });
                    }
                    continue;
                }
            }
            if is_multi_more {
                pending_extents = Some((full_path, ext_len as u64, vec![(ext_lba, ext_len)]));
            } else {
                out_files.push(IsoInspectedFile {
                    path: full_path,
                    size: ext_len as u64,
                    extents: vec![(ext_lba, ext_len)],
                });
            }
        }
    }
    Ok(())
}

fn write_sector_padding(writer: &mut BufWriter<File>, written: usize) -> Result<(), String> {
    let rem = written % ISO_SECTOR_SIZE;
    if rem != 0 {
        let pad = [0u8; ISO_SECTOR_SIZE];
        writer
            .write_all(&pad[..ISO_SECTOR_SIZE - rem])
            .map_err(|e| format!("Failed writing ISO sector padding: {e}"))?;
    }
    Ok(())
}

fn bytes_to_sectors(bytes: u64) -> u32 {
    if bytes == 0 {
        0
    } else {
        ((bytes + ISO_SECTOR_SIZE as u64 - 1) / ISO_SECTOR_SIZE as u64) as u32
    }
}

fn write_both16(dst: &mut [u8], val: u16) {
    dst[0..2].copy_from_slice(&val.to_le_bytes());
    dst[2..4].copy_from_slice(&val.to_be_bytes());
}

fn write_both32(dst: &mut [u8], val: u32) {
    dst[0..4].copy_from_slice(&val.to_le_bytes());
    dst[4..8].copy_from_slice(&val.to_be_bytes());
}

fn write_ascii_padded(dst: &mut [u8], text: &str) {
    dst.fill(b' ');
    let bytes = text.as_bytes();
    let n = bytes.len().min(dst.len());
    dst[..n].copy_from_slice(&bytes[..n]);
}

fn write_utf16be_padded(dst: &mut [u8], text: &str) {
    for chunk in dst.chunks_exact_mut(2) {
        chunk[0] = 0x00;
        chunk[1] = 0x20; // UTF-16BE space
    }
    let mut pos = 0usize;
    for w in text.encode_utf16() {
        if pos + 2 > dst.len() {
            break;
        }
        dst[pos..pos + 2].copy_from_slice(&w.to_be_bytes());
        pos += 2;
    }
}

fn metadata_to_dir_date(meta: &fs::Metadata, fallback: [u8; 7]) -> [u8; 7] {
    meta.modified()
        .map(system_time_to_dir_date)
        .unwrap_or(fallback)
}

fn system_time_to_dir_date(t: SystemTime) -> [u8; 7] {
    let secs = t
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // Civil date from Unix epoch (Howard Hinnant algorithm, UTC).
    let z = (secs / 86400) as i64 + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u8;
    let year = (y + if month <= 2 { 1 } else { 0 }).clamp(1900, 2155);
    let rem = secs % 86400;
    let hour = (rem / 3600) as u8;
    let min = ((rem % 3600) / 60) as u8;
    let sec = (rem % 60) as u8;
    [(year - 1900) as u8, month, day, hour, min, sec, 0]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "supercopy_iso_{label}_{}_{nanos}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn iso_9660_joliet_pack_and_readback_supports_unicode_and_nested_dirs() {
        let root = temp_dir("joliet");
        let src_dir = root.join("我的專案_Project");
        fs::create_dir_all(src_dir.join("子資料夾\\assets")).unwrap();
        fs::create_dir_all(src_dir.join("target\\debug")).unwrap();

        let doc_bytes = "SuperCopy Pure-Rust ISO 9660 + Joliet Level 3 測試內容！\n"
            .repeat(120)
            .into_bytes();
        let bin_bytes: Vec<u8> = (0..5000u32).map(|i| (i.wrapping_mul(37) & 0xFF) as u8).collect();
        fs::write(src_dir.join("說明文件 README.txt"), &doc_bytes).unwrap();
        fs::write(src_dir.join("子資料夾\\assets\\sprite_data.bin"), &bin_bytes).unwrap();
        fs::write(src_dir.join("子資料夾\\empty.txt"), b"").unwrap();
        fs::write(src_dir.join("target\\debug\\ignored.obj"), b"skip me").unwrap();

        let iso_path = root.join("package.iso");
        let opts = IsoOptions {
            volume_label: "SuperCopy專案".to_string(),
            skip_build_caches: true,
        };
        let summary = create_iso_image(&[src_dir], &iso_path, &opts, &mut |_, _| {})
            .expect("create ISO image");
        assert_eq!(summary.files_written, 3);
        assert_eq!(summary.iso_bytes % ISO_SECTOR_SIZE as u64, 0);
        assert_eq!(fs::metadata(&iso_path).unwrap().len(), summary.iso_bytes);

        let report = inspect_iso_image(&iso_path).expect("inspect ISO");
        assert!(report.has_joliet_level3);
        assert_eq!(report.volume_label_joliet, "SuperCopy專案");
        assert_eq!(report.files.len(), 3);

        assert_eq!(
            read_iso_file(&iso_path, "我的專案_Project/說明文件 README.txt").unwrap(),
            doc_bytes
        );
        assert_eq!(
            read_iso_file(&iso_path, "我的專案_Project/子資料夾/assets/sprite_data.bin").unwrap(),
            bin_bytes
        );
        assert_eq!(
            read_iso_file(&iso_path, "我的專案_Project/子資料夾/empty.txt").unwrap(),
            b""
        );

        let _ = fs::remove_dir_all(&root);
    }
}
