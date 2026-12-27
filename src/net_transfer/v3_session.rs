//! Live `v3` End-to-End Encrypted Multi-Stream Dual-Lane WAN Transfer Session Engine
//! (`src/net_transfer/v3_session.rs`).
//!
//! Wires together all zero-dependency Phase 1–4 & Tier-1 modules over authenticated,
//! AES-256-GCM encrypted transport:
//! - Control stream (`SCW1` preface) + up to 7 secondary authenticated data streams (`SCW2`
//!   preface + `stream_id`), all with `16 MiB` high-BDP WinSock buffers & `TCP_NODELAY`.
//! - Streaming multi-wave directory dispatch (`STREAMING_WAVE_MAX_FILES` = 2,000 files/wave)
//!   so 100 GB / 1M-file dev folders start sending in < 100 ms with bounded RAM.
//! - Dual-Lane concurrent execution (`run_dual_lane_concurrent`):
//!   - **Lane A (secondary `SCW2` streams, up to 6 streams)**: 3-stage pipelined parallel chunk
//!     striping (`send_file_striped_3stage` / `receive_file_striped_parallel`) with `ntdll`
//!     Smart-Skip compression, first+last `4 MiB` media preview priority (`.mp4`/`.mkv`),
//!     `SetFilePointerEx` pre-allocation, and CNG SHA-256 verification.
//!   - **Lane B (control stream)**: `SessionDedupeTracker` (`DUP:` + Win32 `CopyFileW`),
//!     `SmallFilePacker` / `SmallFileBatchReceiver` (`<= 256 KiB`, `DirCache` + 6-thread parallel
//!     writer, single `BatchAck`), and single-stream fallback when secondary sockets are unavailable.
//! - Periodic `256 MiB` `.supercopy.scresume` checkpoint persistence + automatic cleanup on done.

use crate::net_transfer::clipboard_portal::{
    decode_clipboard_frame, encode_clipboard_frame, ClipboardPayload,
};
use crate::net_transfer::engine::{
    finalize_scpart_file_with_backoff, local_hostname, open_shared_read_resilient,
};
use crate::net_transfer::ntdll_compress::{
    should_skip_extension, CompressionFlag, NtdllCompressor, DEFAULT_MIN_SAVINGS_PCT,
};
use crate::net_transfer::protocol::{
    resolve_safe_destination_path, CngSha256, ManifestAccept, ManifestFileEntry, ManifestOffer,
    ResumeOffset,
};
use crate::net_transfer::share_code::{
    ShareCodeEvent, ShareSessionState, DEFAULT_SERVER_HANDSHAKE_TIMEOUT, PERSISTENT_BEACON_INTERVAL,
};
use crate::net_transfer::small_file_batch::{
    apply_duplicate_local_clone, run_dual_lane_concurrent, spawn_streaming_walker, BatchAck,
    DuplicateOfEntry, ParallelSmallFileReader, ResumeCheckpointTracker, ScannedFileItem,
    SessionDedupeTracker, SmallFileBatchPacket, SmallFileBatchReceiver, SmallFilePacker,
    DEFAULT_PACKED_ACK_WINDOW, DEFAULT_RECEIVER_WRITER_THREADS, SMALL_FILE_THRESHOLD_BYTES,
};
use crate::net_transfer::striped_transport::{
    build_chunk_schedule, check_file_unchanged_fast, configure_high_bdp_tcp_stream,
    decode_striped_chunk, encode_striped_chunk, is_streamable_media_path, preallocate_file_win32,
    receive_file_striped_parallel, send_file_striped_3stage, StripedChunkHeader,
    DEFAULT_STRIPE_CHUNK_BYTES, HIGH_BDP_IO_SLICE_BYTES, MAX_HIGH_BDP_SOCKET_BUF_BYTES,
    MAX_STRIPE_STREAMS, MEDIA_PREVIEW_PRIORITY_BYTES,
};
use crate::net_transfer::wan_crypto::{
    derive_session_keys, mutual_handshake_host, mutual_handshake_peer, AutoCloseStatus,
    AutoCloseWatchdog, EncryptedFrameCodec, EncryptedFrameKind, FrameDirection, HANDSHAKE_MAGIC,
    SESSION_SECRET_LEN,
};
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::{Shutdown, SocketAddrV4, TcpStream};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use windows::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

/// Session-level progress shared by Lane A (striped large files) and Lane B (small files,
/// duplicates, resumes).
///
/// Lane A previously reported **no progress at all**, so a photo/video batch froze the bar, speed
/// and ETA while bytes kept flowing. Both lanes now add their file-byte deltas here and a
/// ~100 ms-throttled emitter publishes `ShareCodeEvent::TransferProgress`.
struct ProgressMeter {
    started: Instant,
    total: AtomicU64,
    done: AtomicU64,
    current: Mutex<String>,
    last_emit: Mutex<Instant>,
}

impl ProgressMeter {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            started: Instant::now(),
            total: AtomicU64::new(0),
            done: AtomicU64::new(0),
            current: Mutex::new(String::new()),
            last_emit: Mutex::new(Instant::now() - Duration::from_millis(200)),
        })
    }

    /// Announces bytes that belong to the current wave (keeps the bar monotonic per wave).
    fn add_total(&self, bytes: u64) {
        if bytes > 0 {
            self.total.fetch_add(bytes, Ordering::Relaxed);
        }
    }

    /// Records completed file bytes (already-skipped/duplicate files call this once with their size).
    fn add_done(&self, bytes: u64) {
        if bytes > 0 {
            self.done.fetch_add(bytes, Ordering::Relaxed);
        }
    }

    fn set_current(&self, file: &str) {
        if file.is_empty() {
            return;
        }
        if let Ok(mut current) = self.current.lock() {
            if current.as_str() != file {
                current.clear();
                current.push_str(file);
            }
        }
    }

    fn emit(&self, sending: bool, on_status: &(dyn Fn(ShareCodeEvent) + Send + Sync)) {
        let done = self.done.load(Ordering::Relaxed);
        let total = self.total.load(Ordering::Relaxed).max(done).max(1);
        let elapsed = self.started.elapsed().as_secs_f64().max(0.05);
        let bps = (done as f64 / elapsed) as u64;
        let left = total.saturating_sub(done);
        let eta = if bps > 0 { left / bps } else { 0 };
        let current_file = self
            .current
            .lock()
            .map(|c| c.clone())
            .unwrap_or_default();
        on_status(ShareCodeEvent::TransferProgress {
            sending,
            current_file,
            bytes_transferred: done.min(total),
            total_bytes: total,
            bytes_per_sec: bps,
            eta_seconds: eta,
        });
    }

    /// Emits at most once per 100 ms (callers may invoke this per chunk).
    fn maybe_emit(&self, sending: bool, on_status: &(dyn Fn(ShareCodeEvent) + Send + Sync)) {
        let due = self
            .last_emit
            .lock()
            .map(|mut last| {
                if last.elapsed() >= Duration::from_millis(100) {
                    *last = Instant::now();
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false);
        if due {
            self.emit(sending, on_status);
        }
    }
}

/// Secondary data-stream wire preface (`"SCW2"`), enabling up to 7 parallel authenticated TCP
/// data sockets on the exact same Share-Code / Cloudflare Tunnel port.
pub const DATA_STREAM_MAGIC: &[u8; 4] = b"SCW2";

/// Maximum files pulled per streaming wave from `spawn_streaming_walker` so massive 100 GB
/// folders begin transferring immediately without buffering 1M `PathBuf`s in RAM.
pub const DEFAULT_STREAMING_WAVE_MAX_FILES: usize = 2_000;

/// Authenticated secondary data stream accepted on the host listener and routed to the live session.
pub type AcceptedDataStream = (u8, TcpStream, EncryptedFrameCodec);

fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

fn hex_decode_32(hex: &str) -> Result<[u8; 32], String> {
    if hex.len() != 64 {
        return Err("Invalid 32-byte hex digest length".to_string());
    }
    let mut out = [0u8; 32];
    for i in 0..32 {
        out[i] = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16)
            .map_err(|_| "Invalid hex digest".to_string())?;
    }
    Ok(out)
}

/// Host-side `v3` control-stream mutual handshake (`SCW1` preface).
pub fn accept_v3_host_codec(
    stream: &mut TcpStream,
    session_id: u32,
    secret: &[u8; SESSION_SECRET_LEN],
) -> Result<EncryptedFrameCodec, String> {
    let mut preface = [0u8; 4];
    stream
        .read_exact(&mut preface)
        .map_err(|e| format!("Failed reading v3 preface: {e}"))?;
    if &preface != HANDSHAKE_MAGIC {
        return Err("Invalid v3 preface magic".to_string());
    }
    let keys = derive_session_keys(secret, session_id)?;
    mutual_handshake_host(stream, &keys.auth_key)?;
    configure_high_bdp_tcp_stream(stream, 30, MAX_HIGH_BDP_SOCKET_BUF_BYTES);
    EncryptedFrameCodec::new(&keys.enc_key, FrameDirection::HostToPeer)
}

/// Peer-side `v3` control-stream mutual handshake (`SCW1` preface).
pub fn connect_v3_peer_codec(
    stream: &mut TcpStream,
    session_id: u32,
    secret: &[u8; SESSION_SECRET_LEN],
) -> Result<EncryptedFrameCodec, String> {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(DEFAULT_SERVER_HANDSHAKE_TIMEOUT));
    let _ = stream.set_write_timeout(Some(DEFAULT_SERVER_HANDSHAKE_TIMEOUT));
    stream
        .write_all(HANDSHAKE_MAGIC)
        .map_err(|e| format!("Failed sending v3 preface: {e}"))?;
    let _ = stream.flush();
    let keys = derive_session_keys(secret, session_id)?;
    mutual_handshake_peer(stream, &keys.auth_key)?;
    configure_high_bdp_tcp_stream(stream, 30, MAX_HIGH_BDP_SOCKET_BUF_BYTES);
    EncryptedFrameCodec::new(&keys.enc_key, FrameDirection::PeerToHost)
}

/// Host-side secondary data-stream handshake (`SCW2` preface + `stream_id: u8`).
pub fn accept_v3_data_stream_codec(
    stream: &mut TcpStream,
    session_id: u32,
    secret: &[u8; SESSION_SECRET_LEN],
) -> Result<(u8, EncryptedFrameCodec), String> {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(DEFAULT_SERVER_HANDSHAKE_TIMEOUT));
    let _ = stream.set_write_timeout(Some(DEFAULT_SERVER_HANDSHAKE_TIMEOUT));
    let mut header = [0u8; 5];
    stream
        .read_exact(&mut header)
        .map_err(|e| format!("Failed reading SCW2 header: {e}"))?;
    if &header[0..4] != DATA_STREAM_MAGIC {
        return Err("Invalid SCW2 data stream magic".to_string());
    }
    let stream_id = header[4];
    let keys = derive_session_keys(secret, session_id)?;
    mutual_handshake_host(stream, &keys.auth_key)?;
    configure_high_bdp_tcp_stream(stream, 30, MAX_HIGH_BDP_SOCKET_BUF_BYTES);
    let codec = EncryptedFrameCodec::new(&keys.enc_key, FrameDirection::HostToPeer)?;
    Ok((stream_id, codec))
}

/// Peer-side secondary data-stream handshake (`SCW2` preface + `stream_id: u8`).
pub fn connect_v3_data_stream_codec(
    endpoint: SocketAddrV4,
    session_id: u32,
    secret: &[u8; SESSION_SECRET_LEN],
    stream_id: u8,
) -> Result<(u8, TcpStream, EncryptedFrameCodec), String> {
    let mut stream = crate::net_transfer::multipath_nic::connect_tcp_for_stream(
        endpoint,
        stream_id as usize,
        Duration::from_secs(4),
    )
    .map_err(|e| format!("SCW2 connect to {endpoint} failed: {e}"))?;
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(DEFAULT_SERVER_HANDSHAKE_TIMEOUT));
    let _ = stream.set_write_timeout(Some(DEFAULT_SERVER_HANDSHAKE_TIMEOUT));
    let mut header = [0u8; 5];
    header[0..4].copy_from_slice(DATA_STREAM_MAGIC);
    header[4] = stream_id;
    stream
        .write_all(&header)
        .map_err(|e| format!("SCW2 preface send failed: {e}"))?;
    let _ = stream.flush();
    let keys = derive_session_keys(secret, session_id)?;
    mutual_handshake_peer(&mut stream, &keys.auth_key)?;
    configure_high_bdp_tcp_stream(&stream, 30, MAX_HIGH_BDP_SOCKET_BUF_BYTES);
    let codec = EncryptedFrameCodec::new(&keys.enc_key, FrameDirection::PeerToHost)?;
    Ok((stream_id, stream, codec))
}

/// Pulls up to `max_files` from the streaming walker channel so Wave 1 begins transmitting
/// within milliseconds even on 100 GB / 1M-file dev directories.
fn drain_streaming_wave(
    rx: &mpsc::Receiver<ScannedFileItem>,
    max_files: usize,
) -> Vec<ScannedFileItem> {
    let cap = max_files.max(1);
    let mut wave = Vec::with_capacity(cap.min(2048));
    while wave.len() < cap {
        match rx.recv() {
            Ok(item) => wave.push(item),
            Err(_) => break,
        }
    }
    wave
}

/// Peer metadata exchanged immediately after the `v3` mutual handshake via a `HELLO:<json>`
/// encrypted control frame so both sides display the real remote PC hostname and synced mode.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct V3PeerHello {
    pub hostname: String,
    pub transport_mode: String,
    pub relay_mode: String,
    pub duplex: bool,
}

fn hello_json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out
}

fn hello_extract_str(json: &str, key: &str) -> Option<String> {
    let pat = format!("\"{key}\":");
    let pos = json.find(&pat)?;
    let rest = json[pos + pat.len()..].trim_start();
    if !rest.starts_with('"') {
        return None;
    }
    let mut out = String::new();
    let mut chars = rest[1..].chars();
    while let Some(c) = chars.next() {
        if c == '"' {
            return Some(out);
        }
        if c == '\\' {
            if let Some(esc) = chars.next() {
                out.push(esc);
            }
        } else {
            out.push(c);
        }
    }
    None
}

fn hello_extract_u64(json: &str, key: &str) -> Option<u64> {
    let pat = format!("\"{key}\":");
    let pos = json.find(&pat)?;
    let rest = json[pos + pat.len()..].trim_start();
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse::<u64>().ok()
}

pub fn encode_v3_hello_frame(hello: &V3PeerHello) -> Vec<u8> {
    format!(
        "HELLO:{{\"hostname\":\"{}\",\"transport_mode\":\"{}\",\"relay_mode\":\"{}\",\"duplex\":{}}}",
        hello_json_escape(&hello.hostname),
        hello_json_escape(&hello.transport_mode),
        hello_json_escape(&hello.relay_mode),
        if hello.duplex { 1 } else { 0 },
    )
    .into_bytes()
}

pub fn decode_v3_hello_frame(body: &[u8]) -> Option<V3PeerHello> {
    let rest = body.strip_prefix(b"HELLO:")?;
    let json = std::str::from_utf8(rest).ok()?;
    Some(V3PeerHello {
        hostname: hello_extract_str(json, "hostname").unwrap_or_default(),
        transport_mode: hello_extract_str(json, "transport_mode").unwrap_or_default(),
        relay_mode: hello_extract_str(json, "relay_mode").unwrap_or_default(),
        duplex: hello_extract_u64(json, "duplex").unwrap_or(0) != 0,
    })
}

/// Bridges [`crate::net_transfer::duplex_session::DuplexEvent`] to [`ShareCodeEvent`].
pub(crate) fn map_duplex_event_to_share(
    ev: crate::net_transfer::duplex_session::DuplexEvent,
    on_status: &(dyn Fn(ShareCodeEvent) + Send + Sync),
) {
    use crate::net_transfer::duplex_session::DuplexEvent;
    match ev {
        DuplexEvent::DuplexProgress(snapshot) => on_status(ShareCodeEvent::DuplexProgress(snapshot)),
        DuplexEvent::BatchStarted {
            sending,
            title,
            file_count,
            total_bytes,
            ..
        } => {
            if sending {
                on_status(ShareCodeEvent::TransferProgress {
                    sending: true,
                    current_file: title,
                    bytes_transferred: 0,
                    total_bytes,
                    bytes_per_sec: 0,
                    eta_seconds: 0,
                });
            } else {
                on_status(ShareCodeEvent::ReceivingFile {
                    name: String::new(),
                    index: 1,
                    total: file_count.max(1),
                });
            }
        }
        DuplexEvent::Progress {
            sending,
            current_file,
            bytes_transferred,
            total_bytes,
            bytes_per_sec,
            eta_seconds,
        } => on_status(ShareCodeEvent::TransferProgress {
            sending,
            current_file,
            bytes_transferred,
            total_bytes,
            bytes_per_sec,
            eta_seconds,
        }),
        DuplexEvent::FileDone {
            sending,
            name,
            verified,
        } => {
            if !sending {
                on_status(ShareCodeEvent::FileDone { name, verified });
            }
        }
        DuplexEvent::BatchDone { sending, bytes, .. } => {
            if sending {
                on_status(ShareCodeEvent::SenderBatchDone { bytes });
            } else {
                on_status(ShareCodeEvent::BatchDone { bytes });
            }
        }
        DuplexEvent::BatchFailed { sending, detail } => {
            if sending {
                on_status(ShareCodeEvent::SenderBatchFailed { detail });
            } else {
                on_status(ShareCodeEvent::Failed {
                    kind: crate::net_transfer::share_code::classify_failure(&detail),
                    detail,
                });
            }
        }
        DuplexEvent::ClipboardReceived { payload } => {
            on_status(ShareCodeEvent::ClipboardReceived { payload });
        }
        DuplexEvent::ClipboardSent { is_image, bytes } => {
            on_status(ShareCodeEvent::ClipboardSent { is_image, bytes });
        }
        DuplexEvent::PeerStagedFiles { files } => {
            on_status(ShareCodeEvent::PeerStagedFiles { files });
        }
        DuplexEvent::Disconnected { .. } => {}
    }
}

/// Runs the Host side of an authenticated `v3` connection, automatically upgrading to the
/// **Single Full-Duplex Multiplexed Stream** when both peers advertise `"duplex":1` and
/// `local_duplex` is enabled; falls back cleanly to legacy `serve_v3_encrypted_peer` otherwise.
#[allow(clippy::too_many_arguments)]
pub fn serve_v3_encrypted_peer_duplex(
    stream: TcpStream,
    mut codec: EncryptedFrameCodec,
    session_id: u32,
    pending_paths: &Arc<Mutex<Vec<PathBuf>>>,
    data_stream_rx: &mpsc::Receiver<AcceptedDataStream>,
    clipboard_rx: mpsc::Receiver<ClipboardPayload>,
    local_duplex: bool,
    sha256_verify: bool,
    local_transport_mode: &str,
    dest_dir: PathBuf,
    outbound_batch_rx: mpsc::Receiver<Vec<PathBuf>>,
    outbound_batch_tx: &mpsc::Sender<Vec<PathBuf>>,
    duplex_live: &Arc<AtomicBool>,
    state: &Arc<Mutex<ShareSessionState>>,
    cancel: &Arc<AtomicBool>,
    peer_reset: &Arc<AtomicBool>,
    skip_build_caches: &Arc<AtomicBool>,
    watchdog: Arc<AutoCloseWatchdog>,
    wave_max_files: usize,
    on_status: Arc<dyn Fn(ShareCodeEvent) + Send + Sync>,
) {
    let mut stream = stream;
    watchdog.mark_connected();
    let local_hello = V3PeerHello {
        hostname: local_hostname(),
        transport_mode: local_transport_mode.to_string(),
        relay_mode: "v3".to_string(),
        duplex: local_duplex,
    };
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let _ = codec.write_frame(
        &mut stream,
        EncryptedFrameKind::Control,
        &encode_v3_hello_frame(&local_hello),
    );
    let _ = stream.flush();

    let mut peer_hello = V3PeerHello::default();
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(3000)));
    let mut probe = [0u8; 1];
    let peek_ok = loop {
        match stream.peek(&mut probe) {
            Ok(n) => break n > 0,
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break false,
        }
    };
    if peek_ok {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
        if let Ok((_, body)) = codec.read_frame(&mut stream) {
            if let Some(parsed) = decode_v3_hello_frame(&body) {
                peer_hello = parsed;
            }
        }
    }

    let peer_name = peer_hello.hostname.clone();
    let _peer_mode = peer_hello.transport_mode.clone();

    if local_duplex && peer_hello.duplex {
        on_status(ShareCodeEvent::SenderPeerConnected {
            peer_name: peer_name.clone(),
            peer_mode: "duplex".to_string(),
        });
        // Flush any batches that were queued before the peer connected directly into duplex.
        if let Some(pre) = take_pending_paths(pending_paths) {
            let _ = outbound_batch_tx.send(pre);
        }
        let peer_end = crate::net_transfer::share_code::PeerDisconnectGuard::new(
            on_status.as_ref(),
            cancel,
            peer_reset,
        );
        if let Ok((writer, reader)) = codec.into_split() {
            let ev_cb = Arc::clone(&on_status);
            duplex_live.store(true, Ordering::SeqCst);
            // Duplex stays connected after every batch, so a clean EOF still means
            // the peer left. Only a local reset or cancellation suppresses that event.
            let _ = crate::net_transfer::duplex_session::run_duplex_session(
                stream,
                crate::net_transfer::duplex_session::DuplexTransport::Encrypted { writer, reader },
                local_hostname(),
                peer_name,
                dest_dir,
                sha256_verify,
                true,
                outbound_batch_rx,
                Some(clipboard_rx),
                Arc::clone(cancel),
                Some(Arc::clone(peer_reset)),
                Some(watchdog),
                Arc::new(|_| crate::net_transfer::duplex_session::DuplexOfferDecision::Accept),
                Arc::new(move |ev| map_duplex_event_to_share(ev, ev_cb.as_ref())),
            );
            duplex_live.store(false, Ordering::SeqCst);
            if cancel.load(Ordering::Relaxed) || peer_reset.swap(false, Ordering::SeqCst) {
                peer_end.mark_local_stop();
            }
            if let Ok(mut guard) = state.lock() {
                *guard = ShareSessionState::WaitingForPeer;
            }
            return;
        }
        return;
    }

    serve_v3_encrypted_peer_inner(
        &mut stream,
        &mut codec,
        session_id,
        pending_paths,
        data_stream_rx,
        Some(&clipboard_rx),
        peer_hello,
        state,
        cancel,
        peer_reset,
        skip_build_caches,
        watchdog.as_ref(),
        wave_max_files,
        on_status.as_ref(),
    );
}

/// Runs the Peer side of an authenticated `v3` connection with automatic upgrade to
/// **Single Full-Duplex Multiplexed Stream** when both sides advertise `"duplex":1`.
#[allow(clippy::too_many_arguments)]
pub fn receive_v3_encrypted_stream_duplex(
    mut ctrl_stream: TcpStream,
    mut ctrl_codec: EncryptedFrameCodec,
    winner_endpoint: SocketAddrV4,
    session_id: u32,
    secret: [u8; SESSION_SECRET_LEN],
    parallel_streams: usize,
    dest_dir: &Path,
    local_duplex: bool,
    sha256_verify: bool,
    local_transport_mode: &str,
    cancel: &Arc<AtomicBool>,
    max_wait: Duration,
    outbound_batch_rx: Option<mpsc::Receiver<Vec<PathBuf>>>,
    outbound_clipboard_rx: Option<mpsc::Receiver<ClipboardPayload>>,
    on_status: Arc<dyn Fn(ShareCodeEvent) + Send + Sync>,
) -> Result<u64, String> {
    let mut peer_hostname = String::new();
    let mut peer_transport_mode = local_transport_mode.to_string();
    let mut peer_relay_mode = String::new();
    let mut peer_duplex = false;

    let local_hello = V3PeerHello {
        hostname: local_hostname(),
        transport_mode: local_transport_mode.to_string(),
        relay_mode: String::new(),
        duplex: local_duplex,
    };
    let _ = ctrl_stream.set_write_timeout(Some(Duration::from_secs(2)));
    let _ = ctrl_codec.write_frame(
        &mut ctrl_stream,
        EncryptedFrameKind::Control,
        &encode_v3_hello_frame(&local_hello),
    );
    let _ = ctrl_stream.flush();

    // Wait for the host's HELLO frame to check `"duplex":1` capability (3s handles WAN/relay RTT).
    let _ = ctrl_stream.set_nonblocking(false);
    let _ = ctrl_stream.set_read_timeout(Some(Duration::from_millis(3000)));
    let mut early_body: Option<Vec<u8>> = None;
    let mut probe = [0u8; 1];
    let peek_ok = loop {
        match ctrl_stream.peek(&mut probe) {
            Ok(n) => break n > 0,
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break false,
        }
    };
    if peek_ok {
        let _ = ctrl_stream.set_read_timeout(Some(Duration::from_secs(3)));
        let (_, body) = ctrl_codec.read_frame(&mut ctrl_stream)?;
        if let Some(hello) = decode_v3_hello_frame(&body) {
            peer_hostname = hello.hostname;
            if !hello.transport_mode.is_empty() {
                peer_transport_mode = hello.transport_mode;
            }
            peer_relay_mode = hello.relay_mode;
            peer_duplex = hello.duplex;
        } else {
            early_body = Some(body);
        }
    }

    if local_duplex && peer_duplex {
        on_status(ShareCodeEvent::ConnectedWaitingForFiles {
            peer_name: peer_hostname.clone(),
            active_mode: "duplex".to_string(),
            relay_mode: peer_relay_mode.clone(),
        });
        let (_dummy_tx, dummy_rx) = mpsc::channel::<Vec<PathBuf>>();
        let batch_rx = outbound_batch_rx.unwrap_or(dummy_rx);
        let (writer, reader) = ctrl_codec.into_split()?;
        let ev_cb = Arc::clone(&on_status);
        crate::net_transfer::duplex_session::run_duplex_session(
            ctrl_stream,
            crate::net_transfer::duplex_session::DuplexTransport::Encrypted { writer, reader },
            local_hostname(),
            peer_hostname,
            dest_dir.to_path_buf(),
            sha256_verify,
            true,
            batch_rx,
            outbound_clipboard_rx,
            Arc::clone(cancel),
            None,
            None,
            Arc::new(|_| crate::net_transfer::duplex_session::DuplexOfferDecision::Accept),
            Arc::new(move |ev| map_duplex_event_to_share(ev, ev_cb.as_ref())),
        )?;
        if !cancel.load(Ordering::Relaxed) {
            return Err("Sender closed the session".to_string());
        }
        return Ok(0);
    }

    // Legacy 1-way peer: drop outbound_batch_rx immediately so the UI never silently queues
    // files into an unread channel.
    drop(outbound_batch_rx);
    let clip_ref = outbound_clipboard_rx.as_ref();
    let pre_hello = if !peer_hostname.is_empty() || !peer_relay_mode.is_empty() {
        Some(V3PeerHello {
            hostname: peer_hostname,
            transport_mode: peer_transport_mode,
            relay_mode: peer_relay_mode,
            duplex: peer_duplex,
        })
    } else {
        None
    };
    receive_v3_encrypted_stream_inner(
        &mut ctrl_stream,
        &mut ctrl_codec,
        winner_endpoint,
        session_id,
        secret,
        parallel_streams,
        dest_dir,
        cancel,
        max_wait,
        clip_ref,
        false,
        pre_hello,
        early_body,
        on_status.as_ref(),
    )
}

/// Removes and returns everything currently queued for the next batch, or `None` when empty.
///
/// The queue is shared with the accept loop and the UI, so it is only emptied when a batch really
/// starts; anything enqueued during a batch stays for the next session.
fn take_pending_paths(pending: &Arc<Mutex<Vec<PathBuf>>>) -> Option<Vec<PathBuf>> {
    let mut guard = pending.lock().ok()?;
    if guard.is_empty() {
        None
    } else {
        Some(std::mem::take(&mut *guard))
    }
}

/// Serves an authenticated `v3` peer over `EncryptedFrameCodec` with:
/// - Streaming multi-wave dispatch (`DEFAULT_STREAMING_WAVE_MAX_FILES` files per wave)
/// - Multi-stream Dual-Lane execution (Lane A: up to 6 `SCW2` striped streams for large files;
///   Lane B: control stream `SmallFilePacker` + `DuplicateOf` concurrently)
/// - 600s connected idle `AutoCloseWatchdog`
/// - Progressive VSS locked-file source reads.
#[allow(clippy::too_many_arguments)]
pub fn serve_v3_encrypted_peer(
    stream: &mut TcpStream,
    codec: &mut EncryptedFrameCodec,
    session_id: u32,
    pending_paths: &Arc<Mutex<Vec<PathBuf>>>,
    data_stream_rx: &mpsc::Receiver<AcceptedDataStream>,
    clipboard_rx: Option<&mpsc::Receiver<ClipboardPayload>>,
    state: &Arc<Mutex<ShareSessionState>>,
    cancel: &Arc<AtomicBool>,
    peer_reset: &Arc<AtomicBool>,
    skip_build_caches: &Arc<AtomicBool>,
    watchdog: &AutoCloseWatchdog,
    wave_max_files: usize,
    on_status: &(dyn Fn(ShareCodeEvent) + Send + Sync),
) {
    watchdog.mark_connected();
    let local_hello = V3PeerHello {
        hostname: local_hostname(),
        transport_mode: "tcp".to_string(),
        relay_mode: "v3".to_string(),
        duplex: false,
    };
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let _ = codec.write_frame(
        stream,
        EncryptedFrameKind::Control,
        &encode_v3_hello_frame(&local_hello),
    );
    let _ = stream.flush();

    let mut peer_hello = V3PeerHello::default();
    let _ = stream.set_read_timeout(Some(Duration::from_millis(450)));
    let mut probe = [0u8; 1];
    if matches!(stream.peek(&mut probe), Ok(n) if n > 0) {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        if let Ok((_, body)) = codec.read_frame(stream) {
            if let Some(parsed) = decode_v3_hello_frame(&body) {
                peer_hello = parsed;
            }
        }
    }
    serve_v3_encrypted_peer_inner(
        stream,
        codec,
        session_id,
        pending_paths,
        data_stream_rx,
        clipboard_rx,
        peer_hello,
        state,
        cancel,
        peer_reset,
        skip_build_caches,
        watchdog,
        wave_max_files,
        on_status,
    );
}

#[allow(clippy::too_many_arguments)]
fn serve_v3_encrypted_peer_inner(
    stream: &mut TcpStream,
    codec: &mut EncryptedFrameCodec,
    session_id: u32,
    pending_paths: &Arc<Mutex<Vec<PathBuf>>>,
    data_stream_rx: &mpsc::Receiver<AcceptedDataStream>,
    clipboard_rx: Option<&mpsc::Receiver<ClipboardPayload>>,
    peer_hello: V3PeerHello,
    state: &Arc<Mutex<ShareSessionState>>,
    cancel: &Arc<AtomicBool>,
    peer_reset: &Arc<AtomicBool>,
    skip_build_caches: &Arc<AtomicBool>,
    watchdog: &AutoCloseWatchdog,
    wave_max_files: usize,
    on_status: &(dyn Fn(ShareCodeEvent) + Send + Sync),
) {
    on_status(ShareCodeEvent::SenderPeerConnected {
        peer_name: peer_hello.hostname,
        peer_mode: peer_hello.transport_mode,
    });
    // Every exit from this session (EOF, reset, broken frame) is a remote disconnect unless it was
    // a local stop or a normally finished batch; the guard reports it once, so the sender UI never
    // keeps showing a connected/live transfer after the friend left.
    let peer_end = crate::net_transfer::share_code::PeerDisconnectGuard::new(
        on_status, cancel, peer_reset,
    );

    // Files queued by the UI live in the shared pending queue. They are taken only when a batch
    // actually starts, so anything queued while a batch is streaming stays queued for the next
    // session instead of being handed to a session that is about to return (previously lost).
    let mut pending: Option<Vec<PathBuf>> = take_pending_paths(pending_paths);
    let mut last_beacon = Instant::now() - PERSISTENT_BEACON_INTERVAL;
    loop {
        if cancel.load(Ordering::Relaxed) || peer_reset.swap(false, Ordering::SeqCst) {
            peer_end.mark_local_stop();
            let _ = stream.set_write_timeout(Some(Duration::from_millis(250)));
            let _ = codec.write_frame(stream, EncryptedFrameKind::Control, b"CLOSE");
            let _ = stream.shutdown(Shutdown::Both);
            return;
        }
        if pending.is_none() {
            pending = take_pending_paths(pending_paths);
        }
        if pending.is_none() {
            if watchdog.evaluate() == AutoCloseStatus::ExpiredConnectedIdle {
                peer_end.mark_local_stop();
                let _ = codec.write_frame(stream, EncryptedFrameKind::Control, b"CLOSE");
                let _ = stream.shutdown(Shutdown::Both);
                cancel.store(true, Ordering::SeqCst);
                return;
            }
            if pending.is_none() {
                if let Some(clip_rx) = clipboard_rx {
                    while let Ok(payload) = clip_rx.try_recv() {
                        if send_clipboard_frame_v3(stream, codec, &payload, Some(watchdog), on_status)
                            .is_err()
                        {
                            let _ = stream.shutdown(Shutdown::Both);
                            return;
                        }
                    }
                }
                if last_beacon.elapsed() >= PERSISTENT_BEACON_INTERVAL {
                    if codec
                        .write_frame(stream, EncryptedFrameKind::Control, b"WAIT")
                        .is_err()
                    {
                        let _ = stream.shutdown(Shutdown::Both);
                        return;
                    }
                    let _ = stream.flush();
                    on_status(ShareCodeEvent::SenderWaitingForFiles);
                    last_beacon = Instant::now();
                }
                let _ = stream.set_read_timeout(Some(Duration::from_millis(120)));
                let mut probe = [0u8; 1];
                match stream.peek(&mut probe) {
                    Ok(0) => {
                        let _ = stream.shutdown(Shutdown::Both);
                        return;
                    }
                    Ok(_) => {
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
                        match codec.read_frame(stream) {
                            Ok((EncryptedFrameKind::Control, body)) if body == b"CLOSE" => {
                                let _ = stream.shutdown(Shutdown::Both);
                                return;
                            }
                            Ok((_, body)) => {
                                if let Ok(Some(payload)) = decode_clipboard_frame(&body) {
                                    watchdog.record_activity();
                                    on_status(ShareCodeEvent::ClipboardReceived { payload });
                                }
                            }
                            Err(_) => {
                                let _ = stream.shutdown(Shutdown::Both);
                                return;
                            }
                        }
                    }
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            || e.kind() == std::io::ErrorKind::TimedOut => {}
                    Err(_) => {
                        let _ = stream.shutdown(Shutdown::Both);
                        return;
                    }
                }
                continue;
            }
        }

        let paths = pending.take().unwrap_or_default();
        let skip_cache = skip_build_caches.load(Ordering::Relaxed);
        let payload_is_dir = paths.iter().any(|p| p.is_dir());
        // Keep a copy so a failed session can put the batch back for the next attempt instead of
        // silently dropping files the user already queued.
        let batch_paths = paths.clone();
        let walker_rx = spawn_streaming_walker(paths, skip_cache, Arc::clone(cancel));

        if let Ok(mut guard) = state.lock() {
            *guard = ShareSessionState::LockedAndTransferring {
                client_id: "v3-e2ee-peer".to_string(),
            };
        }

        watchdog.set_transfer_active(true);
        let mut dedupe = SessionDedupeTracker::new();
        let mut next_file_id: u32 = 0;
        let mut grand_total_bytes: u64 = 0;
        let mut wave_count: usize = 0;
        let mut failure: Option<String> = None;
        // One session-level meter shared by every wave/lane (Lane A used to report nothing).
        let meter = ProgressMeter::new();

        loop {
            let wave_items = drain_streaming_wave(&walker_rx, wave_max_files);
            if wave_items.is_empty() {
                break;
            }
            wave_count += 1;
            let mut entries: Vec<(ManifestFileEntry, PathBuf)> =
                Vec::with_capacity(wave_items.len());
            let mut wave_bytes = 0u64;
            for item in wave_items {
                wave_bytes = wave_bytes.saturating_add(item.size);
                entries.push((
                    ManifestFileEntry {
                        file_id: next_file_id,
                        relative_path: item.relative_path,
                        size: item.size,
                        last_write_time_100ns: item.mtime_100ns,
                    },
                    item.absolute_path,
                ));
                next_file_id = next_file_id.wrapping_add(1);
            }

            let manifest = ManifestOffer {
                session_token: format!("{session_id:08x}"),
                sender_hostname: local_hostname(),
                sender_ip: String::new(),
                pin: String::new(),
                total_bytes: wave_bytes,
                files: entries.iter().map(|(e, _)| e.clone()).collect(),
                payload_is_dir,
                transport_mode: "tcp".to_string(),
            };

            let offer_json = manifest.to_json();
            let mut offer_wire = Vec::with_capacity(6 + offer_json.len());
            offer_wire.extend_from_slice(b"OFFER:");
            offer_wire.extend_from_slice(offer_json.as_bytes());
            let offer_kind = if offer_wire.len() <= 60 * 1024 {
                EncryptedFrameKind::Control
            } else {
                EncryptedFrameKind::DataChunk
            };
            let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
            if let Err(e) = codec.write_frame(stream, offer_kind, &offer_wire) {
                failure = Some(e);
                break;
            }
            let _ = stream.flush();

            let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
            let accept_body = match codec.read_frame(stream) {
                Ok((_, b)) => b,
                Err(e) => {
                    failure = Some(e);
                    break;
                }
            };
            let Some(accept_json) = accept_body.strip_prefix(b"ACCEPT:") else {
                failure = Some("Expected ACCEPT frame".to_string());
                break;
            };
            let accept = match ManifestAccept::from_json(&String::from_utf8_lossy(accept_json)) {
                Ok(a) => a,
                Err(e) => {
                    failure = Some(e);
                    break;
                }
            };
            let offset_map: HashMap<u32, u64> = accept
                .resume_offsets
                .into_iter()
                .map(|r| (r.file_id, r.offset))
                .collect();

            // Negotiate secondary SCW2 parallel data streams for this wave (if receiver opened them).
            let mut extra_streams: Vec<(TcpStream, Option<EncryptedFrameCodec>)> = Vec::new();
            let negotiated_extra = match codec.read_frame(stream) {
                Ok((EncryptedFrameKind::Control, b)) if b.starts_with(b"STREAMS:") => {
                    std::str::from_utf8(&b[8..])
                        .ok()
                        .and_then(|s| s.parse::<usize>().ok())
                        .unwrap_or(0)
                        .min(MAX_STRIPE_STREAMS.saturating_sub(1))
                }
                Ok(_) => 0,
                Err(e) => {
                    failure = Some(e);
                    break;
                }
            };
            if negotiated_extra > 0 {
                let mut collected: Vec<AcceptedDataStream> = Vec::with_capacity(negotiated_extra);
                let accept_timeout_secs = if negotiated_extra > 16 { 5 } else { 3 };
                let deadline = Instant::now() + Duration::from_secs(accept_timeout_secs);
                while collected.len() < negotiated_extra {
                    let rem = deadline.saturating_duration_since(Instant::now());
                    if rem.is_zero() {
                        break;
                    }
                    match data_stream_rx.recv_timeout(rem.min(Duration::from_millis(100))) {
                        Ok(item) => collected.push(item),
                        Err(mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
                collected.sort_by_key(|(id, _, _)| *id);
                let active_extra = collected.len();
                let ready_msg = format!("STREAMS_OK:{active_extra}");
                if let Err(e) = codec.write_frame(
                    stream,
                    EncryptedFrameKind::Control,
                    ready_msg.as_bytes(),
                ) {
                    failure = Some(e);
                    break;
                }
                let _ = stream.flush();
                extra_streams = collected
                    .into_iter()
                    .map(|(_, s, c)| (s, Some(c)))
                    .collect();
            } else {
                if let Err(e) =
                    codec.write_frame(stream, EncryptedFrameKind::Control, b"STREAMS_OK:0")
                {
                    failure = Some(e);
                    break;
                }
                let _ = stream.flush();
            }

            match send_v3_wave_dual_lane(
                stream,
                codec,
                extra_streams,
                &entries,
                &offset_map,
                &mut dedupe,
                wave_bytes,
                cancel,
                watchdog,
                on_status,
                &meter,
            ) {
                Ok(sent) => grand_total_bytes = grand_total_bytes.saturating_add(sent),
                Err(e) => {
                    failure = Some(e);
                    break;
                }
            }
        }

        if failure.is_none() && wave_count == 0 {
            failure = Some("No files matched for transfer".to_string());
        }
        if failure.is_none() {
            let _ = codec.write_frame(stream, EncryptedFrameKind::Control, b"ALL_WAVES_DONE");
            let _ = stream.flush();
            let _ = codec.read_frame(stream);
        }

        watchdog.set_transfer_active(false);
        // A user stop / "Disconnect & reset" mid-batch must tell the receiver explicitly, otherwise
        // it only sees a broken socket and retries for ~20 s before showing "disconnected".
        let stopping = cancel.load(Ordering::SeqCst) || peer_reset.load(Ordering::SeqCst);
        if stopping {
            peer_end.mark_local_stop();
            let _ = stream.set_write_timeout(Some(Duration::from_millis(250)));
            let _ = codec.write_frame(stream, EncryptedFrameKind::Control, b"CLOSE");
            let _ = stream.flush();
        }
        let _ = stream.shutdown(Shutdown::Both);
        // A session that fails before delivering the batch must not swallow the queued paths: put
        // them back in front of the shared queue so the next session/reconnect retries them.
        if failure.is_some() && !stopping {
            if let Ok(mut queue) = pending_paths.lock() {
                let mut requeued = batch_paths;
                requeued.extend(std::mem::take(&mut *queue));
                *queue = requeued;
            }
        }
        match failure {
            None => {
                // The batch completed: closing the connection afterwards is not a disconnect.
                peer_end.mark_batch_finished();
                on_status(ShareCodeEvent::SenderBatchDone {
                    bytes: grand_total_bytes,
                })
            }
            // A failed batch does not suppress the guard: when the remote vanished mid-transfer
            // `SenderBatchFailed` is followed by `SenderPeerDisconnected`, so the UI can drop the
            // frozen live panel and report the disconnect.
            Some(detail) => on_status(ShareCodeEvent::SenderBatchFailed { detail }),
        }
        if let Ok(mut guard) = state.lock() {
            *guard = ShareSessionState::WaitingForPeer;
        }
        return;
    }
}

/// Executes one wave with **Dual-Lane Concurrency**:
/// - When `extra_streams` (`1..=7` authenticated `SCW2` sockets) are available AND the wave has
///   fresh large files (`> 256 KiB`, `offset == 0`), **Lane A** stripes those large files across
///   `extra_streams` via `send_file_striped_3stage` CONCURRENTLY with **Lane B** running
///   `DuplicateOf`, `SmallFilePacker` batches, and any partial `.scpart` resumes on the control
///   stream!
#[allow(clippy::too_many_arguments)]
fn send_v3_wave_dual_lane(
    ctrl_stream: &mut TcpStream,
    ctrl_codec: &mut EncryptedFrameCodec,
    extra_streams: Vec<(TcpStream, Option<EncryptedFrameCodec>)>,
    entries: &[(ManifestFileEntry, PathBuf)],
    offset_map: &HashMap<u32, u64>,
    dedupe: &mut SessionDedupeTracker,
    wave_bytes: u64,
    cancel: &Arc<AtomicBool>,
    watchdog: &AutoCloseWatchdog,
    on_status: &(dyn Fn(ShareCodeEvent) + Send + Sync),
    meter: &Arc<ProgressMeter>,
) -> Result<u64, String> {
    // Classify files into Lane A (fresh large files > 256 KiB for parallel striping) vs Lane B
    // (small files, duplicates, and resumed partial files).
    let mut lane_a_large: Vec<(ManifestFileEntry, PathBuf)> = Vec::new();
    let mut lane_b_items: Vec<(ManifestFileEntry, PathBuf, Option<DuplicateOfEntry>, u64)> =
        Vec::new();
    let mut skipped_total = 0u64;
    // Files owned by this wave: a local `DuplicateOf` clone may only reference a file that was
    // already delivered in an earlier wave. Referencing one from this wave races with Lane A
    // (the source may not exist yet), which used to fail the whole batch with
    // "CopyFileW(...) failed: The system cannot find the file specified".
    let wave_rel_paths: std::collections::HashSet<&str> = entries
        .iter()
        .map(|(entry, _)| entry.relative_path.as_str())
        .collect();

    for (entry, src_path) in entries {
        let off = offset_map
            .get(&entry.file_id)
            .copied()
            .unwrap_or(0)
            .min(entry.size);
        if off == entry.size && entry.size > 0 {
            skipped_total += entry.size;
            let _ = dedupe.check_or_register(&entry.relative_path, src_path, entry.size);
            continue;
        }
        if off == 0 {
            if let Ok(Some(dup)) =
                dedupe.check_or_register(&entry.relative_path, src_path, entry.size)
            {
                if !wave_rel_paths.contains(dup.source_rel_path.as_str()) {
                    lane_b_items.push((entry.clone(), src_path.clone(), Some(dup), 0));
                    continue;
                }
            }
        }
        if !extra_streams.is_empty() && off == 0 && entry.size > SMALL_FILE_THRESHOLD_BYTES {
            lane_a_large.push((entry.clone(), src_path.clone()));
        } else {
            lane_b_items.push((entry.clone(), src_path.clone(), None, off));
        }
    }

    // Tell receiver exactly which file_ids belong to Lane A striped sockets so both sides match!
    let lane_a_ids: Vec<String> = lane_a_large.iter().map(|(e, _)| e.file_id.to_string()).collect();
    let plan_msg = format!("LANE_A:{}", lane_a_ids.join(","));
    ctrl_codec.write_frame(ctrl_stream, EncryptedFrameKind::Control, plan_msg.as_bytes())?;
    let _ = ctrl_stream.flush();

    let (lane_a_digests, lane_b_bytes) = if !lane_a_large.is_empty() && !extra_streams.is_empty() {
        let cancel_a = Arc::clone(cancel);
        let large_list = lane_a_large.clone();
        let meter_a = Arc::clone(meter);
        let meter_b = Arc::clone(meter);
        // Every byte of this wave is known before the lanes start: the bar can move immediately,
        // including bytes already skipped/duplicated locally.
        meter.add_total(wave_bytes);
        meter.add_done(skipped_total);
        let (a_res, b_res) = run_dual_lane_concurrent(
            move || -> Result<Vec<(u32, u64, [u8; 32])>, String> {
                send_lane_a_striped_sequence(large_list, extra_streams, &cancel_a, &meter_a, on_status)
            },
            || -> Result<u64, String> {
                send_lane_b_control_stream(
                    ctrl_stream,
                    ctrl_codec,
                    &lane_b_items,
                    wave_bytes,
                    skipped_total,
                    cancel,
                    watchdog,
                    on_status,
                    &meter_b,
                )
            },
        )?;
        (a_res, b_res)
    } else {
        drop(extra_streams);
        meter.add_total(wave_bytes);
        meter.add_done(skipped_total);
        let b_res = send_lane_b_control_stream(
            ctrl_stream,
            ctrl_codec,
            &lane_b_items,
            wave_bytes,
            skipped_total,
            cancel,
            watchdog,
            on_status,
            meter,
        )?;
        (Vec::new(), b_res)
    };

    // Exchange final SHA-256 verification digests for every Lane A striped file on control stream
    let mut lane_a_bytes = 0u64;
    for (file_id, fsize, digest) in lane_a_digests {
        let verify_msg = format!("VERIFY:{file_id}:{}", hex_encode(&digest));
        ctrl_codec.write_frame(
            ctrl_stream,
            EncryptedFrameKind::Control,
            verify_msg.as_bytes(),
        )?;
        let _ = ctrl_stream.flush();
        let (_, vack) = ctrl_codec.read_frame(ctrl_stream)?;
        let expected_ack = format!("VERIFY_ACK:{file_id}:1");
        if vack.as_slice() != expected_ack.as_bytes() {
            return Err(format!("Lane A SHA-256 verification failed for file_id {file_id}"));
        }
        watchdog.record_activity();
        lane_a_bytes += fsize;
    }

    ctrl_codec.write_frame(ctrl_stream, EncryptedFrameKind::Control, b"WAVE_DONE")?;
    let _ = ctrl_stream.flush();
    let _ = ctrl_codec.read_frame(ctrl_stream);

    Ok(skipped_total + lane_a_bytes + lane_b_bytes)
}

/// Sends a sequence of large files across persistent `SCW2` parallel TCP sockets by cloning the
/// socket handles per file (codecs persist across chunks in each `send_file_striped_3stage` call).
fn send_lane_a_striped_sequence(
    files: Vec<(ManifestFileEntry, PathBuf)>,
    mut streams: Vec<(TcpStream, Option<EncryptedFrameCodec>)>,
    cancel: &Arc<AtomicBool>,
    meter: &Arc<ProgressMeter>,
    on_status: &(dyn Fn(ShareCodeEvent) + Send + Sync),
) -> Result<Vec<(u32, u64, [u8; 32])>, String> {
    // Re-key/keep one codec per stream across all files? Since `send_file_striped_3stage` consumes
    // `streams`, we pass each file through `send_file_striped_3stage` when there's 1 file, or for
    // multiple files we reuse the exact same sockets + codecs sequentially via helper!
    let mut digests = Vec::with_capacity(files.len());
    if files.len() == 1 {
        let (entry, path) = &files[0];
        let file_name = entry.relative_path.clone();
        meter.set_current(&file_name);
        meter.emit(true, on_status);
        // `send_file_striped_3stage` blocks internally: a scoped watcher publishes the meter
        // (~10 Hz) while its chunk workers update it, so the UI never freezes.
        let stop_watch = Arc::new(AtomicBool::new(false));
        let stop_for_watch = Arc::clone(&stop_watch);
        let meter_for_watch = Arc::clone(meter);
        let stats = std::thread::scope(|scope| -> Result<_, String> {
            scope.spawn(|| {
                while !stop_for_watch.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(90));
                    meter_for_watch.maybe_emit(true, on_status);
                }
            });
            let meter_cb = Arc::clone(meter);
            let name_cb = file_name.clone();
            let progress = Arc::new(move |bytes: u64| {
                meter_cb.add_done(bytes);
                meter_cb.set_current(&name_cb);
            });
            let result = send_file_striped_3stage(
                path,
                entry.file_id,
                std::mem::take(&mut streams),
                DEFAULT_STRIPE_CHUNK_BYTES,
                true,
                cancel,
                progress,
            );
            stop_watch.store(true, Ordering::Relaxed);
            result
        })?;
        meter.emit(true, on_status);
        digests.push((entry.file_id, entry.size, stats.sha256));
        return Ok(digests);
    }

    // Multiple large files in one wave: dispatch chunks across the reusable parallel streams pool
    // keeping each stream's monotonic AES-GCM frame counter intact across files!
    let mut compressor = NtdllCompressor::new();
    let stream_count = streams.len();
    for (entry, path) in files {
        meter.set_current(&entry.relative_path);
        let mut reader = open_shared_read_resilient(&path)?;
        let skip_ext = should_skip_extension(&path);
        let prioritize_media =
            is_streamable_media_path(&path) && entry.size > MEDIA_PREVIEW_PRIORITY_BYTES * 2;
        let schedule = build_chunk_schedule(entry.size, DEFAULT_STRIPE_CHUNK_BYTES, prioritize_media);

        let mut hasher = CngSha256::new()?;
        let mut hbuf = vec![0u8; HIGH_BDP_IO_SLICE_BYTES];
        if prioritize_media {
            loop {
                let n = reader
                    .read(&mut hbuf)
                    .map_err(|e| format!("Hash {:?}: {e}", path))?;
                if n == 0 {
                    break;
                }
                hasher.update(&hbuf[..n])?;
            }
        }

        let mut cbuf = vec![0u8; DEFAULT_STRIPE_CHUNK_BYTES];
        for (i, (chunk_idx, offset, want_len)) in schedule.into_iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                return Err("Striped send cancelled".to_string());
            }
            if prioritize_media {
                reader
                    .seek(SeekFrom::Start(offset))
                    .map_err(|e| format!("Seek {offset}: {e}"))?;
            }
            reader
                .read_exact(&mut cbuf[..want_len])
                .map_err(|e| format!("Read {:?}: {e}", path))?;
            if !prioritize_media {
                hasher.update(&cbuf[..want_len])?;
            }
            let (flag, payload) = if skip_ext {
                (CompressionFlag::Raw, cbuf[..want_len].to_vec())
            } else {
                compressor.compress_smart(&cbuf[..want_len], DEFAULT_MIN_SAVINGS_PCT)
            };
            let hdr = StripedChunkHeader {
                file_id: entry.file_id,
                chunk_index: chunk_idx,
                offset,
                uncompressed_len: want_len as u32,
                payload_len: payload.len() as u32,
                compression: flag,
            };
            let wire = encode_striped_chunk(hdr, &payload);
            let (s, codec_opt) = &mut streams[i % stream_count];
            if let Some(enc) = codec_opt.as_mut() {
                enc.write_frame(s, EncryptedFrameKind::DataChunk, &wire)?;
            }
            meter.add_done(want_len as u64);
            meter.maybe_emit(true, on_status);
        }
        // Per-file EOF sentinel on every stream so receivers finish this file cleanly
        let eof = StripedChunkHeader {
            file_id: entry.file_id,
            chunk_index: u64::MAX,
            offset: 0,
            uncompressed_len: 0,
            payload_len: 0,
            compression: CompressionFlag::Raw,
        };
        let eof_wire = encode_striped_chunk(eof, &[]);
        for (s, codec_opt) in &mut streams {
            if let Some(enc) = codec_opt.as_mut() {
                enc.write_frame(s, EncryptedFrameKind::DataChunk, &eof_wire)?;
            }
            let _ = s.flush();
        }
        let digest = hasher.finalize()?;
        digests.push((entry.file_id, entry.size, digest));
    }
    Ok(digests)
}

#[allow(clippy::too_many_arguments)]
fn send_lane_b_control_stream(
    stream: &mut TcpStream,
    codec: &mut EncryptedFrameCodec,
    items: &[(ManifestFileEntry, PathBuf, Option<DuplicateOfEntry>, u64)],
    _wave_bytes: u64,
    already_skipped: u64,
    cancel: &AtomicBool,
    watchdog: &AutoCloseWatchdog,
    on_status: &(dyn Fn(ShareCodeEvent) + Send + Sync),
    meter: &Arc<ProgressMeter>,
) -> Result<u64, String> {
    let mut packer = SmallFilePacker::default();
    let mut compressor = NtdllCompressor::new();
    let mut streamed_now = already_skipped;
    let mut sent_total = 0u64;
    let mut last_emit = Instant::now() - Duration::from_millis(200);
    // Lane B reports cumulative file bytes; translate them into meter deltas so Lane A adds the
    // rest of the same wave and the published progress is the session total.
    let mut meter_seen = already_skipped;

    let mut emit_progress = |name: &str, streamed: u64, last_emit: &mut Instant| {
        let delta = streamed.saturating_sub(meter_seen);
        meter_seen = streamed;
        meter.add_done(delta);
        meter.set_current(name);
        meter.maybe_emit(true, on_status);
        *last_emit = Instant::now();
    };

    let mut inflight_batches: std::collections::VecDeque<u64> =
        std::collections::VecDeque::with_capacity(DEFAULT_PACKED_ACK_WINDOW);

    let drain_one_ack = |stream: &mut TcpStream,
                         codec: &mut EncryptedFrameCodec,
                         expected_id: u64|
     -> Result<(), String> {
        let (ack_kind, ack_body) = codec.read_frame(stream)?;
        if ack_kind != EncryptedFrameKind::BatchAck {
            return Err("Expected BatchAck after SmallFileBatch".to_string());
        }
        let ack = BatchAck::from_bytes(&ack_body)?;
        if ack.batch_id != expected_id {
            return Err("BatchAck id mismatch".to_string());
        }
        Ok(())
    };

    let send_small_pipelined = |stream: &mut TcpStream,
                                codec: &mut EncryptedFrameCodec,
                                inflight: &mut std::collections::VecDeque<u64>,
                                pkt: SmallFileBatchPacket|
     -> Result<(), String> {
        let batch_id = pkt.batch_id;
        let wire = pkt.to_wire_bytes();
        codec.write_frame(stream, EncryptedFrameKind::SmallFileBatch, &wire)?;
        let _ = stream.flush();
        inflight.push_back(batch_id);
        if inflight.len() >= DEFAULT_PACKED_ACK_WINDOW {
            if let Some(oldest) = inflight.pop_front() {
                drain_one_ack(stream, codec, oldest)?;
            }
        }
        Ok(())
    };

    let drain_all_small = |stream: &mut TcpStream,
                           codec: &mut EncryptedFrameCodec,
                           packer: &mut SmallFilePacker,
                           inflight: &mut std::collections::VecDeque<u64>|
     -> Result<(), String> {
        if let Some(pkt) = packer.flush() {
            let batch_id = pkt.batch_id;
            let wire = pkt.to_wire_bytes();
            codec.write_frame(stream, EncryptedFrameKind::SmallFileBatch, &wire)?;
            let _ = stream.flush();
            inflight.push_back(batch_id);
        }
        while let Some(oldest) = inflight.pop_front() {
            drain_one_ack(stream, codec, oldest)?;
        }
        Ok(())
    };

    // Partition small non-duplicate files (`<= 256 KiB`, offset 0) for parallel prefetching so
    // disk reads overlap 100% with compression and pipelined `SCFB` wire transmission.
    let mut small_prefetch_work: Vec<(&ManifestFileEntry, PathBuf, u64)> = Vec::new();
    let mut remaining_items = Vec::new();
    for item in items {
        let (entry, src_path, dup_opt, off) = item;
        if dup_opt.is_none() && entry.size <= SMALL_FILE_THRESHOLD_BYTES && *off == 0 {
            small_prefetch_work.push((entry, src_path.clone(), entry.size));
        } else {
            remaining_items.push((entry, src_path, dup_opt, off));
        }
    }

    if !small_prefetch_work.is_empty() {
        let reader_threads = std::thread::available_parallelism()
            .map(|n| n.get().clamp(4, 12))
            .unwrap_or(8);
        let owned_work: Vec<(ManifestFileEntry, PathBuf, u64)> = small_prefetch_work
            .into_iter()
            .map(|(e, p, sz)| (e.clone(), p, sz))
            .collect();
        let reader_cancel = Arc::new(AtomicBool::new(false));
        let reader_pool =
            ParallelSmallFileReader::spawn(owned_work, Arc::clone(&reader_cancel), reader_threads);
        while let Some(fetched) = reader_pool.next_file() {
            if cancel.load(Ordering::Relaxed) {
                reader_cancel.store(true, Ordering::Relaxed);
                return Err("Cancelled".to_string());
            }
            let entry = fetched.meta;
            let data = fetched.data?;
            if let Some(pkt) =
                packer.push_file(&entry.relative_path, entry.last_write_time_100ns, &data)?
            {
                send_small_pipelined(stream, codec, &mut inflight_batches, pkt)?;
                watchdog.record_activity();
            }
            streamed_now += entry.size;
            sent_total += entry.size;
            emit_progress(&entry.relative_path, streamed_now, &mut last_emit);
        }
        drain_all_small(stream, codec, &mut packer, &mut inflight_batches)?;
        watchdog.record_activity();
    }

    for (entry, src_path, dup_opt, off) in remaining_items {
        if cancel.load(Ordering::Relaxed) {
            return Err("Cancelled".to_string());
        }
        if let Some(dup) = dup_opt {
            drain_all_small(stream, codec, &mut packer, &mut inflight_batches)?;
            let msg = format!(
                "DUP:{}\n{}\n{}",
                dup.source_rel_path, dup.target_rel_path, dup.size
            );
            codec.write_frame(stream, EncryptedFrameKind::Control, msg.as_bytes())?;
            let _ = stream.flush();
            let (_, ack) = codec.read_frame(stream)?;
            if ack != b"DUP_ACK" {
                return Err("Receiver rejected DuplicateOf clone".to_string());
            }
            watchdog.record_activity();
            streamed_now += entry.size;
            sent_total += entry.size;
            emit_progress(&entry.relative_path, streamed_now, &mut last_emit);
            continue;
        }

        drain_all_small(stream, codec, &mut packer, &mut inflight_batches)?;

        // Single-stream fallback / resumed large file on control stream
        let mut reader = open_shared_read_resilient(src_path)?;
        let skip_comp = should_skip_extension(src_path);
        let prioritize_media = *off == 0
            && is_streamable_media_path(src_path)
            && entry.size > MEDIA_PREVIEW_PRIORITY_BYTES * 2;
        let chunk_size = DEFAULT_STRIPE_CHUNK_BYTES;
        let mut hasher = CngSha256::new()?;
        let mut hbuf = vec![0u8; HIGH_BDP_IO_SLICE_BYTES];

        if prioritize_media {
            loop {
                let n = reader
                    .read(&mut hbuf)
                    .map_err(|e| format!("Hash media {:?}: {e}", src_path))?;
                if n == 0 {
                    break;
                }
                hasher.update(&hbuf[..n])?;
            }
            let schedule = build_chunk_schedule(entry.size, chunk_size, true);
            let mut cbuf = vec![0u8; chunk_size];
            for (chunk_idx, offset, want_len) in schedule {
                if cancel.load(Ordering::Relaxed) {
                    return Err("Cancelled".to_string());
                }
                reader
                    .seek(SeekFrom::Start(offset))
                    .map_err(|e| format!("Seek media {offset}: {e}"))?;
                reader
                    .read_exact(&mut cbuf[..want_len])
                    .map_err(|e| format!("Read media chunk: {e}"))?;
                let (flag, payload) = if skip_comp {
                    (CompressionFlag::Raw, cbuf[..want_len].to_vec())
                } else {
                    compressor.compress_smart(&cbuf[..want_len], DEFAULT_MIN_SAVINGS_PCT)
                };
                let hdr = StripedChunkHeader {
                    file_id: entry.file_id,
                    chunk_index: chunk_idx,
                    offset,
                    uncompressed_len: want_len as u32,
                    payload_len: payload.len() as u32,
                    compression: flag,
                };
                let wire = encode_striped_chunk(hdr, &payload);
                codec.write_frame(stream, EncryptedFrameKind::DataChunk, &wire)?;
                watchdog.record_activity();
                streamed_now += want_len as u64;
                emit_progress(&entry.relative_path, streamed_now, &mut last_emit);
            }
        } else {
            let mut hashed = 0u64;
            while hashed < *off {
                let want = ((*off - hashed) as usize).min(hbuf.len());
                let n = reader
                    .read(&mut hbuf[..want])
                    .map_err(|e| format!("Hash prefix: {e}"))?;
                if n == 0 {
                    break;
                }
                hasher.update(&hbuf[..n])?;
                hashed += n as u64;
            }
            streamed_now += *off;
            let mut offset = *off;
            let mut chunk_idx = 0u64;
            let mut cbuf = vec![0u8; chunk_size];
            while offset < entry.size {
                if cancel.load(Ordering::Relaxed) {
                    return Err("Cancelled".to_string());
                }
                let want_len = ((entry.size - offset) as usize).min(chunk_size);
                reader
                    .read_exact(&mut cbuf[..want_len])
                    .map_err(|e| format!("Read large chunk: {e}"))?;
                hasher.update(&cbuf[..want_len])?;
                let (flag, payload) = if skip_comp {
                    (CompressionFlag::Raw, cbuf[..want_len].to_vec())
                } else {
                    compressor.compress_smart(&cbuf[..want_len], DEFAULT_MIN_SAVINGS_PCT)
                };
                let hdr = StripedChunkHeader {
                    file_id: entry.file_id,
                    chunk_index: chunk_idx,
                    offset,
                    uncompressed_len: want_len as u32,
                    payload_len: payload.len() as u32,
                    compression: flag,
                };
                let wire = encode_striped_chunk(hdr, &payload);
                codec.write_frame(stream, EncryptedFrameKind::DataChunk, &wire)?;
                watchdog.record_activity();
                offset += want_len as u64;
                chunk_idx += 1;
                streamed_now += want_len as u64;
                emit_progress(&entry.relative_path, streamed_now, &mut last_emit);
            }
        }

        let _ = stream.flush();
        let digest = hasher.finalize()?;
        let verify_msg = format!("VERIFY:{}:{}", entry.file_id, hex_encode(&digest));
        codec.write_frame(stream, EncryptedFrameKind::Control, verify_msg.as_bytes())?;
        let _ = stream.flush();
        let (_, vack) = codec.read_frame(stream)?;
        let expected_ack = format!("VERIFY_ACK:{}:1", entry.file_id);
        if vack.as_slice() != expected_ack.as_bytes() {
            return Err(format!("Receiver SHA-256 verify failed for {}", entry.relative_path));
        }
        sent_total += entry.size;
    }

    drain_all_small(stream, codec, &mut packer, &mut inflight_batches)?;
    watchdog.record_activity();
    codec.write_frame(stream, EncryptedFrameKind::Control, b"LANE_B_DONE")?;
    let _ = stream.flush();
    Ok(sent_total)
}

fn send_clipboard_frame_v3(
    stream: &mut TcpStream,
    codec: &mut EncryptedFrameCodec,
    payload: &ClipboardPayload,
    watchdog: Option<&AutoCloseWatchdog>,
    on_status: &(dyn Fn(ShareCodeEvent) + Send + Sync),
) -> Result<(), String> {
    let wire = encode_clipboard_frame(payload)?;
    let kind = if wire.len() <= 60 * 1024 {
        EncryptedFrameKind::Control
    } else {
        EncryptedFrameKind::DataChunk
    };
    let _ = stream.set_write_timeout(Some(Duration::from_secs(15)));
    codec.write_frame(stream, kind, &wire)?;
    let _ = stream.flush();
    if let Some(wd) = watchdog {
        wd.record_activity();
    }
    on_status(ShareCodeEvent::ClipboardSent {
        is_image: payload.is_image(),
        bytes: payload.byte_len(),
    });
    Ok(())
}

/// Receiver-side `v3` multi-stream Dual-Lane + streaming multi-wave transfer engine with
/// periodic `256 MiB` `.supercopy.scresume` checkpoint persistence and bidirectional Clipboard Portal.
#[allow(clippy::too_many_arguments)]
pub fn receive_v3_encrypted_stream(
    ctrl_stream: &mut TcpStream,
    ctrl_codec: &mut EncryptedFrameCodec,
    winner_endpoint: SocketAddrV4,
    session_id: u32,
    secret: [u8; SESSION_SECRET_LEN],
    parallel_streams: usize,
    dest_dir: &Path,
    cancel: &Arc<AtomicBool>,
    max_wait: Duration,
    outbound_clipboard_rx: Option<&mpsc::Receiver<ClipboardPayload>>,
    on_status: &(dyn Fn(ShareCodeEvent) + Send + Sync),
) -> Result<u64, String> {
    receive_v3_encrypted_stream_inner(
        ctrl_stream,
        ctrl_codec,
        winner_endpoint,
        session_id,
        secret,
        parallel_streams,
        dest_dir,
        cancel,
        max_wait,
        outbound_clipboard_rx,
        true,
        None,
        None,
        on_status,
    )
}

#[allow(clippy::too_many_arguments)]
fn receive_v3_encrypted_stream_inner(
    ctrl_stream: &mut TcpStream,
    ctrl_codec: &mut EncryptedFrameCodec,
    winner_endpoint: SocketAddrV4,
    session_id: u32,
    secret: [u8; SESSION_SECRET_LEN],
    parallel_streams: usize,
    dest_dir: &Path,
    cancel: &Arc<AtomicBool>,
    max_wait: Duration,
    outbound_clipboard_rx: Option<&mpsc::Receiver<ClipboardPayload>>,
    send_hello: bool,
    initial_hello: Option<V3PeerHello>,
    mut pending_early_body: Option<Vec<u8>>,
    on_status: &(dyn Fn(ShareCodeEvent) + Send + Sync),
) -> Result<u64, String> {
    let checkpoint_path = dest_dir.join(".supercopy.scresume");
    let checkpoint_tracker = ResumeCheckpointTracker::default();
    let sf_receiver =
        SmallFileBatchReceiver::new(dest_dir.to_path_buf(), DEFAULT_RECEIVER_WRITER_THREADS);

    let mut grand_total_bytes = 0u64;
    let mut wave_idx = 0u64;
    let mut announced_wait = false;
    let mut peer_hostname = String::new();
    let mut peer_transport_mode = "tcp".to_string();
    let mut peer_relay_mode = String::new();
    if let Some(h) = initial_hello {
        if !h.hostname.is_empty() {
            peer_hostname = h.hostname;
        }
        if !h.transport_mode.is_empty() {
            peer_transport_mode = h.transport_mode;
        }
        if !h.relay_mode.is_empty() {
            peer_relay_mode = h.relay_mode;
        }
        on_status(ShareCodeEvent::ConnectedWaitingForFiles {
            peer_name: peer_hostname.clone(),
            active_mode: peer_transport_mode.clone(),
            relay_mode: peer_relay_mode.clone(),
        });
        announced_wait = true;
    }
    // Shared by Lane A (large striped files) and Lane B (small files) so progress/ETA never
    // freezes during a photo/video batch.
    let meter = ProgressMeter::new();

    // Send our encrypted HELLO frame immediately so the host sees our real PC hostname.
    if send_hello {
        let local_hello = V3PeerHello {
            hostname: local_hostname(),
            transport_mode: "tcp".to_string(),
            relay_mode: String::new(),
            duplex: false,
        };
        let _ = ctrl_stream.set_write_timeout(Some(Duration::from_secs(2)));
        let _ = ctrl_codec.write_frame(
            ctrl_stream,
            EncryptedFrameKind::Control,
            &encode_v3_hello_frame(&local_hello),
        );
        let _ = ctrl_stream.flush();
    }

    loop {
        // 1. Wait for next wave OFFER:<json> or ALL_WAVES_DONE
        let deadline = Instant::now() + max_wait;
        let mut last_tick = Instant::now();
        let offer = loop {
            if cancel.load(Ordering::Relaxed) {
                return Err("Transfer cancelled".to_string());
            }
            if Instant::now() >= deadline {
                return Err("Timed out waiting for the sender's file list".to_string());
            }
            if let Some(clip_rx) = outbound_clipboard_rx {
                while let Ok(payload) = clip_rx.try_recv() {
                    send_clipboard_frame_v3(ctrl_stream, ctrl_codec, &payload, None, on_status)?;
                }
            }
            if let Some(early) = pending_early_body.take() {
                if let Some(json_bytes) = early.strip_prefix(b"OFFER:") {
                    break ManifestOffer::from_json(&String::from_utf8_lossy(json_bytes))?;
                }
                if early == b"CLOSE" {
                    return Err("Sender closed the session".to_string());
                }
                if let Ok(Some(payload)) = decode_clipboard_frame(&early) {
                    on_status(ShareCodeEvent::ClipboardReceived { payload });
                }
                continue;
            }
            let _ = ctrl_stream.set_read_timeout(Some(Duration::from_millis(120)));
            let mut probe = [0u8; 1];
            match ctrl_stream.peek(&mut probe) {
                Ok(0) => {
                    if wave_idx > 0 {
                        ResumeCheckpointTracker::remove_checkpoint_file(&checkpoint_path);
                        return Ok(grand_total_bytes);
                    }
                    return Err("Sender closed the connection".to_string());
                }
                Ok(_) => {
                    let _ = ctrl_stream.set_read_timeout(Some(Duration::from_secs(30)));
                    let (_, body) = ctrl_codec.read_frame(ctrl_stream)?;
                    if let Some(hello) = decode_v3_hello_frame(&body) {
                        if !hello.hostname.is_empty() {
                            peer_hostname = hello.hostname;
                        }
                        if !hello.transport_mode.is_empty() {
                            peer_transport_mode = hello.transport_mode;
                        }
                        if !hello.relay_mode.is_empty() {
                            peer_relay_mode = hello.relay_mode;
                        }
                        on_status(ShareCodeEvent::ConnectedWaitingForFiles {
                            peer_name: peer_hostname.clone(),
                            active_mode: peer_transport_mode.clone(),
                            relay_mode: peer_relay_mode.clone(),
                        });
                        announced_wait = true;
                        last_tick = Instant::now();
                        continue;
                    }
                    if body == b"WAIT" {
                        if !announced_wait {
                            on_status(ShareCodeEvent::ConnectedWaitingForFiles {
                                peer_name: peer_hostname.clone(),
                                active_mode: peer_transport_mode.clone(),
                                relay_mode: peer_relay_mode.clone(),
                            });
                            announced_wait = true;
                            last_tick = Instant::now();
                        } else if last_tick.elapsed() >= Duration::from_secs(15) {
                            on_status(ShareCodeEvent::WaitingForFiles);
                            last_tick = Instant::now();
                        }
                        continue;
                    }
                    if let Ok(Some(payload)) = decode_clipboard_frame(&body) {
                        on_status(ShareCodeEvent::ClipboardReceived { payload });
                        continue;
                    }
                    if body == b"ALL_WAVES_DONE" {
                        let _ = ctrl_codec.write_frame(
                            ctrl_stream,
                            EncryptedFrameKind::Control,
                            b"ALL_WAVES_DONE_ACK",
                        );
                        let _ = ctrl_stream.flush();
                        ResumeCheckpointTracker::remove_checkpoint_file(&checkpoint_path);
                        return Ok(grand_total_bytes);
                    }
                    if body == b"CLOSE" {
                        return Err("Sender closed the session".to_string());
                    }
                    if let Some(json_bytes) = body.strip_prefix(b"OFFER:") {
                        break ManifestOffer::from_json(&String::from_utf8_lossy(json_bytes))?;
                    }
                }
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut =>
                {
                    if announced_wait && last_tick.elapsed() >= Duration::from_secs(15) {
                        on_status(ShareCodeEvent::WaitingForFiles);
                        last_tick = Instant::now();
                    }
                }
                Err(e) => return Err(format!("Waiting for encrypted offer failed: {e}")),
            }
        };
        wave_idx += 1;

        // 2. Sanitize every relative path & compute GetFileAttributesExW resume offsets
        let mut file_map: HashMap<u32, (ManifestFileEntry, PathBuf, PathBuf)> =
            HashMap::with_capacity(offer.files.len());
        let mut resume_offsets = Vec::with_capacity(offer.files.len());
        let mut skipped_bytes = 0u64;
        let mut has_fresh_large = false;
        for f in &offer.files {
            let target = resolve_safe_destination_path(dest_dir, &f.relative_path)?;
            let part_path = PathBuf::from(format!("{}.scpart", target.display()));
            let offset = if check_file_unchanged_fast(&target, f.size, f.last_write_time_100ns) {
                skipped_bytes += f.size;
                f.size
            } else if part_path.exists() {
                std::fs::metadata(&part_path)
                    .map(|m| m.len().min(f.size))
                    .unwrap_or(0)
            } else {
                0
            };
            if offset == 0 && f.size > SMALL_FILE_THRESHOLD_BYTES {
                has_fresh_large = true;
            }
            resume_offsets.push(ResumeOffset {
                file_id: f.file_id,
                offset,
            });
            file_map.insert(f.file_id, (f.clone(), target, part_path));
        }

        let accept = ManifestAccept {
            session_token: offer.session_token.clone(),
            worker_streams: parallel_streams.clamp(1, MAX_STRIPE_STREAMS) as u8,
            resume_offsets,
        };
        let accept_json = accept.to_json();
        let mut accept_wire = Vec::with_capacity(7 + accept_json.len());
        accept_wire.extend_from_slice(b"ACCEPT:");
        accept_wire.extend_from_slice(accept_json.as_bytes());
        let accept_kind = if accept_wire.len() <= 60 * 1024 {
            EncryptedFrameKind::Control
        } else {
            EncryptedFrameKind::DataChunk
        };
        ctrl_codec.write_frame(ctrl_stream, accept_kind, &accept_wire)?;
        let _ = ctrl_stream.flush();

        // 3. Open secondary SCW2 parallel sockets when this wave has large files & parallel_streams > 1
        let desired_extra = if has_fresh_large {
            parallel_streams.clamp(1, MAX_STRIPE_STREAMS).saturating_sub(1)
        } else {
            0
        };
        let mut extra_streams: Vec<(TcpStream, Option<EncryptedFrameCodec>)> = Vec::new();
        if desired_extra > 0 {
            let mut handles = Vec::with_capacity(desired_extra);
            for sid in 1..=(desired_extra as u8) {
                handles.push(std::thread::spawn(move || {
                    connect_v3_data_stream_codec(winner_endpoint, session_id, &secret, sid)
                }));
            }
            let mut ok_list: Vec<(u8, TcpStream, EncryptedFrameCodec)> = Vec::new();
            for h in handles {
                if let Ok(Ok(item)) = h.join() {
                    ok_list.push(item);
                }
            }
            ok_list.sort_by_key(|(id, _, _)| *id);
            let msg = format!("STREAMS:{}", ok_list.len());
            ctrl_codec.write_frame(ctrl_stream, EncryptedFrameKind::Control, msg.as_bytes())?;
            let _ = ctrl_stream.flush();
            let (_, ack) = ctrl_codec.read_frame(ctrl_stream)?;
            let host_accepted = std::str::from_utf8(&ack)
                .ok()
                .and_then(|s| s.strip_prefix("STREAMS_OK:"))
                .and_then(|n| n.parse::<usize>().ok())
                .unwrap_or(0);
            extra_streams = ok_list
                .into_iter()
                .take(host_accepted)
                .map(|(_, s, c)| (s, Some(c)))
                .collect();
        } else {
            ctrl_codec.write_frame(ctrl_stream, EncryptedFrameKind::Control, b"STREAMS:0")?;
            let _ = ctrl_stream.flush();
            let _ = ctrl_codec.read_frame(ctrl_stream)?;
        }

        // 4. Read Lane A plan (`LANE_A:<id1>,<id2>,...`)
        let (_, plan_body) = ctrl_codec.read_frame(ctrl_stream)?;
        let lane_a_ids: Vec<u32> = std::str::from_utf8(&plan_body)
            .ok()
            .and_then(|s| s.strip_prefix("LANE_A:"))
            .map(|list| {
                list.split(',')
                    .filter(|s| !s.is_empty())
                    .filter_map(|s| s.parse::<u32>().ok())
                    .collect()
            })
            .unwrap_or_default();

        // 5. Execute Lane A (parallel striped SCW2) + Lane B (control stream small-file batches/DUP)
        let lane_a_plan: Vec<(u32, PathBuf, u64)> = lane_a_ids
            .iter()
            .filter_map(|id| {
                file_map
                    .get(id)
                    .map(|(e, _, part)| (*id, part.clone(), e.size))
            })
            .collect();

        let (lane_a_digests, _lane_b_received) =
            if !lane_a_plan.is_empty() && !extra_streams.is_empty() {
                let cancel_a = Arc::clone(cancel);
                let meter_a = Arc::clone(&meter);
                meter.add_total(offer.total_bytes);
                meter.add_done(skipped_bytes);
                run_dual_lane_concurrent(
                    move || -> Result<HashMap<u32, [u8; 32]>, String> {
                        receive_lane_a_striped_sequence(
                            lane_a_plan,
                            extra_streams,
                            &cancel_a,
                            &meter_a,
                            on_status,
                        )
                    },
                    || -> Result<u64, String> {
                        receive_lane_b_control_stream(
                            ctrl_stream,
                            ctrl_codec,
                            &file_map,
                            &sf_receiver,
                            &checkpoint_tracker,
                            &checkpoint_path,
                            session_id,
                            dest_dir,
                            offer.total_bytes,
                            skipped_bytes,
                            cancel,
                            on_status,
                        )
                    },
                )?
            } else {
                drop(extra_streams);
                let b = receive_lane_b_control_stream(
                    ctrl_stream,
                    ctrl_codec,
                    &file_map,
                    &sf_receiver,
                    &checkpoint_tracker,
                    &checkpoint_path,
                    session_id,
                    dest_dir,
                    offer.total_bytes,
                    skipped_bytes,
                    cancel,
                    on_status,
                )?;
                (HashMap::new(), b)
            };

        // 6. Verify Lane A SHA-256 digests (if any) and complete WAVE_DONE handshake
        loop {
            let (_, body) = ctrl_codec.read_frame(ctrl_stream)?;
            if body == b"WAVE_DONE" {
                let _ = ctrl_codec.write_frame(
                    ctrl_stream,
                    EncryptedFrameKind::Control,
                    b"WAVE_DONE_ACK",
                );
                let _ = ctrl_stream.flush();
                break;
            }
            if let Some(rest) = body.strip_prefix(b"VERIFY:") {
                let text = std::str::from_utf8(rest)
                    .map_err(|_| "Invalid UTF-8 in Lane A VERIFY".to_string())?;
                let (id_s, hex_s) = text
                    .split_once(':')
                    .ok_or_else(|| "Malformed VERIFY frame".to_string())?;
                let file_id: u32 = id_s
                    .parse()
                    .map_err(|_| "Invalid file_id in VERIFY".to_string())?;
                let expected = hex_decode_32(hex_s)?;
                let actual = lane_a_digests
                    .get(&file_id)
                    .ok_or_else(|| format!("Missing Lane A digest for file_id {file_id}"))?;
                let (entry, target, part_path) = file_map
                    .get(&file_id)
                    .ok_or_else(|| format!("Unknown file_id {file_id}"))?;
                if *actual != expected {
                    let nack = format!("VERIFY_ACK:{file_id}:0");
                    let _ = ctrl_codec.write_frame(
                        ctrl_stream,
                        EncryptedFrameKind::Control,
                        nack.as_bytes(),
                    );
                    return Err(format!("Lane A SHA-256 mismatch on {}", entry.relative_path));
                }
                finalize_scpart_file_with_backoff(part_path, target, entry.last_write_time_100ns)?;
                let ack = format!("VERIFY_ACK:{file_id}:1");
                ctrl_codec.write_frame(
                    ctrl_stream,
                    EncryptedFrameKind::Control,
                    ack.as_bytes(),
                )?;
                let _ = ctrl_stream.flush();
                if let Some(total_c) =
                    checkpoint_tracker.record_confirmed(wave_idx, entry.size)
                {
                    let _ = ResumeCheckpointTracker::write_checkpoint_file(
                        &checkpoint_path,
                        session_id,
                        wave_idx,
                        total_c,
                    );
                }
                on_status(ShareCodeEvent::FileDone {
                    name: entry.relative_path.clone(),
                    verified: true,
                });
            }
        }

        grand_total_bytes = grand_total_bytes.saturating_add(offer.total_bytes);
    }
}

fn receive_lane_a_striped_sequence(
    files: Vec<(u32, PathBuf, u64)>,
    mut streams: Vec<(TcpStream, Option<EncryptedFrameCodec>)>,
    cancel: &Arc<AtomicBool>,
    meter: &Arc<ProgressMeter>,
    on_status: &(dyn Fn(ShareCodeEvent) + Send + Sync),
) -> Result<HashMap<u32, [u8; 32]>, String> {
    let mut digests = HashMap::with_capacity(files.len());
    if files.len() == 1 {
        let (file_id, part_path, size) = &files[0];
        let name = part_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        meter.set_current(&name);
        meter.emit(false, on_status);
        let stop_watch = Arc::new(AtomicBool::new(false));
        let stop_for_watch = Arc::clone(&stop_watch);
        let meter_for_watch = Arc::clone(meter);
        let stats = std::thread::scope(|scope| -> Result<_, String> {
            scope.spawn(|| {
                while !stop_for_watch.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(90));
                    meter_for_watch.maybe_emit(false, on_status);
                }
            });
            let meter_cb = Arc::clone(meter);
            let progress = Arc::new(move |bytes: u64| meter_cb.add_done(bytes));
            let result = receive_file_striped_parallel(
                part_path,
                *file_id,
                *size,
                std::mem::take(&mut streams),
                cancel,
                progress,
            );
            stop_watch.store(true, Ordering::Relaxed);
            result
        })?;
        meter.emit(false, on_status);
        digests.insert(*file_id, stats.sha256);
        return Ok(digests);
    }

    // Multiple large files in one wave: read each file's chunks across all SCW2 streams in parallel
    // while keeping each stream's AES-GCM codec state intact across files!
    for (file_id, part_path, expected_size) in files {
        if let Some(parent) = part_path.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = std::fs::create_dir_all(parent);
            }
        }
        {
            let f = OpenOptions::new()
                .create(true)
                .truncate(true)
                .read(true)
                .write(true)
                .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
                .open(&part_path)
                .map_err(|e| format!("Create Lane A {:?}: {e}", part_path))?;
            preallocate_file_win32(&f, expected_size)?;
        }

        let part_ref = &part_path;
        meter.set_current(
            &part_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
        );
        std::thread::scope(|s| -> Result<(), String> {
            let mut handles = Vec::with_capacity(streams.len());
            for (stream, codec_opt) in streams.iter_mut() {
                let cancel_ref = cancel;
                let meter_c = Arc::clone(meter);
                handles.push(s.spawn(move || -> Result<(), String> {
                    let mut file = OpenOptions::new()
                        .write(true)
                        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
                        .open(part_ref)
                        .map_err(|e| format!("Open Lane A {:?}: {e}", part_ref))?;
                    let Some(enc) = codec_opt.as_mut() else {
                        return Err("Missing SCW2 codec".to_string());
                    };
                    loop {
                        if cancel_ref.load(Ordering::Relaxed) {
                            return Err("Cancelled".to_string());
                        }
                        let (_, wire) = enc.read_frame(stream)?;
                        let (hdr, plain) = decode_striped_chunk(&wire)?;
                        if hdr.file_id != file_id {
                            return Err("Lane A file_id mismatch".to_string());
                        }
                        if hdr.chunk_index == u64::MAX && hdr.uncompressed_len == 0 {
                            break;
                        }
                        if hdr
                            .offset
                            .checked_add(plain.len() as u64)
                            .map(|end| end > expected_size)
                            .unwrap_or(true)
                        {
                            return Err(format!(
                                "Lane A chunk offset {} + {} exceeds declared size {}",
                                hdr.offset,
                                plain.len(),
                                expected_size
                            ));
                        }
                        file.seek(SeekFrom::Start(hdr.offset))
                            .map_err(|e| format!("Lane A seek {}: {e}", hdr.offset))?;
                        file.write_all(&plain)
                            .map_err(|e| format!("Lane A write: {e}"))?;
                        meter_c.add_done(plain.len() as u64);
                        meter_c.maybe_emit(false, on_status);
                    }
                    Ok(())
                }));
            }
            for h in handles {
                h.join().map_err(|_| "Lane A worker panicked".to_string())??;
            }
            Ok(())
        })?;

        let mut vf =
            File::open(&part_path).map_err(|e| format!("Open Lane A verify {:?}: {e}", part_path))?;
        let mut hasher = CngSha256::new()?;
        let mut vbuf = vec![0u8; HIGH_BDP_IO_SLICE_BYTES];
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err("Cancelled".to_string());
            }
            let n = vf
                .read(&mut vbuf)
                .map_err(|e| format!("Read Lane A verify: {e}"))?;
            if n == 0 {
                break;
            }
            hasher.update(&vbuf[..n])?;
        }
        digests.insert(file_id, hasher.finalize()?);
    }
    Ok(digests)
}

#[allow(clippy::too_many_arguments)]
fn receive_lane_b_control_stream(
    stream: &mut TcpStream,
    codec: &mut EncryptedFrameCodec,
    file_map: &HashMap<u32, (ManifestFileEntry, PathBuf, PathBuf)>,
    sf_receiver: &SmallFileBatchReceiver,
    checkpoint_tracker: &ResumeCheckpointTracker,
    checkpoint_path: &Path,
    session_id: u32,
    dest_dir: &Path,
    wave_total_bytes: u64,
    skipped_bytes: u64,
    cancel: &AtomicBool,
    on_status: &(dyn Fn(ShareCodeEvent) + Send + Sync),
) -> Result<u64, String> {
    let mut open_large_files: HashMap<u32, File> = HashMap::new();
    let mut received_bytes = skipped_bytes;
    let batch_total = wave_total_bytes.max(1);
    let started = Instant::now();
    let mut last_emit = Instant::now() - Duration::from_millis(200);

    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("Cancelled".to_string());
        }
        let (kind, body) = codec.read_frame(stream)?;
        match kind {
            EncryptedFrameKind::SmallFileBatch => {
                let pkt = SmallFileBatchPacket::from_wire_bytes(&body)?;
                let ack = sf_receiver.write_batch(&pkt)?;
                codec.write_frame(stream, EncryptedFrameKind::BatchAck, &ack.to_bytes())?;
                let _ = stream.flush();
                received_bytes = received_bytes.saturating_add(pkt.uncompressed_len as u64);
                if let Some(total_c) =
                    checkpoint_tracker.record_confirmed(pkt.batch_id, pkt.uncompressed_len as u64)
                {
                    let _ = ResumeCheckpointTracker::write_checkpoint_file(
                        checkpoint_path,
                        session_id,
                        pkt.batch_id,
                        total_c,
                    );
                }
                if last_emit.elapsed() >= Duration::from_millis(100) {
                    let elapsed = started.elapsed().as_secs_f64().max(0.05);
                    let bps = (received_bytes as f64 / elapsed) as u64;
                    let left = batch_total.saturating_sub(received_bytes);
                    let eta = if bps > 0 { left / bps } else { 0 };
                    on_status(ShareCodeEvent::TransferProgress {
                        sending: false,
                        current_file: format!("Batch #{} ({} files)", pkt.batch_id, ack.files_written),
                        bytes_transferred: received_bytes.min(batch_total),
                        total_bytes: batch_total,
                        bytes_per_sec: bps,
                        eta_seconds: eta,
                    });
                    last_emit = Instant::now();
                }
            }
            EncryptedFrameKind::DataChunk => {
                let (hdr, plain) = decode_striped_chunk(&body)?;
                let (entry, target, part_path) = file_map
                    .get(&hdr.file_id)
                    .ok_or_else(|| format!("Unknown file_id {} in encrypted chunk", hdr.file_id))?;

                if !open_large_files.contains_key(&hdr.file_id) {
                    if let Some(parent) = target.parent() {
                        sf_receiver.dir_cache().ensure_dir(parent)?;
                    }
                    let f = OpenOptions::new()
                        .create(true)
                        .read(true)
                        .write(true)
                        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
                        .open(part_path)
                        .map_err(|e| format!("Open .scpart {:?}: {e}", part_path))?;
                    let cur_len = f.metadata().map(|m| m.len()).unwrap_or(0);
                    if cur_len < entry.size && entry.size > 0 {
                        let _ = preallocate_file_win32(&f, entry.size);
                    }
                    open_large_files.insert(hdr.file_id, f);
                }
                let file = open_large_files.get_mut(&hdr.file_id).unwrap();
                if hdr
                    .offset
                    .checked_add(plain.len() as u64)
                    .map(|end| end > entry.size)
                    .unwrap_or(true)
                {
                    return Err(format!(
                        "Lane B chunk offset {} + {} exceeds declared size {}",
                        hdr.offset,
                        plain.len(),
                        entry.size
                    ));
                }
                file.seek(SeekFrom::Start(hdr.offset))
                    .map_err(|e| format!("Seek .scpart {}: {e}", hdr.offset))?;
                file.write_all(&plain)
                    .map_err(|e| format!("Write .scpart: {e}"))?;
                received_bytes = received_bytes.saturating_add(plain.len() as u64);
                if last_emit.elapsed() >= Duration::from_millis(100) {
                    let elapsed = started.elapsed().as_secs_f64().max(0.05);
                    let bps = (received_bytes as f64 / elapsed) as u64;
                    let left = batch_total.saturating_sub(received_bytes);
                    let eta = if bps > 0 { left / bps } else { 0 };
                    on_status(ShareCodeEvent::TransferProgress {
                        sending: false,
                        current_file: entry.relative_path.clone(),
                        bytes_transferred: received_bytes.min(batch_total),
                        total_bytes: batch_total,
                        bytes_per_sec: bps,
                        eta_seconds: eta,
                    });
                    last_emit = Instant::now();
                }
            }
            EncryptedFrameKind::Control => {
                if body == b"LANE_B_DONE" {
                    break;
                }
                if body == b"CLOSE" {
                    return Err("Sender closed the session mid-batch".to_string());
                }
                if let Some(rest) = body.strip_prefix(b"DUP:") {
                    let text = std::str::from_utf8(rest)
                        .map_err(|_| "Invalid UTF-8 in DUP frame".to_string())?;
                    let mut lines = text.split('\n');
                    let src_rel = lines.next().unwrap_or("").to_owned();
                    let dst_rel = lines.next().unwrap_or("").to_owned();
                    let size: u64 = lines.next().unwrap_or("0").parse().unwrap_or(0);
                    let dup = DuplicateOfEntry {
                        source_rel_path: src_rel,
                        target_rel_path: dst_rel.clone(),
                        size,
                    };
                    apply_duplicate_local_clone(dest_dir, &dup, sf_receiver.dir_cache())?;
                    codec.write_frame(stream, EncryptedFrameKind::Control, b"DUP_ACK")?;
                    let _ = stream.flush();
                    received_bytes = received_bytes.saturating_add(size);
                    on_status(ShareCodeEvent::FileDone {
                        name: dst_rel,
                        verified: true,
                    });
                    continue;
                }
                if let Some(rest) = body.strip_prefix(b"VERIFY:") {
                    let text = std::str::from_utf8(rest)
                        .map_err(|_| "Invalid UTF-8 in VERIFY frame".to_string())?;
                    let (id_s, hex_s) = text
                        .split_once(':')
                        .ok_or_else(|| "Malformed VERIFY frame".to_string())?;
                    let file_id: u32 = id_s
                        .parse()
                        .map_err(|_| "Invalid file_id in VERIFY".to_string())?;
                    let expected_digest = hex_decode_32(hex_s)?;

                    if let Some(mut f) = open_large_files.remove(&file_id) {
                        let _ = f.flush();
                        drop(f);
                    } else if !file_map.contains_key(&file_id) {
                        return Err(format!("Unknown file_id {file_id} in VERIFY"));
                    } else {
                        // Lane A VERIFY arrived right after Lane B finished! Break out so caller handles Lane A verifies.
                        // Wait: Lane A VERIFY is only sent AFTER both lanes finish in `send_v3_wave_dual_lane`.
                        // If we ever hit a Lane A file_id here, return cleanly!
                        return Err(format!("Unexpected Lane A VERIFY for {file_id} inside Lane B"));
                    }
                    let (entry, target, part_path) = file_map.get(&file_id).unwrap();
                    let mut vf = File::open(part_path)
                        .map_err(|e| format!("Re-open {:?} for SHA-256 verify: {e}", part_path))?;
                    let mut hasher = CngSha256::new()?;
                    let mut vbuf = vec![0u8; HIGH_BDP_IO_SLICE_BYTES];
                    loop {
                        if cancel.load(Ordering::Relaxed) {
                            return Err("Cancelled".to_string());
                        }
                        let n = vf
                            .read(&mut vbuf)
                            .map_err(|e| format!("Read verify {:?}: {e}", part_path))?;
                        if n == 0 {
                            break;
                        }
                        hasher.update(&vbuf[..n])?;
                    }
                    drop(vf);
                    let actual_digest = hasher.finalize()?;
                    if actual_digest != expected_digest {
                        let nack = format!("VERIFY_ACK:{file_id}:0");
                        let _ = codec.write_frame(
                            stream,
                            EncryptedFrameKind::Control,
                            nack.as_bytes(),
                        );
                        return Err(format!("SHA-256 mismatch on {}", entry.relative_path));
                    }
                    finalize_scpart_file_with_backoff(part_path, target, entry.last_write_time_100ns)?;
                    let ack = format!("VERIFY_ACK:{file_id}:1");
                    codec.write_frame(stream, EncryptedFrameKind::Control, ack.as_bytes())?;
                    let _ = stream.flush();
                    if let Some(total_c) =
                        checkpoint_tracker.record_confirmed(file_id as u64, entry.size)
                    {
                        let _ = ResumeCheckpointTracker::write_checkpoint_file(
                            checkpoint_path,
                            session_id,
                            file_id as u64,
                            total_c,
                        );
                    }
                    on_status(ShareCodeEvent::FileDone {
                        name: entry.relative_path.clone(),
                        verified: true,
                    });
                }
            }
            EncryptedFrameKind::BatchAck | EncryptedFrameKind::DuplexMux => {}
        }
    }
    Ok(received_bytes)
}
