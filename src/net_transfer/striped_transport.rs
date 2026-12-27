//! High-BDP WinSock Tuning, 3-Stage Pipelined Multi-Stream Chunk Striping & Fast Incremental Skip
//! (`src/net_transfer/striped_transport.rs`).
//!
//! Zero external crates; 100% Windows 7 SP1+ compatible (`WinSock2`, `SetFilePointerEx`,
//! `SetEndOfFile`, `GetFileAttributesExW`, dynamic `ntdll.dll` compression).

use crate::net_transfer::mmap_cache::OutgoingFileReader;
use crate::net_transfer::ntdll_compress::{
    decompress_buffer, should_skip_extension, CompressionFlag, NtdllCompressor,
    DEFAULT_MIN_SAVINGS_PCT,
};
use crate::net_transfer::protocol::CngSha256;
use crate::net_transfer::wan_crypto::{
    EncryptedFrameCodec, EncryptedFrameKind, MAX_DATA_CHUNK_LEN,
};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::TcpStream;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, AsRawSocket};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::Duration;
use windows::core::PCWSTR;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Networking::WinSock::{
    setsockopt, SOCKET, SOL_SOCKET, SO_KEEPALIVE, SO_RCVBUF, SO_SNDBUF,
};
use windows::Win32::Storage::FileSystem::{
    GetFileAttributesExW, GetFileExInfoStandard, SetEndOfFile, SetFilePointerEx, FILE_BEGIN,
    FILE_SHARE_READ, FILE_SHARE_WRITE, WIN32_FILE_ATTRIBUTE_DATA,
};

/// Default high-BDP WinSock send/recv buffer (`8 MiB`).
pub const DEFAULT_HIGH_BDP_SOCKET_BUF_BYTES: i32 = 8 * 1024 * 1024;
/// Maximum high-BDP WinSock send/recv buffer for unlimited/WAN mode (`16 MiB`).
pub const MAX_HIGH_BDP_SOCKET_BUF_BYTES: i32 = 16 * 1024 * 1024;
/// Default reusable TCP framing slice buffer (`256 KiB`).
pub const HIGH_BDP_IO_SLICE_BYTES: usize = 256 * 1024;
/// Default indexed chunk size for multi-stream striping (`1 MiB`).
pub const DEFAULT_STRIPE_CHUNK_BYTES: usize = 1024 * 1024;
/// Unlimited-mode large-file stripe chunk size (`2 MiB`).
pub const UNLIMITED_STRIPE_CHUNK_BYTES: usize = 2 * 1024 * 1024;
/// Maximum parallel TCP stripe streams per session (supports up to 128 simultaneous lanes).
pub const MAX_STRIPE_STREAMS: usize = 128;

/// First & last window prioritized for streamable media containers (`4 MiB` head + `4 MiB` tail)
/// so MP4 `moov` / MKV `Cues` index atoms arrive at ~2% progress and players (VLC/PotPlayer)
/// can preview playback while the remaining middle chunks stream in the background.
pub const MEDIA_PREVIEW_PRIORITY_BYTES: u64 = 4 * 1024 * 1024;

/// Returns `true` for video container formats that benefit from first+last 4 MiB chunk priority.
pub fn is_streamable_media_path(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "mp4" | "mkv" | "mov" | "m4v" | "webm"
    )
}

/// Computes the ordered chunk dispatch schedule `(chunk_index, byte_offset, byte_len)` for a file.
///
/// When `prioritize_media_ends` is `true` and the file is larger than `2 * MEDIA_PREVIEW_PRIORITY_BYTES`,
/// schedules the **first 4 MiB** chunks, then the **last 4 MiB** chunks (so `moov`/index metadata
/// lands immediately), followed by the middle chunks sequentially from start to end.
pub fn build_chunk_schedule(
    total_size: u64,
    chunk_size: usize,
    prioritize_media_ends: bool,
) -> Vec<(u64, u64, usize)> {
    let cs = chunk_size.max(1) as u64;
    if total_size == 0 {
        return Vec::new();
    }
    let total_chunks = total_size.div_ceil(cs);
    let make = |idx: u64| {
        let off = idx * cs;
        let len = (total_size - off).min(cs) as usize;
        (idx, off, len)
    };
    if !prioritize_media_ends || total_size <= MEDIA_PREVIEW_PRIORITY_BYTES * 2 {
        return (0..total_chunks).map(make).collect();
    }
    let head_chunks = MEDIA_PREVIEW_PRIORITY_BYTES.div_ceil(cs).min(total_chunks);
    let tail_chunks = MEDIA_PREVIEW_PRIORITY_BYTES
        .div_ceil(cs)
        .min(total_chunks.saturating_sub(head_chunks));
    let tail_start = total_chunks - tail_chunks;

    let mut schedule = Vec::with_capacity(total_chunks as usize);
    for idx in 0..head_chunks {
        schedule.push(make(idx));
    }
    for idx in tail_start..total_chunks {
        schedule.push(make(idx));
    }
    for idx in head_chunks..tail_start {
        schedule.push(make(idx));
    }
    schedule
}

/// Wire magic for an indexed striped chunk header.
pub const STRIPE_CHUNK_MAGIC: [u8; 4] = *b"SCCH";
/// Encoded size of [`StripedChunkHeader`] in bytes.
pub const STRIPE_CHUNK_HEADER_LEN: usize = 33;

/// Configures a `TcpStream` for high-BDP WAN / Cloudflare Tunnel saturation:
/// `TCP_NODELAY = 1`, `SO_KEEPALIVE = 1`, and `SO_SNDBUF` / `SO_RCVBUF` (`8–16 MiB`).
pub fn configure_high_bdp_tcp_stream(stream: &TcpStream, timeout_secs: u64, socket_buf_bytes: i32) {
    let _ = stream.set_nodelay(true);
    let to = Some(Duration::from_secs(timeout_secs.max(10)));
    let _ = stream.set_read_timeout(to);
    let _ = stream.set_write_timeout(to);
    let clamped_buf = socket_buf_bytes.clamp(2 * 1024 * 1024, MAX_HIGH_BDP_SOCKET_BUF_BYTES);
    unsafe {
        let raw = SOCKET(stream.as_raw_socket() as usize);
        let enable: i32 = 1;
        let enable_bytes = core::slice::from_raw_parts(
            &enable as *const i32 as *const u8,
            core::mem::size_of::<i32>(),
        );
        let _ = setsockopt(raw, SOL_SOCKET, SO_KEEPALIVE, Some(enable_bytes));

        let buf_bytes = core::slice::from_raw_parts(
            &clamped_buf as *const i32 as *const u8,
            core::mem::size_of::<i32>(),
        );
        let _ = setsockopt(raw, SOL_SOCKET, SO_SNDBUF, Some(buf_bytes));
        let _ = setsockopt(raw, SOL_SOCKET, SO_RCVBUF, Some(buf_bytes));
    }
}

/// Pre-allocates `total_size` bytes on disk using Win32 `SetFilePointerEx` + `SetEndOfFile`
/// so parallel out-of-order chunk writes avoid NTFS fragmentation.
pub fn preallocate_file_win32(file: &File, total_size: u64) -> Result<(), String> {
    if total_size == 0 {
        return Ok(());
    }
    let size_i64 = i64::try_from(total_size)
        .map_err(|_| format!("File size {} exceeds i64 limit", total_size))?;
    unsafe {
        let handle = HANDLE(file.as_raw_handle() as *mut core::ffi::c_void);
        SetFilePointerEx(handle, size_i64, None, FILE_BEGIN)
            .map_err(|e| format!("SetFilePointerEx({total_size}) failed: {e}"))?;
        SetEndOfFile(handle).map_err(|e| format!("SetEndOfFile({total_size}) failed: {e}"))?;
        // Reset file pointer to 0 for subsequent operations.
        let _ = SetFilePointerEx(handle, 0, None, FILE_BEGIN);
    }
    Ok(())
}

/// Fast incremental skip check via a single `GetFileAttributesExW` syscall (zero `CreateFileW` open).
///
/// Returns `Ok(true)` if `dest_path` already exists with exact `expected_size` and matching
/// `expected_mtime_100ns` (when `expected_mtime_100ns > 0`), or `Ok(false)` otherwise.
pub fn check_file_unchanged_fast(
    dest_path: &Path,
    expected_size: u64,
    expected_mtime_100ns: u64,
) -> bool {
    let mut wide: Vec<u16> = dest_path
        .as_os_str()
        .to_string_lossy()
        .encode_utf16()
        .collect();
    wide.push(0);
    let mut data = WIN32_FILE_ATTRIBUTE_DATA::default();
    let ok = unsafe {
        GetFileAttributesExW(
            PCWSTR::from_raw(wide.as_ptr()),
            GetFileExInfoStandard,
            &mut data as *mut _ as *mut core::ffi::c_void,
        )
        .is_ok()
    };
    if !ok {
        return false;
    }
    // Reject directories (FILE_ATTRIBUTE_DIRECTORY = 0x10)
    if (data.dwFileAttributes & 0x10) != 0 {
        return false;
    }
    let actual_size = ((data.nFileSizeHigh as u64) << 32) | (data.nFileSizeLow as u64);
    if actual_size != expected_size {
        return false;
    }
    if expected_mtime_100ns == 0 {
        return true;
    }
    let actual_mtime =
        ((data.ftLastWriteTime.dwHighDateTime as u64) << 32) | (data.ftLastWriteTime.dwLowDateTime as u64);
    // Allow <= 2s FAT/NTFS timestamp rounding tolerance (20_000_000 * 100ns)
    actual_mtime.abs_diff(expected_mtime_100ns) <= 20_000_000
}

/// Fixed 33-byte wire header for an indexed striped file chunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StripedChunkHeader {
    pub file_id: u32,
    pub chunk_index: u64,
    pub offset: u64,
    pub uncompressed_len: u32,
    pub payload_len: u32,
    pub compression: CompressionFlag,
}

impl StripedChunkHeader {
    pub fn to_bytes(self) -> [u8; STRIPE_CHUNK_HEADER_LEN] {
        let mut out = [0u8; STRIPE_CHUNK_HEADER_LEN];
        out[0..4].copy_from_slice(&STRIPE_CHUNK_MAGIC);
        out[4..8].copy_from_slice(&self.file_id.to_le_bytes());
        out[8..16].copy_from_slice(&self.chunk_index.to_le_bytes());
        out[16..24].copy_from_slice(&self.offset.to_le_bytes());
        out[24..28].copy_from_slice(&self.uncompressed_len.to_le_bytes());
        out[28..32].copy_from_slice(&self.payload_len.to_le_bytes());
        out[32] = self.compression as u8;
        out
    }

    pub fn from_bytes(buf: &[u8]) -> Result<Self, String> {
        if buf.len() < STRIPE_CHUNK_HEADER_LEN {
            return Err("Truncated striped chunk header".to_string());
        }
        if buf[0..4] != STRIPE_CHUNK_MAGIC {
            return Err("Invalid striped chunk magic".to_string());
        }
        let file_id = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
        let chunk_index = u64::from_le_bytes([
            buf[8], buf[9], buf[10], buf[11], buf[12], buf[13], buf[14], buf[15],
        ]);
        let offset = u64::from_le_bytes([
            buf[16], buf[17], buf[18], buf[19], buf[20], buf[21], buf[22], buf[23],
        ]);
        let uncompressed_len = u32::from_le_bytes([buf[24], buf[25], buf[26], buf[27]]);
        let payload_len = u32::from_le_bytes([buf[28], buf[29], buf[30], buf[31]]);
        let compression = CompressionFlag::from_u8(buf[32])?;

        if (uncompressed_len as usize) > MAX_DATA_CHUNK_LEN
            || (payload_len as usize) > MAX_DATA_CHUNK_LEN
        {
            return Err(format!(
                "Striped chunk exceeds Anti-DoS cap ({uncompressed_len}/{payload_len} > {MAX_DATA_CHUNK_LEN})"
            ));
        }

        Ok(Self {
            file_id,
            chunk_index,
            offset,
            uncompressed_len,
            payload_len,
            compression,
        })
    }
}

/// Encodes one chunk (header + payload) into a single contiguous wire buffer.
pub fn encode_striped_chunk(hdr: StripedChunkHeader, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(STRIPE_CHUNK_HEADER_LEN + payload.len());
    out.extend_from_slice(&hdr.to_bytes());
    out.extend_from_slice(payload);
    out
}

/// Decodes and decompresses one chunk from a contiguous wire buffer.
pub fn decode_striped_chunk(wire: &[u8]) -> Result<(StripedChunkHeader, Vec<u8>), String> {
    let hdr = StripedChunkHeader::from_bytes(wire)?;
    let expected_end = STRIPE_CHUNK_HEADER_LEN
        .checked_add(hdr.payload_len as usize)
        .ok_or_else(|| "Chunk length overflow".to_string())?;
    if wire.len() < expected_end {
        return Err("Truncated striped chunk payload".to_string());
    }
    let body = &wire[STRIPE_CHUNK_HEADER_LEN..expected_end];
    let plain = decompress_buffer(hdr.compression, body, hdr.uncompressed_len as usize)?;
    Ok((hdr, plain))
}

/// One raw disk-read chunk passed between Pipeline Stage 1 (Disk) -> Stage 2 (Compress/Encrypt).
struct RawDiskChunk {
    chunk_index: u64,
    offset: u64,
    len: usize,
    buf: Vec<u8>,
}

/// One prepared wire chunk passed between Stage 2 (Compress) -> Stage 3 (Parallel Socket Senders).
struct PreparedStripeChunk {
    hdr: StripedChunkHeader,
    payload: Vec<u8>,
}

/// Summary returned after striped multi-stream file transmission or reception.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StripedTransferStats {
    pub total_chunks: u64,
    pub uncompressed_bytes: u64,
    pub wire_bytes: u64,
    pub sha256: [u8; 32],
}

/// Sends a large file across `streams` (`1..=8` parallel TCP connections) using a 3-stage
/// bounded-channel pipeline with reusable disk buffers:
/// - **Stage 1 (Disk Reader Thread)**: reads chunks sequentially from `src_path`, updates SHA-256,
///   reuses pooled buffers returned from Stage 2.
/// - **Stage 2 (Compression Thread)**: applies `ntdll.dll` Smart-Skip compression (bypassing
///   pre-compressed extensions or chunks below `min_savings_pct`).
/// - **Stage 3 (Parallel Stream Workers)**: drains prepared chunks across all active TCP streams
///   concurrently (optionally encrypted per-stream with `EncryptedFrameCodec`).
///
/// Each stream ends with a 0-length sentinel chunk (`uncompressed_len == 0, payload_len == 0,
/// chunk_index == u64::MAX`) so receivers cleanly exit per-stream loops.
pub fn send_file_striped_3stage(
    src_path: &Path,
    file_id: u32,
    streams: Vec<(TcpStream, Option<EncryptedFrameCodec>)>,
    chunk_size: usize,
    enable_compression: bool,
    cancel: &Arc<AtomicBool>,
    progress: Arc<dyn Fn(u64) + Send + Sync>,
) -> Result<StripedTransferStats, String> {
    if streams.is_empty() {
        return Err("At least one TCP stream is required for striped send".to_string());
    }
    let stream_count = streams.len().min(MAX_STRIPE_STREAMS);
    let scaled_buf: i32 = crate::net_transfer::udp_transport::scaled_socket_buf_bytes(
        stream_count,
        DEFAULT_HIGH_BDP_SOCKET_BUF_BYTES,
        256 * 1024,
    );
    for (stream, _) in &streams {
        let _ = stream.set_nodelay(true);
        unsafe {
            let raw = SOCKET(stream.as_raw_socket() as usize);
            let buf_bytes = core::slice::from_raw_parts(
                &scaled_buf as *const i32 as *const u8,
                core::mem::size_of::<i32>(),
            );
            let _ = setsockopt(raw, SOL_SOCKET, SO_SNDBUF, Some(buf_bytes));
            let _ = setsockopt(raw, SOL_SOCKET, SO_RCVBUF, Some(buf_bytes));
        }
    }
    let chunk_cap = chunk_size.clamp(64 * 1024, MAX_DATA_CHUNK_LEN.min(2 * 1024 * 1024));
    let skip_ext = !enable_compression || should_skip_extension(src_path);

    // Bounded channels + reusable buffer pool (cap at 32 chunks so 128 streams stay memory-safe)
    let pool_size = (stream_count * 2).clamp(4, 32);
    let (free_tx, free_rx) = mpsc::sync_channel::<Vec<u8>>(pool_size);
    for _ in 0..pool_size {
        let _ = free_tx.send(vec![0u8; chunk_cap]);
    }
    let (stage1_tx, stage1_rx) = mpsc::sync_channel::<RawDiskChunk>(4);
    let (stage2_tx, stage2_rx) =
        mpsc::sync_channel::<PreparedStripeChunk>((stream_count * 2).clamp(8, 128));

    let cancel_s1 = Arc::clone(cancel);
    let src_owned = src_path.to_path_buf();
    let total_chunks_atomic = Arc::new(AtomicU64::new(0));
    let total_chunks_s1 = Arc::clone(&total_chunks_atomic);

    // Stage 1: Disk read (with shared mmap for >= 4 MiB files + first/last 4 MiB media preview
    // priority for .mp4/.mkv) + CNG SHA-256
    let reader_handle = thread::Builder::new()
        .name("sc-stripe-disk".into())
        .spawn(move || -> Result<(u64, [u8; 32]), String> {
            let total_size = std::fs::metadata(&src_owned)
                .map_err(|e| format!("Metadata {:?} failed: {e}", src_owned))?
                .len();
            let mut file = OutgoingFileReader::open(&src_owned, total_size)?;
            let prioritize_media = is_streamable_media_path(&src_owned)
                && total_size > MEDIA_PREVIEW_PRIORITY_BYTES * 2;
            let schedule = build_chunk_schedule(total_size, chunk_cap, prioritize_media);

            // Compute sequential SHA-256 over the source file (fast when sequential, or single pass
            // when media-end priority reorders chunks).
            let mut hasher = CngSha256::new()?;
            if prioritize_media {
                let mut hbuf = vec![0u8; HIGH_BDP_IO_SLICE_BYTES];
                loop {
                    if cancel_s1.load(Ordering::Relaxed) {
                        return Err("Striped send cancelled".to_string());
                    }
                    let n = file
                        .read(&mut hbuf)
                        .map_err(|e| format!("Hash source failed: {e}"))?;
                    if n == 0 {
                        break;
                    }
                    hasher.update(&hbuf[..n])?;
                }
            }

            let mut sent_chunks = 0u64;
            for (chunk_index, offset, want_len) in schedule {
                if cancel_s1.load(Ordering::Relaxed) {
                    return Err("Striped send cancelled".to_string());
                }
                let mut buf = free_rx
                    .recv()
                    .unwrap_or_else(|_| vec![0u8; chunk_cap]);
                if buf.len() < want_len {
                    buf.resize(want_len, 0);
                }
                if prioritize_media {
                    file.seek(SeekFrom::Start(offset))
                        .map_err(|e| format!("Seek source offset {offset} failed: {e}"))?;
                }
                file.read_exact(&mut buf[..want_len])
                    .map_err(|e| format!("Read source failed: {e}"))?;
                if !prioritize_media {
                    hasher.update(&buf[..want_len])?;
                }
                let item = RawDiskChunk {
                    chunk_index,
                    offset,
                    len: want_len,
                    buf,
                };
                if stage1_tx.send(item).is_err() {
                    return Err("Stage 2 receiver dropped".to_string());
                }
                sent_chunks += 1;
            }
            total_chunks_s1.store(sent_chunks, Ordering::SeqCst);
            let digest = hasher.finalize()?;
            Ok((total_size, digest))
        })
        .map_err(|e| format!("Spawn Stage 1 disk thread failed: {e}"))?;

    // Stage 2: Native ntdll.dll Smart-Skip compression + return disk buffer to pool
    let cancel_s2 = Arc::clone(cancel);
    let wire_bytes_atomic = Arc::new(AtomicU64::new(0));
    let wire_bytes_s2 = Arc::clone(&wire_bytes_atomic);
    let comp_handle = thread::Builder::new()
        .name("sc-stripe-comp".into())
        .spawn(move || -> Result<(), String> {
            let mut compressor = NtdllCompressor::new();
            while let Ok(raw) = stage1_rx.recv() {
                if cancel_s2.load(Ordering::Relaxed) {
                    return Err("Striped send cancelled".to_string());
                }
                let slice = &raw.buf[..raw.len];
                let (flag, payload) = if skip_ext {
                    (CompressionFlag::Raw, slice.to_vec())
                } else {
                    compressor.compress_smart(slice, DEFAULT_MIN_SAVINGS_PCT)
                };
                // Immediately recycle the large disk buffer back to Stage 1
                let _ = free_tx.try_send(raw.buf);

                let hdr = StripedChunkHeader {
                    file_id,
                    chunk_index: raw.chunk_index,
                    offset: raw.offset,
                    uncompressed_len: raw.len as u32,
                    payload_len: payload.len() as u32,
                    compression: flag,
                };
                wire_bytes_s2.fetch_add(
                    (STRIPE_CHUNK_HEADER_LEN + payload.len()) as u64,
                    Ordering::Relaxed,
                );
                if stage2_tx.send(PreparedStripeChunk { hdr, payload }).is_err() {
                    return Err("Stage 3 socket workers dropped".to_string());
                }
            }
            Ok(())
        })
        .map_err(|e| format!("Spawn Stage 2 compression thread failed: {e}"))?;

    // Stage 3: Parallel TCP socket writers (1..=8 streams) pulling from shared Stage-2 queue
    let shared_rx = Arc::new(Mutex::new(stage2_rx));
    let mut worker_handles = Vec::with_capacity(stream_count);
    for (idx, (mut stream, mut codec)) in streams.into_iter().take(stream_count).enumerate() {
        let rx_clone = Arc::clone(&shared_rx);
        let cancel_s3 = Arc::clone(cancel);
        let progress_s3 = Arc::clone(&progress);
        let h = thread::Builder::new()
            .name(format!("sc-stripe-tx-{idx}"))
            .spawn(move || -> Result<(), String> {
                loop {
                    if cancel_s3.load(Ordering::Relaxed) {
                        return Err("Striped send cancelled".to_string());
                    }
                    let next = {
                        let guard = rx_clone.lock().unwrap_or_else(|p| p.into_inner());
                        guard.recv()
                    };
                    match next {
                        Ok(chunk) => {
                            let carried = chunk.hdr.uncompressed_len as u64;
                            write_striped_wire_chunk(
                                &mut stream,
                                codec.as_mut(),
                                chunk.hdr,
                                &chunk.payload,
                            )?;
                            // File-byte progress (not wire bytes) so the UI rate/ETA matches the
                            // user's total; this is what used to be missing for Lane A entirely.
                            progress_s3(carried);
                        }
                        Err(_) => break,
                    }
                }
                // Send per-stream EOF sentinel
                let eof = StripedChunkHeader {
                    file_id,
                    chunk_index: u64::MAX,
                    offset: 0,
                    uncompressed_len: 0,
                    payload_len: 0,
                    compression: CompressionFlag::Raw,
                };
                write_striped_wire_chunk(&mut stream, codec.as_mut(), eof, &[])?;
                let _ = stream.flush();
                Ok(())
            })
            .map_err(|e| format!("Spawn Stage 3 worker {idx} failed: {e}"))?;
        worker_handles.push(h);
    }

    let (uncompressed_bytes, sha256) = reader_handle
        .join()
        .map_err(|_| "Stage 1 disk thread panicked".to_string())??;
    comp_handle
        .join()
        .map_err(|_| "Stage 2 compression thread panicked".to_string())??;
    for h in worker_handles {
        h.join()
            .map_err(|_| "Stage 3 socket worker panicked".to_string())??;
    }

    Ok(StripedTransferStats {
        total_chunks: total_chunks_atomic.load(Ordering::SeqCst),
        uncompressed_bytes,
        wire_bytes: wire_bytes_atomic.load(Ordering::SeqCst),
        sha256,
    })
}

fn write_striped_wire_chunk(
    stream: &mut TcpStream,
    codec: Option<&mut EncryptedFrameCodec>,
    hdr: StripedChunkHeader,
    payload: &[u8],
) -> Result<(), String> {
    if let Some(enc) = codec {
        let wire = encode_striped_chunk(hdr, payload);
        enc.write_frame(stream, EncryptedFrameKind::DataChunk, &wire)?;
    } else {
        stream
            .write_all(&hdr.to_bytes())
            .map_err(|e| format!("Write stripe header failed: {e}"))?;
        if !payload.is_empty() {
            stream
                .write_all(payload)
                .map_err(|e| format!("Write stripe payload failed: {e}"))?;
        }
    }
    Ok(())
}

fn read_striped_wire_chunk(
    stream: &mut TcpStream,
    codec: Option<&mut EncryptedFrameCodec>,
    scratch: &mut Vec<u8>,
) -> Result<(StripedChunkHeader, Vec<u8>), String> {
    if let Some(enc) = codec {
        let (_kind, wire) = enc.read_frame(stream)?;
        decode_striped_chunk(&wire)
    } else {
        let mut hbuf = [0u8; STRIPE_CHUNK_HEADER_LEN];
        stream
            .read_exact(&mut hbuf)
            .map_err(|e| format!("Read stripe header failed: {e}"))?;
        let hdr = StripedChunkHeader::from_bytes(&hbuf)?;
        let plen = hdr.payload_len as usize;
        scratch.resize(plen, 0);
        if plen > 0 {
            stream
                .read_exact(scratch)
                .map_err(|e| format!("Read stripe payload failed: {e}"))?;
        }
        let plain = decompress_buffer(hdr.compression, scratch, hdr.uncompressed_len as usize)?;
        Ok((hdr, plain))
    }
}

/// Receives a striped file across `1..=8` parallel TCP streams, pre-allocating `expected_size`
/// bytes on disk (`SetFilePointerEx` + `SetEndOfFile`) and writing chunks out-of-order at their
/// exact file offsets, then computes the final CNG SHA-256 digest.
pub fn receive_file_striped_parallel(
    dest_path: &Path,
    expected_file_id: u32,
    expected_size: u64,
    streams: Vec<(TcpStream, Option<EncryptedFrameCodec>)>,
    cancel: &Arc<AtomicBool>,
    progress: Arc<dyn Fn(u64) + Send + Sync>,
) -> Result<StripedTransferStats, String> {
    if streams.is_empty() {
        return Err("At least one TCP stream is required for striped receive".to_string());
    }
    if let Some(parent) = dest_path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(parent);
        }
    }
    // Pre-allocate destination file with FILE_SHARE_READ | FILE_SHARE_WRITE so media players
    // (VLC/PotPlayer) can preview streaming .mp4/.mkv files while chunks continue arriving.
    {
        let f = OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
            .open(dest_path)
            .map_err(|e| format!("Create dest {:?} failed: {e}", dest_path))?;
        preallocate_file_win32(&f, expected_size)?;
    }

    let chunks_received = Arc::new(AtomicU64::new(0));
    let bytes_written = Arc::new(AtomicU64::new(0));
    let wire_bytes = Arc::new(AtomicU64::new(0));
    let mut handles = Vec::with_capacity(streams.len());

    for (idx, (mut stream, mut codec)) in streams.into_iter().enumerate() {
        let path_clone = dest_path.to_path_buf();
        let cancel_rx = Arc::clone(cancel);
        let chunks_c = Arc::clone(&chunks_received);
        let bytes_c = Arc::clone(&bytes_written);
        let wire_c = Arc::clone(&wire_bytes);
        let progress_rx = Arc::clone(&progress);

        let h = thread::Builder::new()
            .name(format!("sc-stripe-rx-{idx}"))
            .spawn(move || -> Result<(), String> {
                let mut file = OpenOptions::new()
                    .write(true)
                    .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
                    .open(&path_clone)
                    .map_err(|e| format!("Open preallocated dest failed: {e}"))?;
                let mut scratch = Vec::with_capacity(HIGH_BDP_IO_SLICE_BYTES);
                loop {
                    if cancel_rx.load(Ordering::Relaxed) {
                        return Err("Striped receive cancelled".to_string());
                    }
                    let (hdr, plain) =
                        read_striped_wire_chunk(&mut stream, codec.as_mut(), &mut scratch)?;
                    if hdr.file_id != expected_file_id {
                        return Err(format!(
                            "Striped chunk file_id mismatch: expected {expected_file_id}, got {}",
                            hdr.file_id
                        ));
                    }
                    // EOF sentinel for this stream
                    if hdr.chunk_index == u64::MAX && hdr.uncompressed_len == 0 {
                        break;
                    }
                    let end_off = hdr
                        .offset
                        .checked_add(plain.len() as u64)
                        .ok_or_else(|| "Chunk offset overflow".to_string())?;
                    if end_off > expected_size {
                        return Err(format!(
                            "Chunk offset {}..{} exceeds expected file size {}",
                            hdr.offset, end_off, expected_size
                        ));
                    }
                    file.seek(SeekFrom::Start(hdr.offset))
                        .map_err(|e| format!("Seek offset {} failed: {e}", hdr.offset))?;
                    file.write_all(&plain)
                        .map_err(|e| format!("Write offset {} failed: {e}", hdr.offset))?;
                    chunks_c.fetch_add(1, Ordering::Relaxed);
                    bytes_c.fetch_add(plain.len() as u64, Ordering::Relaxed);
                    wire_c.fetch_add(
                        (STRIPE_CHUNK_HEADER_LEN + hdr.payload_len as usize) as u64,
                        Ordering::Relaxed,
                    );
                    progress_rx(plain.len() as u64);
                }
                Ok(())
            })
            .map_err(|e| format!("Spawn stripe receiver {idx} failed: {e}"))?;
        handles.push(h);
    }

    for h in handles {
        h.join()
            .map_err(|_| "Stripe receiver worker panicked".to_string())??;
    }

    let total_written = bytes_written.load(Ordering::SeqCst);
    if total_written != expected_size {
        return Err(format!(
            "Striped receive incomplete: wrote {total_written} of {expected_size} bytes"
        ));
    }

    // Compute final SHA-256 over the reassembled file
    let mut verify_file = File::open(dest_path)
        .map_err(|e| format!("Re-open dest for SHA-256 verify failed: {e}"))?;
    let mut hasher = CngSha256::new()?;
    let mut buf = vec![0u8; HIGH_BDP_IO_SLICE_BYTES];
    loop {
        let n = verify_file
            .read(&mut buf)
            .map_err(|e| format!("Verify read failed: {e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n])?;
    }
    let sha256 = hasher.finalize()?;

    Ok(StripedTransferStats {
        total_chunks: chunks_received.load(Ordering::SeqCst),
        uncompressed_bytes: total_written,
        wire_bytes: wire_bytes.load(Ordering::SeqCst),
        sha256,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net_transfer::wan_crypto::{
        derive_session_keys, generate_session_secret, FrameDirection,
    };
    use std::net::{Ipv4Addr, TcpListener};

    fn scratch_dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!(
            "supercopy_striped_{name}_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn four_stream_encrypted_compressed_chunk_striping_reassembles_out_of_order() {
        let dir = scratch_dir("4stream");
        let src = dir.join("big_source.txt");
        let dst = dir.join("big_dest.txt");

        // ~1.5 MiB highly compressible mixed payload across ~12 chunks of 128 KiB
        let mut payload = Vec::with_capacity(1_536 * 1024);
        for i in 0..24_576u32 {
            payload.extend_from_slice(
                format!("SuperCopy-Striped-Line-{i:06}-AAAAAAAAAAAAAAAAAAAAAAAAAAAA\n").as_bytes(),
            );
        }
        std::fs::write(&src, &payload).unwrap();
        let expected_size = payload.len() as u64;

        let secret = generate_session_secret().unwrap();
        let keys = derive_session_keys(&secret, 777).unwrap();

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();

        let mut tx_streams = Vec::new();
        let mut rx_streams = Vec::new();
        for _ in 0..4 {
            let client = TcpStream::connect(addr).unwrap();
            let (server, _) = listener.accept().unwrap();
            configure_high_bdp_tcp_stream(&client, 15, DEFAULT_HIGH_BDP_SOCKET_BUF_BYTES);
            configure_high_bdp_tcp_stream(&server, 15, DEFAULT_HIGH_BDP_SOCKET_BUF_BYTES);
            let tx_codec =
                EncryptedFrameCodec::new(&keys.enc_key, FrameDirection::HostToPeer).unwrap();
            let rx_codec =
                EncryptedFrameCodec::new(&keys.enc_key, FrameDirection::PeerToHost).unwrap();
            tx_streams.push((client, Some(tx_codec)));
            rx_streams.push((server, Some(rx_codec)));
        }

        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_rx = Arc::clone(&cancel);
        let dst_clone = dst.clone();
        let recv_thread = thread::spawn(move || {
            receive_file_striped_parallel(
                &dst_clone,
                42,
                expected_size,
                rx_streams,
                &cancel_rx,
                Arc::new(|_| {}),
            )
        });

        let tx_stats = send_file_striped_3stage(
            &src,
            42,
            tx_streams,
            128 * 1024,
            true,
            &cancel,
            Arc::new(|_| {}),
        )
        .unwrap();
        let rx_stats = recv_thread.join().unwrap().unwrap();

        assert_eq!(tx_stats.uncompressed_bytes, expected_size);
        assert_eq!(rx_stats.uncompressed_bytes, expected_size);
        assert_eq!(tx_stats.sha256, rx_stats.sha256);
        assert!(
            tx_stats.wire_bytes < expected_size / 2,
            "expected ntdll compression savings, wire={} raw={}",
            tx_stats.wire_bytes,
            expected_size
        );
        assert_eq!(std::fs::read(&dst).unwrap(), payload);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn incremental_skip_via_get_file_attributes_ex_w_matches_and_detects_changes() {
        let dir = scratch_dir("inc_skip");
        let file_path = dir.join("unchanged.bin");
        std::fs::write(&file_path, b"hello incremental world").unwrap();
        let meta = std::fs::metadata(&file_path).unwrap();
        let size = meta.len();

        // Exact size match (mtime=0 wildcard) -> true
        assert!(check_file_unchanged_fast(&file_path, size, 0));
        // Wrong size -> false
        assert!(!check_file_unchanged_fast(&file_path, size + 1, 0));
        // Directory path -> false
        assert!(!check_file_unchanged_fast(&dir, 0, 0));
        // Non-existent path -> false
        assert!(!check_file_unchanged_fast(&dir.join("missing.bin"), 0, 0));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn media_preview_schedule_prioritizes_first_and_last_4mb() {
        assert!(is_streamable_media_path(Path::new("gameplay_4k.MP4")));
        assert!(is_streamable_media_path(Path::new("clip.mkv")));
        assert!(!is_streamable_media_path(Path::new("archive.zip")));

        // 20 MiB video with 1 MiB chunks -> 20 chunks:
        // Expect head [0,1,2,3], then tail [16,17,18,19], then middle [4..16].
        let sched = build_chunk_schedule(20 * 1024 * 1024, 1024 * 1024, true);
        let indices: Vec<u64> = sched.iter().map(|(i, _, _)| *i).collect();
        assert_eq!(&indices[0..4], &[0, 1, 2, 3]);
        assert_eq!(&indices[4..8], &[16, 17, 18, 19]);
        assert_eq!(&indices[8..], &[4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15]);
    }
}
