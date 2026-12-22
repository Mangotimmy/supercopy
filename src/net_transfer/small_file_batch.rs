//! Ultra-Fast Small-File Batch Streaming, Directory-Prefix Solid Compression, `DirCache` Parallel
//! Writer Pool, `DuplicateOf` Deduplication, Streaming 100 GB Directory Walker & Dual-Lane
//! Scheduling (`src/net_transfer/small_file_batch.rs`).
//!
//! Zero external crates; 100% Windows 7 SP1+ compatible (`ntdll.dll`, `CopyFileW`, `SetFileTime`).

use crate::net_transfer::ntdll_compress::{
    decompress_buffer, CompressionFlag, NtdllCompressor, DEFAULT_MIN_SAVINGS_PCT,
};
use crate::net_transfer::protocol::{
    resolve_safe_destination_path, sanitize_relative_path, CngSha256,
};
use crate::net_transfer::wan_crypto::{validate_path_length, MAX_DATA_CHUNK_LEN};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::ops::Range;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::UNIX_EPOCH;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{FILETIME, HANDLE};
use windows::Win32::Storage::FileSystem::{CopyFileW, SetFileTime};

/// Files `<= 256 KiB` are packed into `SmallFileBatch` streams; larger files use striped lanes.
pub const SMALL_FILE_THRESHOLD_BYTES: u64 = 256 * 1024;
/// Default reusable arena target size for one packed batch (`2 MiB`).
pub const DEFAULT_BATCH_ARENA_BYTES: usize = 2 * 1024 * 1024;
/// Unlimited-mode batch arena size (`3.5 MiB`, safely under the `4 MiB` `MAX_DATA_CHUNK_LEN` wire cap).
pub const UNLIMITED_BATCH_ARENA_BYTES: usize = 3_670_016;
/// Bounded channel capacity for the streaming 100 GB directory walker.
pub const STREAMING_WALKER_CHANNEL_CAP: usize = 4096;
/// Periodic resume checkpoint interval (`256 MiB`).
pub const RESUME_CHECKPOINT_INTERVAL_BYTES: u64 = 256 * 1024 * 1024;
/// Default parallel disk writer worker count on the receiver (`16`, clamped to `4..=24`).
pub const DEFAULT_RECEIVER_WRITER_THREADS: usize = 16;
/// Default pipelined in-flight `SCFB` batch ACK window for high-BDP / 20ms+ RTT links.
pub const DEFAULT_PACKED_ACK_WINDOW: usize = 8;

/// Outer batch packet magic (`"SCFB"` = SuperCopy File Batch).
pub const SMALL_BATCH_MAGIC: [u8; 4] = *b"SCFB";
/// Fixed 23-byte outer header:
/// `[MAGIC: 4B][FLAG: 1B][FILE_COUNT: u16][UNCOMPRESSED_LEN: u32][PAYLOAD_LEN: u32][BATCH_ID: u64]`
pub const SMALL_BATCH_HEADER_LEN: usize = 23;

/// Compact 12-byte single batch acknowledgement (`[BATCH_ID: u64][FILES_WRITTEN: u32]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatchAck {
    pub batch_id: u64,
    pub files_written: u32,
}

impl BatchAck {
    pub fn to_bytes(self) -> [u8; 12] {
        let mut out = [0u8; 12];
        out[0..8].copy_from_slice(&self.batch_id.to_le_bytes());
        out[8..12].copy_from_slice(&self.files_written.to_le_bytes());
        out
    }

    pub fn from_bytes(buf: &[u8]) -> Result<Self, String> {
        if buf.len() < 12 {
            return Err("BatchAck shorter than 12 bytes".to_string());
        }
        let batch_id = u64::from_le_bytes([
            buf[0], buf[1], buf[2], buf[3], buf[4], buf[5], buf[6], buf[7],
        ]);
        let files_written = u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]);
        Ok(Self {
            batch_id,
            files_written,
        })
    }
}

/// Wire packet representing one directory-prefix-grouped, solid-compressed small-file batch.
#[derive(Debug, Clone)]
pub struct SmallFileBatchPacket {
    pub batch_id: u64,
    pub compression: CompressionFlag,
    pub file_count: u16,
    pub uncompressed_len: u32,
    pub payload: Vec<u8>,
}

impl SmallFileBatchPacket {
    /// Serializes header + payload into contiguous wire bytes.
    pub fn to_wire_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(SMALL_BATCH_HEADER_LEN + self.payload.len());
        out.extend_from_slice(&SMALL_BATCH_MAGIC);
        out.push(self.compression as u8);
        out.extend_from_slice(&self.file_count.to_le_bytes());
        out.extend_from_slice(&self.uncompressed_len.to_le_bytes());
        out.extend_from_slice(&(self.payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&self.batch_id.to_le_bytes());
        out.extend_from_slice(&self.payload);
        out
    }

    /// Parses and bounds-checks a wire buffer **before** allocating payload memory.
    pub fn from_wire_bytes(wire: &[u8]) -> Result<Self, String> {
        if wire.len() < SMALL_BATCH_HEADER_LEN {
            return Err("SmallFileBatch packet shorter than header".to_string());
        }
        if wire[0..4] != SMALL_BATCH_MAGIC {
            return Err("Invalid SmallFileBatch magic".to_string());
        }
        let compression = CompressionFlag::from_u8(wire[4])?;
        let file_count = u16::from_le_bytes([wire[5], wire[6]]);
        let uncompressed_len = u32::from_le_bytes([wire[7], wire[8], wire[9], wire[10]]);
        let payload_len = u32::from_le_bytes([wire[11], wire[12], wire[13], wire[14]]);
        let batch_id = u64::from_le_bytes([
            wire[15], wire[16], wire[17], wire[18], wire[19], wire[20], wire[21], wire[22],
        ]);
        if (uncompressed_len as usize) > MAX_DATA_CHUNK_LEN
            || (payload_len as usize) > MAX_DATA_CHUNK_LEN
        {
            return Err(format!(
                "SmallFileBatch exceeds Anti-DoS cap ({uncompressed_len}/{payload_len} > {MAX_DATA_CHUNK_LEN})"
            ));
        }
        let end = SMALL_BATCH_HEADER_LEN
            .checked_add(payload_len as usize)
            .ok_or_else(|| "SmallFileBatch length overflow".to_string())?;
        if wire.len() < end {
            return Err("Truncated SmallFileBatch payload".to_string());
        }
        Ok(Self {
            batch_id,
            compression,
            file_count,
            uncompressed_len,
            payload: wire[SMALL_BATCH_HEADER_LEN..end].to_vec(),
        })
    }
}

/// Splits a normalized relative path `"a/b/c.txt"` into `("a/b", "c.txt")`.
fn split_dir_and_name(rel_path: &str) -> (&str, &str) {
    match rel_path.rfind(['/', '\\']) {
        Some(idx) => (&rel_path[..idx], &rel_path[idx + 1..]),
        None => ("", rel_path),
    }
}

/// Sender-side zero-wait small-file batch packer with reusable 1–2 MiB arena,
/// directory-prefix grouping, and whole-batch `ntdll.dll` solid compression.
///
/// Inner arena binary layout (grouped by parent directory to eliminate redundant path prefixes):
/// Repeated directory groups:
///   `[dir_len: u16][dir_utf8: N B][entry_count: u16]`
///   followed by `entry_count` entries:
///   `[name_len: u16][name_utf8: K B][file_size: u32][mtime_100ns: u64][file_bytes: M B]`
pub struct SmallFilePacker {
    arena: Vec<u8>,
    arena_limit: usize,
    current_dir: Option<String>,
    current_group_count_pos: usize,
    current_group_entries: u16,
    total_files: u16,
    next_batch_id: u64,
    compressor: NtdllCompressor,
    min_savings_pct: u32,
}

impl Default for SmallFilePacker {
    fn default() -> Self {
        Self::new(DEFAULT_BATCH_ARENA_BYTES, DEFAULT_MIN_SAVINGS_PCT)
    }
}

impl SmallFilePacker {
    pub fn new(arena_limit: usize, min_savings_pct: u32) -> Self {
        let cap = arena_limit.clamp(64 * 1024, MAX_DATA_CHUNK_LEN.saturating_sub(64 * 1024));
        Self {
            arena: Vec::with_capacity(cap),
            arena_limit: cap,
            current_dir: None,
            current_group_count_pos: 0,
            current_group_entries: 0,
            total_files: 0,
            next_batch_id: 1,
            compressor: NtdllCompressor::new(),
            min_savings_pct,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.total_files == 0
    }

    /// Packs one small file (`<= SMALL_FILE_THRESHOLD_BYTES`) into the reusable arena.
    /// If the arena would exceed `arena_limit`, flushes and returns the completed batch first,
    /// then packs the new file into the freshly cleared arena.
    pub fn push_file(
        &mut self,
        rel_path: &str,
        mtime_100ns: u64,
        data: &[u8],
    ) -> Result<Option<SmallFileBatchPacket>, String> {
        validate_path_length(rel_path)?;
        let _ = sanitize_relative_path(rel_path)?;
        if (data.len() as u64) > SMALL_FILE_THRESHOLD_BYTES {
            return Err(format!(
                "File '{}' ({} bytes) exceeds small-file threshold {}",
                rel_path,
                data.len(),
                SMALL_FILE_THRESHOLD_BYTES
            ));
        }

        let normalized = rel_path.replace('\\', "/");
        let (dir, name) = split_dir_and_name(&normalized);
        let dir_bytes = dir.as_bytes();
        let name_bytes = name.as_bytes();
        if dir_bytes.len() > u16::MAX as usize || name_bytes.len() > u16::MAX as usize {
            return Err("Path component exceeds u16 length".to_string());
        }

        let need_new_group = self.current_dir.as_deref() != Some(dir)
            || self.current_group_entries == u16::MAX;
        let entry_overhead = 2 + name_bytes.len() + 4 + 8 + data.len();
        let group_overhead = if need_new_group { 2 + dir_bytes.len() + 2 } else { 0 };
        let needed = entry_overhead + group_overhead;

        let mut flushed = None;
        if self.total_files > 0
            && (self.arena.len() + needed > self.arena_limit || self.total_files == u16::MAX)
        {
            flushed = self.flush();
        }

        let start_new_group = self.current_dir.as_deref() != Some(dir)
            || self.current_group_entries == u16::MAX;
        if start_new_group {
            self.arena
                .extend_from_slice(&(dir_bytes.len() as u16).to_le_bytes());
            self.arena.extend_from_slice(dir_bytes);
            self.current_group_count_pos = self.arena.len();
            self.arena.extend_from_slice(&0u16.to_le_bytes());
            self.current_dir = Some(dir.to_owned());
            self.current_group_entries = 0;
        }

        self.arena
            .extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        self.arena.extend_from_slice(name_bytes);
        self.arena
            .extend_from_slice(&(data.len() as u32).to_le_bytes());
        self.arena.extend_from_slice(&mtime_100ns.to_le_bytes());
        self.arena.extend_from_slice(data);

        self.current_group_entries += 1;
        let count_bytes = self.current_group_entries.to_le_bytes();
        self.arena[self.current_group_count_pos] = count_bytes[0];
        self.arena[self.current_group_count_pos + 1] = count_bytes[1];
        self.total_files += 1;

        Ok(flushed)
    }

    /// Solid-compresses the current arena via `ntdll.dll` and resets it (preserving capacity).
    pub fn flush(&mut self) -> Option<SmallFileBatchPacket> {
        if self.total_files == 0 {
            return None;
        }
        let batch_id = self.next_batch_id;
        self.next_batch_id += 1;
        let uncompressed_len = self.arena.len() as u32;
        let file_count = self.total_files;

        let (compression, payload) = self
            .compressor
            .compress_smart(&self.arena, self.min_savings_pct);

        self.arena.clear();
        self.current_dir = None;
        self.current_group_count_pos = 0;
        self.current_group_entries = 0;
        self.total_files = 0;

        Some(SmallFileBatchPacket {
            batch_id,
            compression,
            file_count,
            uncompressed_len,
            payload,
        })
    }
}

/// Zero-copy slice descriptor into a decompressed batch `Arc<Vec<u8>>`.
#[derive(Debug, Clone)]
pub struct UnpackedFileSlice {
    pub rel_path: String,
    pub mtime_100ns: u64,
    pub byte_range: Range<usize>,
}

/// Decompresses a [`SmallFileBatchPacket`] into a single shared `Arc<Vec<u8>>` and parses
/// zero-copy [`UnpackedFileSlice`] descriptors for all contained files.
pub fn unpack_small_file_batch(
    packet: &SmallFileBatchPacket,
) -> Result<(Arc<Vec<u8>>, Vec<UnpackedFileSlice>), String> {
    let raw = decompress_buffer(
        packet.compression,
        &packet.payload,
        packet.uncompressed_len as usize,
    )?;
    let mut entries = Vec::with_capacity(packet.file_count as usize);
    let mut pos = 0usize;
    let total = raw.len();

    while pos < total {
        if pos + 2 > total {
            return Err("Truncated directory length in SmallFileBatch".to_string());
        }
        let dir_len = u16::from_le_bytes([raw[pos], raw[pos + 1]]) as usize;
        pos += 2;
        if pos + dir_len + 2 > total {
            return Err("Truncated directory header in SmallFileBatch".to_string());
        }
        let dir = std::str::from_utf8(&raw[pos..pos + dir_len])
            .map_err(|_| "Invalid UTF-8 directory in SmallFileBatch".to_string())?;
        pos += dir_len;
        let group_count = u16::from_le_bytes([raw[pos], raw[pos + 1]]) as usize;
        pos += 2;

        for _ in 0..group_count {
            if pos + 2 > total {
                return Err("Truncated filename length in SmallFileBatch".to_string());
            }
            let name_len = u16::from_le_bytes([raw[pos], raw[pos + 1]]) as usize;
            pos += 2;
            if pos + name_len + 12 > total {
                return Err("Truncated file entry header in SmallFileBatch".to_string());
            }
            let name = std::str::from_utf8(&raw[pos..pos + name_len])
                .map_err(|_| "Invalid UTF-8 filename in SmallFileBatch".to_string())?;
            pos += name_len;
            let file_size = u32::from_le_bytes([raw[pos], raw[pos + 1], raw[pos + 2], raw[pos + 3]]) as usize;
            pos += 4;
            let mtime_100ns = u64::from_le_bytes([
                raw[pos],
                raw[pos + 1],
                raw[pos + 2],
                raw[pos + 3],
                raw[pos + 4],
                raw[pos + 5],
                raw[pos + 6],
                raw[pos + 7],
            ]);
            pos += 8;
            if pos + file_size > total {
                return Err("Truncated file payload in SmallFileBatch".to_string());
            }

            let rel_path = if dir.is_empty() {
                name.to_owned()
            } else {
                format!("{dir}/{name}")
            };
            validate_path_length(&rel_path)?;
            entries.push(UnpackedFileSlice {
                rel_path,
                mtime_100ns,
                byte_range: pos..pos + file_size,
            });
            pos += file_size;
        }
    }

    if entries.len() != packet.file_count as usize {
        return Err(format!(
            "SmallFileBatch file_count mismatch: header={}, unpacked={}",
            packet.file_count,
            entries.len()
        ));
    }
    Ok((Arc::new(raw), entries))
}

/// Per-session cache of already-created destination directories (`HashSet<PathBuf>`),
/// eliminating redundant `create_dir_all` / filesystem metadata syscalls for every small file.
#[derive(Default)]
pub struct DirCache {
    created: Mutex<HashSet<PathBuf>>,
}

impl DirCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates `dir` if it has not been created in this session yet.
    /// Returns `Ok(true)` if `create_dir_all` was invoked, `Ok(false)` on cache hit.
    pub fn ensure_dir(&self, dir: &Path) -> Result<bool, String> {
        {
            let guard = self.created.lock().unwrap_or_else(|p| p.into_inner());
            if guard.contains(dir) {
                return Ok(false);
            }
        }
        fs::create_dir_all(dir)
            .map_err(|e| format!("Failed creating directory {:?}: {e}", dir))?;
        let mut guard = self.created.lock().unwrap_or_else(|p| p.into_inner());
        guard.insert(dir.to_path_buf());
        Ok(true)
    }

    pub fn cached_count(&self) -> usize {
        self.created.lock().unwrap_or_else(|p| p.into_inner()).len()
    }
}

fn apply_file_mtime(file: &File, mtime_100ns: u64) {
    if mtime_100ns == 0 {
        return;
    }
    let ft = FILETIME {
        dwLowDateTime: (mtime_100ns & 0xFFFF_FFFF) as u32,
        dwHighDateTime: (mtime_100ns >> 32) as u32,
    };
    unsafe {
        let handle = HANDLE(file.as_raw_handle() as *mut core::ffi::c_void);
        let _ = SetFileTime(handle, None, None, Some(&ft));
    }
}

/// Receiver-side parallel disk writer pool (`4..=8` threads) with `DirCache` pre-creation
/// and zero per-file `sync_all()` so Windows Page Cache coalesces tiny writes.
pub struct SmallFileBatchReceiver {
    dest_root: PathBuf,
    dir_cache: Arc<DirCache>,
    worker_count: usize,
}

impl SmallFileBatchReceiver {
    pub fn new(dest_root: PathBuf, worker_threads: usize) -> Self {
        Self {
            dest_root,
            dir_cache: Arc::new(DirCache::new()),
            worker_count: worker_threads.clamp(4, 24),
        }
    }

    pub fn dir_cache(&self) -> &DirCache {
        &self.dir_cache
    }

    /// Unpacks, sanitizes all paths, pre-creates unique parent directories via `DirCache`,
    /// writes all files in parallel across `worker_count` threads (no per-file `sync_all`),
    /// and returns a single [`BatchAck`].
    pub fn write_batch(&self, packet: &SmallFileBatchPacket) -> Result<BatchAck, String> {
        let (buf_arc, slices) = unpack_small_file_batch(packet)?;
        self.write_unpacked(packet, buf_arc, &slices)
    }

    pub(crate) fn write_unpacked(
        &self, packet: &SmallFileBatchPacket, buf_arc: Arc<Vec<u8>>,
        slices: &[UnpackedFileSlice],
    ) -> Result<BatchAck, String> {

        // Phase 1: Sanitize EVERY path and batch-precreate unique parent directories BEFORE writing.
        let mut tasks: Vec<(PathBuf, Range<usize>, u64)> = Vec::with_capacity(slices.len());
        let mut unique_parents: HashSet<PathBuf> = HashSet::new();
        for s in slices {
            let safe_target = resolve_safe_destination_path(&self.dest_root, &s.rel_path)?;
            if let Some(parent) = safe_target.parent() {
                if !parent.as_os_str().is_empty() {
                    unique_parents.insert(parent.to_path_buf());
                }
            }
            tasks.push((safe_target, s.byte_range.clone(), s.mtime_100ns));
        }
        for dir in unique_parents {
            self.dir_cache.ensure_dir(&dir)?;
        }

        // Phase 2: Dispatch zero-copy slice descriptors across 4..=24 parallel writer threads
        // using a lock-free atomic index (no per-file Mutex contention).
        let total_files = tasks.len() as u32;
        if tasks.is_empty() {
            return Ok(BatchAck {
                batch_id: packet.batch_id,
                files_written: 0,
            });
        }

        let threads = self.worker_count.min(tasks.len()).max(1);
        let tasks_arc = Arc::new(tasks);
        let next_idx = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut handles = Vec::with_capacity(threads);

        for idx in 0..threads {
            let tasks_ref = Arc::clone(&tasks_arc);
            let cursor = Arc::clone(&next_idx);
            let data_ref = Arc::clone(&buf_arc);
            let h = thread::Builder::new()
                .name(format!("sc-sf-writer-{idx}"))
                .spawn(move || -> Result<(), String> {
                    loop {
                        let i = cursor.fetch_add(1, Ordering::Relaxed);
                        let Some((target, range, mtime)) = tasks_ref.get(i) else {
                            break;
                        };
                        let temp = ReceiveSibling::new(target)?;
                        let mut f = File::create_new(&temp.0)
                            .map_err(|e| format!("Create {:?} failed: {e}", target))?;
                        let slice = &data_ref[range.clone()];
                        if !slice.is_empty() {
                            f.write_all(slice)
                                .map_err(|e| format!("Write {:?} failed: {e}", target))?;
                        }
                        apply_file_mtime(&f, *mtime);
                        // Intentionally drop handle without per-file sync_all() so OS Page Cache coalesces writes.
                        drop(f);
                        crate::net_transfer::engine::finalize_scpart_file_with_backoff(&temp.0, target, 0)?;
                    }
                    Ok(())
                })
                .map_err(|e| format!("Spawn small-file writer {idx} failed: {e}"))?;
            handles.push(h);
        }

        let mut failure = None;
        for h in handles {
            if let Err(error) = h.join().unwrap_or_else(|_| Err("Small-file writer thread panicked".into())) {
                failure.get_or_insert(error);
            }
        }
        if let Some(error) = failure { return Err(error); }

        Ok(BatchAck {
            batch_id: packet.batch_id,
            files_written: total_files,
        })
    }
}

/// One small file read in parallel by [`ParallelSmallFileReader`].
pub struct PrefetchedSmallFile<M> {
    pub meta: M,
    pub path: PathBuf,
    pub data: Result<Vec<u8>, String>,
}

/// Bounded multi-threaded small-file prefetching pool for P2P senders.
///
/// Overlaps disk `CreateFile` + `ReadFile` I/O across 8–12 reader threads with network framing and
/// compression, while keeping memory bounded via a `sync_channel` (`<= 512` items in flight,
/// at most ~128 MiB worst-case at 256 KiB/file).
pub struct ParallelSmallFileReader<M: Send + 'static> {
    rx: mpsc::Receiver<PrefetchedSmallFile<M>>,
    workers: Vec<thread::JoinHandle<()>>,
}

impl<M: Send + 'static> ParallelSmallFileReader<M> {
    pub fn spawn(
        items: Vec<(M, PathBuf, u64)>,
        cancel: Arc<AtomicBool>,
        reader_threads: usize,
    ) -> Self {
        let count = items.len();
        let threads = reader_threads
            .clamp(1, 16)
            .min(count.max(1));
        let (tx, rx) = mpsc::sync_channel::<PrefetchedSmallFile<M>>(512);
        if count == 0 {
            return Self {
                rx,
                workers: Vec::new(),
            };
        }
        let work = Arc::new(Mutex::new(items.into_iter()));
        let mut workers = Vec::with_capacity(threads);
        for idx in 0..threads {
            let work_ref = Arc::clone(&work);
            let cancel_ref = Arc::clone(&cancel);
            let tx_c = tx.clone();
            if let Ok(h) = thread::Builder::new()
                .name(format!("sc-sf-reader-{idx}"))
                .spawn(move || {
                    loop {
                        if cancel_ref.load(Ordering::Relaxed) {
                            break;
                        }
                        let next = {
                            let mut guard = work_ref.lock().unwrap_or_else(|p| p.into_inner());
                            guard.next()
                        };
                        let Some((meta, path, expected_size)) = next else {
                            break;
                        };
                        let data = (|| -> Result<Vec<u8>, String> {
                            let f = crate::net_transfer::engine::open_shared_read_resilient(&path)?;
                            let mut buf = Vec::with_capacity(expected_size as usize);
                            f.take(expected_size.saturating_add(1))
                                .read_to_end(&mut buf)
                                .map_err(|e| format!("Read small file {:?}: {e}", path))?;
                            if buf.len() as u64 != expected_size {
                                return Err("size changed mid-read".to_owned());
                            }
                            Ok(buf)
                        })();
                        if tx_c.send(PrefetchedSmallFile { meta, path, data }).is_err() {
                            break;
                        }
                    }
                })
            {
                workers.push(h);
            }
        }
        drop(tx);
        Self { rx, workers }
    }

    pub fn next_file(&self) -> Option<PrefetchedSmallFile<M>> {
        self.rx.recv().ok()
    }
}

impl<M: Send + 'static> Drop for ParallelSmallFileReader<M> {
    fn drop(&mut self) {
        for h in self.workers.drain(..) {
            let _ = h.join();
        }
    }
}

/// Content-deduplication wire instruction: receiver clones `source_rel_path` locally to
/// `target_rel_path` via Win32 `CopyFileW` instead of transferring duplicate file bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateOfEntry {
    pub target_rel_path: String,
    pub source_rel_path: String,
    pub size: u64,
}

/// Tracks seen `(file_size, sha256)` files during a session so duplicate build artifacts
/// (`target/debug/incremental`, `node_modules`, etc.) emit [`DuplicateOfEntry`] frames.
#[derive(Default)]
pub struct SessionDedupeTracker {
    /// First file seen for a given size (hashed lazily only when a second file has the same size).
    first_by_size: HashMap<u64, (String, PathBuf)>,
    indexed_sizes: std::collections::HashSet<u64>,
    /// Fully hashed files keyed by `(size, sha256)` -> canonical `source_rel_path`.
    hashed: HashMap<(u64, [u8; 32]), String>,
}

impl SessionDedupeTracker {
    pub fn new() -> Self {
        Self::default()
    }

    fn hash_file(path: &Path) -> Result<[u8; 32], String> {
        let mut f = File::open(path).map_err(|e| format!("Open {:?} for dedupe hash: {e}", path))?;
        let mut h = CngSha256::new()?;
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = f.read(&mut buf).map_err(|e| format!("Read for dedupe hash: {e}"))?;
            if n == 0 {
                break;
            }
            h.update(&buf[..n])?;
        }
        h.finalize()
    }

    /// Registers `(rel_path, abs_path, size)`. Returns `Some(DuplicateOfEntry)` if an identical
    /// file was already sent earlier in this session, or `None` if this file must be transmitted.
    pub fn check_or_register(
        &mut self,
        rel_path: &str,
        abs_path: &Path,
        size: u64,
    ) -> Result<Option<DuplicateOfEntry>, String> {
        if size == 0 {
            return Ok(None);
        }
        if let Some((first_rel, first_abs)) = self.first_by_size.get(&size).cloned() {
            // Ensure the first file of this size is hashed into `self.hashed`.
            if !self.indexed_sizes.contains(&size) {
                let first_digest = Self::hash_file(&first_abs)?;
                self.hashed.insert((size, first_digest), first_rel);
                self.indexed_sizes.insert(size);
            }

            let cur_digest = Self::hash_file(abs_path)?;
            if let Some(existing_rel) = self.hashed.get(&(size, cur_digest)) {
                return Ok(Some(DuplicateOfEntry {
                    target_rel_path: rel_path.to_owned(),
                    source_rel_path: existing_rel.clone(),
                    size,
                }));
            }
            self.hashed.insert((size, cur_digest), rel_path.to_owned());
        } else {
            self.first_by_size
                .insert(size, (rel_path.to_owned(), abs_path.to_path_buf()));
        }
        Ok(None)
    }
}

/// Applies a [`DuplicateOfEntry`] frame on the receiver: strictly sanitizes BOTH source and target
/// relative paths inside `dest_root` and performs a fast local Win32 `CopyFileW`.
pub fn apply_duplicate_local_clone(
    dest_root: &Path,
    entry: &DuplicateOfEntry,
    dir_cache: &DirCache,
) -> Result<(), String> {
    let safe_src = resolve_safe_destination_path(dest_root, &entry.source_rel_path)?;
    let safe_dst = resolve_safe_destination_path(dest_root, &entry.target_rel_path)?;
    if let Some(parent) = safe_dst.parent() {
        if !parent.as_os_str().is_empty() {
            dir_cache.ensure_dir(parent)?;
        }
    }
    let mut src_w: Vec<u16> = safe_src.as_os_str().to_string_lossy().encode_utf16().collect();
    src_w.push(0);
    let temp = ReceiveSibling::new(&safe_dst)?;
    let mut dst_w: Vec<u16> = temp.0.as_os_str().to_string_lossy().encode_utf16().collect();
    dst_w.push(0);

    unsafe {
        CopyFileW(
            PCWSTR::from_raw(src_w.as_ptr()),
            PCWSTR::from_raw(dst_w.as_ptr()),
            true,
        )
        .map_err(|e| {
            format!(
                "CopyFileW({} -> {}) failed: {e}",
                entry.source_rel_path, entry.target_rel_path
            )
        })?;
    }
    if temp.0.metadata().map_err(|e| e.to_string())?.len() != entry.size {
        return Err("Duplicate size changed during transfer".into());
    }
    crate::net_transfer::engine::finalize_scpart_file_with_backoff(&temp.0, &safe_dst, 0)
}

struct ReceiveSibling(PathBuf);
impl ReceiveSibling {
    fn new(target: &Path) -> Result<Self, String> {
        let mut nonce = [0; 16];
        crate::core::remote::ssh::cng::random_bytes(&mut nonce)?;
        Ok(Self(target.with_file_name(format!(".sc-{:032x}.part", u128::from_ne_bytes(nonce)))))
    }
}
impl Drop for ReceiveSibling {
    fn drop(&mut self) { let _ = fs::remove_file(&self.0); }
}

/// One scanned item emitted by the streaming 100 GB directory walker.
#[derive(Debug, Clone)]
pub struct ScannedFileItem {
    pub relative_path: String,
    pub absolute_path: PathBuf,
    pub size: u64,
    pub mtime_100ns: u64,
}

/// Default build-cache folder names skipped when "Skip Build Cache" is toggled on.
pub const BUILD_CACHE_DIRS: &[&str] = &[
    "node_modules",
    "target",
    ".vs",
    ".git",
    "obj",
    "__pycache__",
    ".next",
];

fn is_build_cache_dir(name: &str) -> bool {
    BUILD_CACHE_DIRS
        .iter()
        .any(|&d| d.eq_ignore_ascii_case(name))
}

fn file_mtime_100ns(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| (d.as_secs() + 11_644_473_600) * 10_000_000 + (d.subsec_nanos() as u64) / 100)
        .unwrap_or(0)
}

/// Spawns a bounded-memory streaming directory walker (`sync_channel(4096)`) that emits
/// lexicographically ordered [`ScannedFileItem`]s for NTFS MFT locality without buffering
/// millions of `PathBuf`s in RAM.
pub fn spawn_streaming_walker(
    roots: Vec<PathBuf>,
    skip_build_caches: bool,
    cancel: Arc<AtomicBool>,
) -> mpsc::Receiver<ScannedFileItem> {
    let (tx, rx) = mpsc::sync_channel::<ScannedFileItem>(STREAMING_WALKER_CHANNEL_CAP);
    let _ = thread::Builder::new()
        .name("sc-stream-walker".into())
        .spawn(move || {
            let mut sorted_roots = roots;
            sorted_roots.sort();
            for root in sorted_roots {
                if cancel.load(Ordering::Relaxed) || !root.exists() {
                    continue;
                }
                let Ok(meta) = fs::metadata(&root) else {
                    continue;
                };
                if meta.is_file() {
                    let name = root
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    if sanitize_relative_path(&name).is_ok() {
                        let _ = tx.send(ScannedFileItem {
                            relative_path: name,
                            absolute_path: root,
                            size: meta.len(),
                            mtime_100ns: file_mtime_100ns(&meta),
                        });
                    }
                    continue;
                }
                if meta.is_dir() {
                    let parent = root.parent().unwrap_or(root.as_path()).to_path_buf();
                    walk_dir_lexicographical(
                        &parent,
                        &root,
                        skip_build_caches,
                        &cancel,
                        &tx,
                    );
                }
            }
        });
    rx
}

fn walk_dir_lexicographical(
    base_parent: &Path,
    dir: &Path,
    skip_build_caches: bool,
    cancel: &AtomicBool,
    tx: &mpsc::SyncSender<ScannedFileItem>,
) {
    if cancel.load(Ordering::Relaxed) {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<(String, PathBuf, fs::Metadata)> = Vec::new();
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_dir() && skip_build_caches && is_build_cache_dir(&name) {
            continue;
        }
        entries.push((name, path, meta));
    }
    // Sort lexicographically for NTFS MFT B-tree insertion locality on the receiver.
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    for (_name, path, meta) in entries {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        if meta.is_dir() {
            walk_dir_lexicographical(base_parent, &path, skip_build_caches, cancel, tx);
        } else if meta.is_file() {
            let Ok(rel) = path.strip_prefix(base_parent) else {
                continue;
            };
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            if sanitize_relative_path(&rel_str).is_err() {
                continue;
            }
            if tx
                .send(ScannedFileItem {
                    relative_path: rel_str,
                    absolute_path: path,
                    size: meta.len(),
                    mtime_100ns: file_mtime_100ns(&meta),
                })
                .is_err()
            {
                return;
            }
        }
    }
}

/// Tracks confirmed transfer progress and triggers periodic disk checkpoints every `256 MiB`
/// for 100 GB+ resumable WAN transfers.
pub struct ResumeCheckpointTracker {
    interval_bytes: u64,
    confirmed_bytes: AtomicU64,
    last_checkpoint_bytes: AtomicU64,
    last_batch_id: AtomicU64,
}

impl Default for ResumeCheckpointTracker {
    fn default() -> Self {
        Self::new(RESUME_CHECKPOINT_INTERVAL_BYTES)
    }
}

impl ResumeCheckpointTracker {
    pub fn new(interval_bytes: u64) -> Self {
        Self {
            interval_bytes: interval_bytes.max(1),
            confirmed_bytes: AtomicU64::new(0),
            last_checkpoint_bytes: AtomicU64::new(0),
            last_batch_id: AtomicU64::new(0),
        }
    }

    /// Records `bytes` confirmed for `batch_id` and returns `Some(total_confirmed)` whenever
    /// a new checkpoint boundary (`256 MiB`) is crossed.
    pub fn record_confirmed(&self, batch_id: u64, bytes: u64) -> Option<u64> {
        self.last_batch_id.store(batch_id, Ordering::Relaxed);
        let total = self.confirmed_bytes.fetch_add(bytes, Ordering::SeqCst) + bytes;
        let last = self.last_checkpoint_bytes.load(Ordering::Relaxed);
        if total.saturating_sub(last) >= self.interval_bytes
            && self
                .last_checkpoint_bytes
                .compare_exchange(last, total, Ordering::SeqCst, Ordering::Relaxed)
                .is_ok()
        {
            return Some(total);
        }
        None
    }

    pub fn last_batch_id(&self) -> u64 {
        self.last_batch_id.load(Ordering::Relaxed)
    }

    pub fn confirmed_bytes(&self) -> u64 {
        self.confirmed_bytes.load(Ordering::Relaxed)
    }

    /// Atomically persists a compact `.scresume` checkpoint (`SCCHK1\n<session_id>\n<batch_id>\n<bytes>`)
    /// so a 100 GB transfer interrupted mid-way records its last verified flush boundary.
    pub fn write_checkpoint_file(
        path: &Path,
        session_id: u32,
        last_batch_id: u64,
        confirmed_bytes: u64,
    ) -> Result<(), String> {
        let tmp = path.with_extension("scresume.tmp");
        let content = format!("SCCHK1\n{session_id}\n{last_batch_id}\n{confirmed_bytes}\n");
        let mut f = File::create(&tmp)
            .map_err(|e| format!("Create resume checkpoint {:?}: {e}", tmp))?;
        f.write_all(content.as_bytes())
            .map_err(|e| format!("Write resume checkpoint {:?}: {e}", tmp))?;
        let _ = f.sync_all();
        drop(f);
        if path.exists() {
            let _ = fs::remove_file(path);
        }
        fs::rename(&tmp, path)
            .map_err(|e| format!("Finalize resume checkpoint {:?}: {e}", path))
    }

    /// Reads a persisted `.scresume` checkpoint file, returning `(session_id, last_batch_id, confirmed_bytes)`.
    pub fn read_checkpoint_file(path: &Path) -> Option<(u32, u64, u64)> {
        let text = fs::read_to_string(path).ok()?;
        let mut lines = text.lines();
        if lines.next()? != "SCCHK1" {
            return None;
        }
        let sid: u32 = lines.next()?.parse().ok()?;
        let bid: u64 = lines.next()?.parse().ok()?;
        let bytes: u64 = lines.next()?.parse().ok()?;
        Some((sid, bid, bytes))
    }

    /// Removes the `.scresume` checkpoint file once a transfer batch completes cleanly.
    pub fn remove_checkpoint_file(path: &Path) {
        let _ = fs::remove_file(path);
    }
}

/// Dual-lane stream allocation partitioning `total_streams` (`1..=8`) into:
/// - **Lane A (`large_file_streams`)**: up to 6 streams for files `> 256 KiB`.
/// - **Lane B (`small_batch_streams`)**: up to 2 streams for `SmallFileBatch` packets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DualLaneAllocation {
    pub large_file_streams: usize,
    pub small_batch_streams: usize,
}

impl DualLaneAllocation {
    pub fn partition(total_streams: usize, has_large: bool, has_small: bool) -> Self {
        let total = total_streams.clamp(1, 8);
        match (has_large, has_small) {
            (true, true) if total >= 3 => {
                let small = if total >= 6 { 2 } else { 1 };
                Self {
                    large_file_streams: (total - small).min(6),
                    small_batch_streams: small,
                }
            }
            (true, true) => Self {
                large_file_streams: 1,
                small_batch_streams: 1,
            },
            (true, false) => Self {
                large_file_streams: total.min(6),
                small_batch_streams: 0,
            },
            (false, true) => Self {
                large_file_streams: 0,
                small_batch_streams: total.min(2),
            },
            (false, false) => Self {
                large_file_streams: 0,
                small_batch_streams: 0,
            },
        }
    }
}

/// Runs Lane A (large files) and Lane B (small-file batches) concurrently on two scoped worker
/// threads so WAN bandwidth and small-file disk IOPS overlap instead of running sequentially.
pub fn run_dual_lane_concurrent<FLarge, FSmall, RL, RS>(
    large_lane: FLarge,
    small_lane: FSmall,
) -> Result<(RL, RS), String>
where
    FLarge: FnOnce() -> Result<RL, String> + Send,
    FSmall: FnOnce() -> Result<RS, String> + Send,
    RL: Send,
    RS: Send,
{
    thread::scope(|s| {
        let h_large = s.spawn(large_lane);
        let h_small = s.spawn(small_lane);
        let res_large = h_large
            .join()
            .map_err(|_| "Dual-lane large-file thread panicked".to_string())??;
        let res_small = h_small
            .join()
            .map_err(|_| "Dual-lane small-batch thread panicked".to_string())??;
        Ok((res_large, res_small))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "supercopy_sfb_{name}_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn pack_and_unpack_1000_tiny_files_with_dircache_and_parallel_writers() {
        let dir = scratch_dir("1000_files");
        let dst = dir.join("out");
        fs::create_dir_all(&dst).unwrap();

        let mut packer = SmallFilePacker::default();
        let mut packets = Vec::new();
        let mut expected: Vec<(String, Vec<u8>)> = Vec::with_capacity(1000);

        for i in 0..1000usize {
            let folder = format!("pkg_{:02}/sub_{:02}", i % 10, (i / 10) % 5);
            let rel = format!("{folder}/file_{i:04}.txt");
            let data = match i {
                0 => Vec::new(),                                         // 0 bytes
                1 => vec![b'X'],                                         // 1 byte
                2 => "4KB-block-content!".repeat(228).into_bytes(),      // ~4 KiB
                3 => vec![b'Z'; SMALL_FILE_THRESHOLD_BYTES as usize],    // exact 256 KiB
                _ => format!("Entry #{i} repetitive source code payload line\n")
                    .repeat(4)
                    .into_bytes(),
            };
            expected.push((rel.clone(), data.clone()));
            if let Some(pkt) = packer.push_file(&rel, 133_500_000_000_000_000, &data).unwrap() {
                packets.push(pkt);
            }
        }
        if let Some(last) = packer.flush() {
            packets.push(last);
        }
        assert!(!packets.is_empty());

        let receiver = SmallFileBatchReceiver::new(dst.clone(), 6);
        let mut total_acked = 0u32;
        for pkt in &packets {
            // Wire round-trip check
            let wire = pkt.to_wire_bytes();
            let decoded = SmallFileBatchPacket::from_wire_bytes(&wire).unwrap();
            let ack = receiver.write_batch(&decoded).unwrap();
            total_acked += ack.files_written;
        }

        assert_eq!(total_acked, 1000);
        // Only 50 unique leaf subdirectories exist across 1000 files -> DirCache deduplicated 950 checks!
        assert!(receiver.dir_cache().cached_count() <= 50);

        for (rel, data) in expected {
            let written = fs::read(dst.join(&rel)).unwrap();
            assert_eq!(written, data, "mismatch on {rel}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn incompressible_batch_falls_back_to_raw_flag_and_traversal_is_rejected() {
        let mut packer = SmallFilePacker::default();
        // Fill with pseudo-random bytes
        let mut rng: u64 = 0x1234_5678_9ABC_DEF0;
        let mut rnd = vec![0u8; 32 * 1024];
        for b in &mut rnd {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            *b = (rng & 0xFF) as u8;
        }
        assert!(packer.push_file("rand.bin", 0, &rnd).unwrap().is_none());
        let pkt = packer.flush().unwrap();
        assert_eq!(pkt.compression, CompressionFlag::Raw);

        // Path traversal rejected at packer & receiver
        assert!(packer.push_file("../evil.exe", 0, b"x").is_err());
        assert!(packer.push_file("C:\\evil.exe", 0, b"x").is_err());
        assert!(packer.push_file("sub/CON.txt", 0, b"x").is_err());
    }

    #[test]
    fn duplicate_of_tracker_and_local_copy_file_w_clone_work_and_block_traversal() {
        let dir = scratch_dir("dedupe");
        let src = dir.join("src");
        let dst = dir.join("dst");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dst).unwrap();

        let data = b"identical compiled artifact bytes 1234567890".repeat(200);
        let f1 = src.join("a.rlib");
        let f2 = src.join("b.rlib");
        fs::write(&f1, &data).unwrap();
        fs::write(&f2, &data).unwrap();

        let mut tracker = SessionDedupeTracker::new();
        assert!(tracker
            .check_or_register("deps/a.rlib", &f1, data.len() as u64)
            .unwrap()
            .is_none());
        let dup = tracker
            .check_or_register("deps/b.rlib", &f2, data.len() as u64)
            .unwrap()
            .expect("second identical file must emit DuplicateOf");
        assert_eq!(dup.source_rel_path, "deps/a.rlib");
        assert_eq!(dup.target_rel_path, "deps/b.rlib");

        // Simulate receiver already having deps/a.rlib
        let cache = DirCache::new();
        cache.ensure_dir(&dst.join("deps")).unwrap();
        fs::write(dst.join("deps").join("a.rlib"), &data).unwrap();

        apply_duplicate_local_clone(&dst, &dup, &cache).unwrap();
        assert_eq!(fs::read(dst.join("deps").join("b.rlib")).unwrap(), data);

        // Traversal attempt in DuplicateOf must be blocked
        let evil = DuplicateOfEntry {
            source_rel_path: "deps/a.rlib".to_string(),
            target_rel_path: "../../evil.exe".to_string(),
            size: data.len() as u64,
        };
        assert!(apply_duplicate_local_clone(&dst, &evil, &cache).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn streaming_walker_sorts_lexicographically_and_skips_build_caches() {
        let dir = scratch_dir("walker");
        let proj = dir.join("proj");
        fs::create_dir_all(proj.join("src")).unwrap();
        fs::create_dir_all(proj.join("node_modules/pkg")).unwrap();
        fs::create_dir_all(proj.join("target/debug")).unwrap();
        fs::write(proj.join("src/z.rs"), b"z").unwrap();
        fs::write(proj.join("src/a.rs"), b"a").unwrap();
        fs::write(proj.join("node_modules/pkg/index.js"), b"huge").unwrap();
        fs::write(proj.join("target/debug/app.exe"), b"bin").unwrap();

        let rx = spawn_streaming_walker(vec![proj], true, Arc::new(AtomicBool::new(false)));
        let paths: Vec<String> = rx.into_iter().map(|i| i.relative_path).collect();
        assert_eq!(paths, vec!["proj/src/a.rs", "proj/src/z.rs"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dual_lane_allocation_and_concurrent_execution() {
        assert_eq!(
            DualLaneAllocation::partition(8, true, true),
            DualLaneAllocation {
                large_file_streams: 6,
                small_batch_streams: 2,
            }
        );
        let (a, b) = run_dual_lane_concurrent(|| Ok(6usize), || Ok(2usize)).unwrap();
        assert_eq!((a, b), (6, 2));

        let ckpt = ResumeCheckpointTracker::new(100);
        assert_eq!(ckpt.record_confirmed(1, 60), None);
        assert_eq!(ckpt.record_confirmed(2, 50), Some(110));
        assert_eq!(ckpt.last_batch_id(), 2);

        let dir = scratch_dir("ckpt");
        let ckpt_path = dir.join(".supercopy.scresume");
        ResumeCheckpointTracker::write_checkpoint_file(&ckpt_path, 0xABCD, 2, 110).unwrap();
        assert_eq!(
            ResumeCheckpointTracker::read_checkpoint_file(&ckpt_path),
            Some((0xABCD, 2, 110))
        );
        ResumeCheckpointTracker::remove_checkpoint_file(&ckpt_path);
        assert!(!ckpt_path.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parallel_small_file_reader_and_pipelined_ack_window_under_20ms_rtt() {
        use std::collections::VecDeque;
        use std::time::{Duration, Instant};

        assert_eq!(DEFAULT_PACKED_ACK_WINDOW, 8);
        assert_eq!(DEFAULT_RECEIVER_WRITER_THREADS, 16);

        let root = scratch_dir("rtt20_pipeline");
        let src_dir = root.join("src");
        let dst_dir = root.join("dst");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&dst_dir).unwrap();

        let mut work = Vec::new();
        for i in 0..64usize {
            let rel = format!("sub_{}/file_{i:03}.bin", i % 4);
            let p = src_dir.join(&rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            let payload = vec![(i as u8).wrapping_mul(17); 4096];
            fs::write(&p, &payload).unwrap();
            work.push((rel, p, 4096u64));
        }

        let reader = ParallelSmallFileReader::spawn(work, Arc::new(AtomicBool::new(false)), 8);
        // Use a small 64 KiB arena so 64 * 4 KiB = 256 KiB produces >= 4 batches to exercise pipelining.
        let mut packer = SmallFilePacker::new(64 * 1024, DEFAULT_MIN_SAVINGS_PCT);
        let mut packets = Vec::new();
        while let Some(fetched) = reader.next_file() {
            let data = fetched.data.expect("parallel read succeeds");
            assert_eq!(data.len(), 4096);
            if let Some(pkt) = packer.push_file(&fetched.meta, 0, &data).unwrap() {
                packets.push(pkt);
            }
        }
        if let Some(pkt) = packer.flush() {
            packets.push(pkt);
        }
        assert!(packets.len() >= 4, "expected multiple SCFB batches");

        // Simulate a 20ms RTT receiver channel with PACKED_ACK_WINDOW = 8 pipelining.
        let (tx_pkt, rx_pkt) = mpsc::channel::<SmallFileBatchPacket>();
        let (tx_ack, rx_ack) = mpsc::channel::<BatchAck>();
        let dst_clone = dst_dir.clone();
        let recv_thread = thread::spawn(move || {
            let receiver = SmallFileBatchReceiver::new(dst_clone, DEFAULT_RECEIVER_WRITER_THREADS);
            while let Ok(pkt) = rx_pkt.recv() {
                // Simulated 20ms RTT delay before ACK arrives at sender.
                thread::sleep(Duration::from_millis(20));
                let ack = receiver.write_batch(&pkt).expect("write_batch succeeds");
                tx_ack.send(ack).unwrap();
            }
        });

        let started = Instant::now();
        let mut inflight = VecDeque::with_capacity(DEFAULT_PACKED_ACK_WINDOW);
        let total_packets = packets.len();
        for pkt in packets {
            let bid = pkt.batch_id;
            tx_pkt.send(pkt).unwrap();
            inflight.push_back(bid);
            if inflight.len() >= DEFAULT_PACKED_ACK_WINDOW {
                let oldest = inflight.pop_front().unwrap();
                let ack = rx_ack.recv().unwrap();
                assert_eq!(ack.batch_id, oldest);
            }
        }
        drop(tx_pkt);
        while let Some(oldest) = inflight.pop_front() {
            let ack = rx_ack.recv().unwrap();
            assert_eq!(ack.batch_id, oldest);
        }
        recv_thread.join().unwrap();
        let elapsed = started.elapsed();
        assert!(total_packets >= 4);
        // Verify every single file was written intact by the 16-thread receiver pool.
        for i in 0..64usize {
            let rel = format!("sub_{}/file_{i:03}.bin", i % 4);
            let got = fs::read(dst_dir.join(&rel)).unwrap();
            assert_eq!(got, vec![(i as u8).wrapping_mul(17); 4096]);
        }
        let _ = elapsed;
        let _ = fs::remove_dir_all(&root);
    }
}
