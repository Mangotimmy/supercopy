//! True Single Full-Duplex Multiplexed P2P Stream (`src/net_transfer/duplex_session.rs`).
//!
//! Runs simultaneous bidirectional file transfers (`A → B` and `B → A`), live Clipboard Portal
//! frames, and health heartbeats over **one** TCP socket split via `TcpStream::try_clone()` into
//! dedicated concurrent Writer and Reader OS threads:
//!
//! - **WAN mode (`DuplexTransport::Encrypted`)**: wraps every multiplexed envelope inside
//!   `EncryptedFrameKind::DuplexMux` using split `EncryptedFrameWriter` / `EncryptedFrameReader`
//!   (AES-256-GCM with domain-separated direction nonces and strict monotonic counters).
//! - **LAN mode (`DuplexTransport::Plain`)**: uses lightweight 22-byte binary frames with zero
//!   crypto overhead over the local subnet.
//! - **Fair Priority Multiplexer**: Control, Clipboard, and verification ACKs travel on the
//!   high-priority queue ahead of bounded-backpressure `128 KiB` data slices so bulk transfers
//!   never cause head-of-line blocking in either direction.

use crate::net_transfer::clipboard_portal::{
    decode_clipboard_frame, encode_clipboard_frame, ClipboardPayload,
};
use crate::net_transfer::engine::{
    collect_manifest_files, finalize_scpart_file_with_backoff, open_shared_read_resilient,
};
use crate::net_transfer::ntdll_compress::{
    decompress_buffer, should_skip_extension, CompressionFlag, NtdllCompressor,
    DEFAULT_MIN_SAVINGS_PCT,
};
use crate::net_transfer::protocol::{
    resolve_safe_destination_path, CngSha256, ManifestAccept, ManifestFileEntry, ManifestOffer,
    ResumeOffset,
};
use crate::net_transfer::small_file_batch::{
    apply_duplicate_local_clone, BatchAck, DirCache, DuplicateOfEntry, ParallelSmallFileReader,
    SessionDedupeTracker, SmallFileBatchPacket, SmallFileBatchReceiver, SmallFilePacker,
    DEFAULT_PACKED_ACK_WINDOW, DEFAULT_RECEIVER_WRITER_THREADS, SMALL_FILE_THRESHOLD_BYTES,
};
use crate::net_transfer::striped_transport::{
    check_file_unchanged_fast,
};
use crate::net_transfer::wan_crypto::{
    AutoCloseStatus, AutoCloseWatchdog, EncryptedFrameKind, EncryptedFrameReader,
    EncryptedFrameWriter, MAX_DATA_CHUNK_LEN,
};
use std::collections::{HashMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::{Shutdown, TcpStream};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use windows::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

const PLAIN_FRAME_MAGIC: [u8; 4] = *b"SCDM";
const MUX_ENVELOPE_HEADER_LEN: usize = 18;
const DUPLEX_CHUNK_BYTES: usize = 128 * 1024;
const MAX_INFLIGHT_DATA_FRAMES: usize = 32;
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(10);

const CH_SYS: u8 = 0;
const CH_CTRL: u8 = 1;
const CH_DATA: u8 = 2;

const OP_PING: u8 = 1;
const OP_PONG: u8 = 2;
const OP_CLIPBOARD: u8 = 3;
const OP_CLOSE: u8 = 4;
const OP_STAGED_PREVIEW: u8 = 5;

/// Lightweight staged-file preview entry synced over `CH_SYS / OP_STAGED_PREVIEW` so the
/// connected peer can immediately see which files the sender has staged before clicking Send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedFileEntry {
    pub name: String,
    pub size_bytes: u64,
    pub is_dir: bool,
}

static LOCAL_STAGED_SNAPSHOT: std::sync::OnceLock<Mutex<(u64, Vec<StagedFileEntry>)>> =
    std::sync::OnceLock::new();

fn staged_snapshot_store() -> &'static Mutex<(u64, Vec<StagedFileEntry>)> {
    LOCAL_STAGED_SNAPSHOT.get_or_init(|| Mutex::new((0, Vec::new())))
}

/// Updates the process-wide staged file preview list broadcast to any active full-duplex peer.
pub fn set_local_staged_files(files: Vec<StagedFileEntry>) {
    let mut g = staged_snapshot_store()
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    if g.1 != files {
        g.0 = g.0.wrapping_add(1).max(1);
        g.1 = files;
    }
}

fn encode_staged_preview(files: &[StagedFileEntry]) -> Vec<u8> {
    let mut out = String::new();
    for entry in files.iter().take(100) {
        let clean_name: String = entry
            .name
            .chars()
            .filter(|c| *c != '\t' && *c != '\r' && *c != '\n')
            .collect();
        let line = format!(
            "{}\t{}\t{}\n",
            clean_name,
            entry.size_bytes,
            if entry.is_dir { 1 } else { 0 }
        );
        if out.len() + line.len() > 16 * 1024 {
            break;
        }
        out.push_str(&line);
    }
    out.into_bytes()
}

fn decode_staged_preview(raw: &[u8]) -> Vec<StagedFileEntry> {
    let Ok(text) = std::str::from_utf8(raw) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in text.lines().take(100) {
        let mut parts = line.splitn(3, '\t');
        let Some(name) = parts.next() else {
            continue;
        };
        if name.trim().is_empty() {
            continue;
        }
        let size_bytes = parts
            .next()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let is_dir = parts.next().map(|s| s == "1").unwrap_or(false);
        out.push(StagedFileEntry {
            name: name.to_string(),
            size_bytes,
            is_dir,
        });
    }
    out
}

// Offer/accept param was zero and ignored by older peers. Only upgraded
// pairs use existing FILE_VERIFY_ACK frames to bound the receiver clone backlog.
const CAP_DUP_ACK: u64 = 1;
const CAP_PHASE_PROGRESS: u64 = 2;
const CAP_OPTIONAL_HASH: u64 = 4;
const CAP_WANT_HASH: u64 = 8;
const CAP_WANT_DEDUPE: u64 = 16;
const CAPABILITIES: u64 = CAP_DUP_ACK | CAP_PHASE_PROGRESS | CAP_OPTIONAL_HASH;
const DUP_ACK_WINDOW: usize = 32;

const OP_BATCH_OFFER: u8 = 10;
const OP_BATCH_ACCEPT: u8 = 11;
const OP_BATCH_DECLINE: u8 = 12;
const OP_WAVE_DONE: u8 = 13;
const OP_BATCH_DONE_ACK: u8 = 14;
const OP_STAGE_PROGRESS: u8 = 16;
const OP_BATCH_PREPARING: u8 = 17;
#[allow(dead_code)]
const OP_BATCH_ABORT: u8 = 15;

const OP_SMALL_BATCH: u8 = 20;
const OP_SMALL_BATCH_ACK: u8 = 21;
const OP_DUP_ENTRY: u8 = 22;
const OP_FILE_SEEK: u8 = 23;
const OP_FILE_CHUNK: u8 = 24;
const OP_FILE_END: u8 = 25;
const OP_FILE_VERIFY_ACK: u8 = 26;

/// Transport framing backend for a single full-duplex TCP connection.
pub enum DuplexTransport {
    Encrypted {
        writer: EncryptedFrameWriter,
        reader: EncryptedFrameReader,
    },
    Plain,
}

/// Callback decision for an incoming batch offer on the full-duplex stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DuplexOfferDecision {
    Accept,
    Decline(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DuplexPhase {
    Preparing, WaitingForPeer, Hashing, Packing, Transferring, Verifying,
    FileCompleted, Extracting, Finalizing, Completed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplexProgress {
    pub sending: bool,
    pub batch_id: u32,
    pub phase: DuplexPhase,
    pub current_file: String,
    pub file_bytes: u64,
    pub file_size: u64,
    pub files_completed: usize,
    pub phase_files_completed: usize,
    pub files_total: usize,
    pub bytes_transferred: u64,
    pub total_bytes: u64,
    pub bytes_per_sec: u64,
    pub eta_seconds: u64,
}

type EventHandlerRef<'a> = dyn Fn(DuplexEvent) + Send + Sync + 'a;

/// Logical bytes exclude pack headers. Completion counts are advanced only after
/// a receiver commit or its acknowledgement. Throttle snapshots, never completions.
struct Meter {
    snapshot: DuplexProgress,
    last_emit: Instant,
    last_bytes: u64,
    last_files: usize,
    fps: f64,
    bps: f64,
    all_verified: bool,
}

impl Meter {
    fn new(sending: bool, batch_id: u32, total_bytes: u64, files_total: usize) -> Self {
        Self {
            snapshot: DuplexProgress {
                sending, batch_id, phase: DuplexPhase::Preparing,
                current_file: String::new(), file_bytes: 0, file_size: 0,
                files_completed: 0, phase_files_completed: 0, files_total, bytes_transferred: 0, total_bytes,
                bytes_per_sec: 0, eta_seconds: 0,
            },
            last_emit: Instant::now(), last_bytes: 0, last_files: 0,
            fps: 0.0, bps: 0.0, all_verified: true,
        }
    }

    fn report(&mut self, phase: DuplexPhase, name: &str, progress: u64, size: u64,
              total_done: u64, emit: &EventHandlerRef<'_>) {
        let snap = &mut self.snapshot;
        let dt = self.last_emit.elapsed().as_secs_f64();
        let terminal = phase == DuplexPhase::FileCompleted;
        let refresh = dt >= 0.09 || matches!(phase, DuplexPhase::Completed |
            DuplexPhase::WaitingForPeer | DuplexPhase::Finalizing | DuplexPhase::Preparing
            | DuplexPhase::Extracting);
        if !terminal && !refresh && (phase == snap.phase || snap.phase == DuplexPhase::FileCompleted) {
            return;
        }
        snap.current_file.clear();
        snap.current_file.push_str(name);
        snap.phase = phase;
        snap.file_bytes = progress;
        snap.file_size = size;
        snap.bytes_transferred = total_done.min(snap.total_bytes);
        if terminal {
            snap.files_completed += 1;
        }
        if dt >= 0.09 {
            let blend = if self.bps == 0.0 && self.fps == 0.0 { 1.0 } else { 1.0 - (-dt/1.2).exp() };
            self.bps += blend * (snap.bytes_transferred.saturating_sub(self.last_bytes) as f64 / dt - self.bps);
            self.fps += blend * (snap.files_completed.saturating_sub(self.last_files) as f64 / dt - self.fps);
            self.last_bytes = snap.bytes_transferred;
            self.last_files = snap.files_completed;
            self.last_emit = Instant::now();
        }
        let seconds = |remaining: u64, rate: f64| if rate > 0.0 { remaining as f64 / rate } else { 0.0 };
        snap.bytes_per_sec = self.bps as u64;
        snap.eta_seconds = seconds(snap.total_bytes - snap.bytes_transferred, self.bps)
            .max(seconds(snap.files_total.saturating_sub(snap.files_completed) as u64, self.fps)).ceil() as u64;
        if refresh && !matches!(phase, DuplexPhase::Preparing | DuplexPhase::WaitingForPeer) {
            emit(DuplexEvent::Progress {
                sending: snap.sending, current_file: name.to_owned(),
                bytes_transferred: snap.bytes_transferred, total_bytes: snap.total_bytes,
                bytes_per_sec: snap.bytes_per_sec, eta_seconds: snap.eta_seconds,
            });
        }
        emit(DuplexEvent::DuplexProgress(snap.clone()));
    }

    fn complete(&mut self, entry: &ManifestFileEntry, done: u64, verified: bool, emit: &EventHandlerRef<'_>) {
        self.all_verified &= verified;
        self.report(DuplexPhase::FileCompleted, &entry.relative_path, entry.size, entry.size, done, emit);
        emit(DuplexEvent::FileDone {
            sending: self.snapshot.sending, name: entry.relative_path.clone(), verified,
        });
    }
}

/// Unified status events emitted by the symmetric full-duplex session engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DuplexEvent {
    DuplexProgress(DuplexProgress),
    BatchStarted {
        sending: bool,
        batch_id: u32,
        title: String,
        total_bytes: u64,
        resumed_bytes: u64,
        file_count: usize,
        payload_is_dir: bool,
    },
    Progress {
        sending: bool,
        current_file: String,
        bytes_transferred: u64,
        total_bytes: u64,
        bytes_per_sec: u64,
        eta_seconds: u64,
    },
    FileDone {
        sending: bool,
        name: String,
        verified: bool,
    },
    BatchDone {
        sending: bool,
        files: u64,
        elapsed_ms: u64,
        all_verified: bool,
        bytes: u64,
        first_item: String,
    },
    BatchFailed {
        sending: bool,
        detail: String,
    },
    ClipboardReceived {
        payload: ClipboardPayload,
    },
    ClipboardSent {
        is_image: bool,
        bytes: usize,
    },
    PeerStagedFiles {
        files: Vec<StagedFileEntry>,
    },
    Disconnected {
        clean: bool,
        reason: String,
    },
}

#[derive(Debug, Clone)]
struct MuxFrame {
    channel: u8,
    op: u8,
    batch_id: u32,
    file_id: u32,
    param: u64,
    body: Vec<u8>,
}

impl MuxFrame {
    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(MUX_ENVELOPE_HEADER_LEN + self.body.len());
        out.push(self.channel);
        out.push(self.op);
        out.extend_from_slice(&self.batch_id.to_le_bytes());
        out.extend_from_slice(&self.file_id.to_le_bytes());
        out.extend_from_slice(&self.param.to_le_bytes());
        out.extend_from_slice(&self.body);
        out
    }

    fn decode(raw: &[u8]) -> Result<Self, String> {
        if raw.len() < MUX_ENVELOPE_HEADER_LEN {
            return Err("Duplex mux frame shorter than 18-byte header".to_string());
        }
        let channel = raw[0];
        let op = raw[1];
        let batch_id = u32::from_le_bytes([raw[2], raw[3], raw[4], raw[5]]);
        let file_id = u32::from_le_bytes([raw[6], raw[7], raw[8], raw[9]]);
        let param = u64::from_le_bytes([
            raw[10], raw[11], raw[12], raw[13], raw[14], raw[15], raw[16], raw[17],
        ]);
        Ok(Self {
            channel,
            op,
            batch_id,
            file_id,
            param,
            body: raw[MUX_ENVELOPE_HEADER_LEN..].to_vec(),
        })
    }
}

#[derive(Default)]
struct MuxQueueState {
    hi: VecDeque<MuxFrame>,
    data: VecDeque<MuxFrame>,
    closed: bool,
}

/// Fair priority multiplexer queue: `hi` frames (system/control/clipboard/ACKs) always preempt
/// `data` frames, while `data` enforces bounded backpressure (`MAX_INFLIGHT_DATA_FRAMES`).
struct FairMuxSender {
    inner: Arc<(Mutex<MuxQueueState>, Condvar)>,
}

impl Clone for FairMuxSender {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl FairMuxSender {
    fn new() -> Self {
        Self {
            inner: Arc::new((Mutex::new(MuxQueueState::default()), Condvar::new())),
        }
    }

    fn send_hi(&self, frame: MuxFrame) -> Result<(), String> {
        let (lock, cv) = &*self.inner;
        let mut g = lock.lock().unwrap_or_else(|p| p.into_inner());
        if g.closed {
            return Err("Duplex stream closed".to_string());
        }
        g.hi.push_back(frame);
        cv.notify_all();
        Ok(())
    }

    fn send_data(&self, frame: MuxFrame, cancel: &AtomicBool) -> Result<(), String> {
        let (lock, cv) = &*self.inner;
        let mut g = lock.lock().unwrap_or_else(|p| p.into_inner());
        while !g.closed && g.data.len() >= MAX_INFLIGHT_DATA_FRAMES {
            if cancel.load(Ordering::Relaxed) {
                return Err("Transfer cancelled".to_string());
            }
            let (next, _) = cv
                .wait_timeout(g, Duration::from_millis(50))
                .unwrap_or_else(|p| p.into_inner());
            g = next;
        }
        if g.closed {
            return Err("Duplex stream closed".to_string());
        }
        if cancel.load(Ordering::Relaxed) {
            return Err("Transfer cancelled".to_string());
        }
        g.data.push_back(frame);
        cv.notify_all();
        Ok(())
    }

    fn pop_next_timeout(&self, timeout: Duration) -> Option<MuxFrame> {
        let (lock, cv) = &*self.inner;
        let mut g = lock.lock().unwrap_or_else(|p| p.into_inner());
        if g.hi.is_empty() && g.data.is_empty() && !g.closed {
            let (next, _) = cv
                .wait_timeout(g, timeout)
                .unwrap_or_else(|p| p.into_inner());
            g = next;
        }
        if let Some(f) = g.hi.pop_front() {
            return Some(f);
        }
        if let Some(f) = g.data.pop_front() {
            cv.notify_all();
            return Some(f);
        }
        None
    }

    fn close(&self) {
        let (lock, cv) = &*self.inner;
        let mut g = lock.lock().unwrap_or_else(|p| p.into_inner());
        g.closed = true;
        cv.notify_all();
    }

    fn is_closed(&self) -> bool {
        self.inner.0.lock().unwrap_or_else(|p| p.into_inner()).closed
    }
}

enum TxBackend {
    Encrypted(EncryptedFrameWriter),
    Plain,
}

enum RxBackend {
    Encrypted(EncryptedFrameReader),
    Plain(Vec<u8>),
}

impl TxBackend {
    fn write_mux_frame(&mut self, stream: &mut TcpStream, frame: &MuxFrame) -> Result<(), String> {
        let payload = frame.encode();
        match self {
            TxBackend::Encrypted(writer) => {
                writer.write_frame(stream, EncryptedFrameKind::DuplexMux, &payload)?;
                Ok(())
            }
            TxBackend::Plain => {
                let len = u32::try_from(payload.len())
                    .map_err(|_| "Plain duplex frame exceeds u32".to_string())?;
                if len as usize > MAX_DATA_CHUNK_LEN + MUX_ENVELOPE_HEADER_LEN {
                    return Err("Plain duplex frame exceeds Anti-DoS cap".to_string());
                }
                let mut hdr = [0u8; 8];
                hdr[0..4].copy_from_slice(&PLAIN_FRAME_MAGIC);
                hdr[4..8].copy_from_slice(&len.to_le_bytes());
                stream
                    .write_all(&hdr)
                    .map_err(|e| format!("Plain duplex header write failed: {e}"))?;
                stream
                    .write_all(&payload)
                    .map_err(|e| format!("Plain duplex body write failed: {e}"))?;
                Ok(())
            }
        }
    }
}

impl RxBackend {
    fn read_mux_frame(&mut self, stream: &mut TcpStream) -> Result<MuxFrame, String> {
        match self {
            RxBackend::Encrypted(reader) => {
                let (kind, payload) = reader.read_frame(stream)?;
                match kind {
                    EncryptedFrameKind::DuplexMux => MuxFrame::decode(&payload),
                    EncryptedFrameKind::Control => {
                        // Legacy close / clipboard compatibility inside an upgraded stream
                        if payload == b"CLOSE" {
                            return Ok(MuxFrame {
                                channel: CH_SYS,
                                op: OP_CLOSE,
                                batch_id: 0,
                                file_id: 0,
                                param: 0,
                                body: Vec::new(),
                            });
                        }
                        if decode_clipboard_frame(&payload)?.is_some() {
                            return Ok(MuxFrame {
                                channel: CH_SYS,
                                op: OP_CLIPBOARD,
                                batch_id: 0,
                                file_id: 0,
                                param: 0,
                                body: payload,
                            });
                        }
                        Err("Unexpected control frame inside DuplexMux session".to_string())
                    }
                    other => Err(format!("Unexpected encrypted frame kind in duplex: {other:?}")),
                }
            }
            RxBackend::Plain(buf) => {
                let mut hdr = [0u8; 8];
                stream
                    .read_exact(&mut hdr)
                    .map_err(|e| format!("Plain duplex header read failed: {e}"))?;
                if hdr[0..4] != PLAIN_FRAME_MAGIC {
                    return Err("Invalid plain duplex frame magic".to_string());
                }
                let len = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as usize;
                if len < MUX_ENVELOPE_HEADER_LEN || len > MAX_DATA_CHUNK_LEN + MUX_ENVELOPE_HEADER_LEN
                {
                    return Err(format!("Plain duplex frame length {len} out of bounds"));
                }
                buf.resize(len, 0);
                stream
                    .read_exact(buf)
                    .map_err(|e| format!("Plain duplex body read failed: {e}"))?;
                MuxFrame::decode(buf)
            }
        }
    }
}

/// Live full-duplex session control handle returned if a caller wants external push/stop hooks.
#[derive(Clone)]
pub struct DuplexSessionController {
    pub outbound_tx: mpsc::Sender<Vec<PathBuf>>,
    pub clipboard_tx: mpsc::Sender<ClipboardPayload>,
    pub cancel: Arc<AtomicBool>,
}

/// Dial an optional link-local interface without changing the framing or codec.
pub fn connect_on_interface(
    target: std::net::SocketAddrV4,
    local: Option<std::net::SocketAddrV4>,
    timeout: Duration,
) -> Result<TcpStream, String> {
    match local {
        Some(addr) if addr.port() == 0 && !addr.ip().is_unspecified() => {
            super::multipath_nic::connect_tcp_bound_to_local_ip(*addr.ip(), target, timeout)
        }
        Some(_) => Err("Expected an assigned IPv4 address and ephemeral port".into()),
        None => TcpStream::connect_timeout(&target.into(), timeout).map_err(|e| e.to_string()),
    }
}

/// Executes a symmetric, single-socket, true full-duplex session on `stream`.
///
/// Both endpoints run this exact same loop concurrently:
/// - Outbound files queued on `outbound_batch_rx` stream out as Waves & Chunks while
/// - Inbound files arriving from the peer stream into `dest_dir` concurrently, and
/// - Clipboard frames flow both ways immediately with priority queuing.
#[allow(clippy::too_many_arguments)]
pub fn run_duplex_session(
    stream: TcpStream,
    transport: DuplexTransport,
    local_hostname_str: String,
    peer_hostname: String,
    dest_dir: PathBuf,
    sha256_verify: bool,
    resume_scpart: bool,
    outbound_batch_rx: mpsc::Receiver<Vec<PathBuf>>,
    clipboard_rx: Option<mpsc::Receiver<ClipboardPayload>>,
    cancel: Arc<AtomicBool>,
    peer_reset: Option<Arc<AtomicBool>>,
    watchdog: Option<Arc<AutoCloseWatchdog>>,
    confirm_offer: Arc<dyn Fn(&ManifestOffer) -> DuplexOfferDecision + Send + Sync>,
    on_event: Arc<dyn Fn(DuplexEvent) + Send + Sync>,
) -> Result<(), String> {
    let tuning = crate::net_transfer::tcp_tuning::apply_optimal_tcp_socket_tuning(&stream);
    crate::platform::console::log_event("P2P-TCP", &format!("Effective socket settings {tuning:?}"));
    let mut tx_stream = stream
        .try_clone()
        .map_err(|e| format!("Failed cloning duplex TCP socket: {e}"))?;
    let _ = tx_stream.set_write_timeout(Some(Duration::from_secs(30)));
    let _ = stream.set_read_timeout(Some(Duration::from_millis(600)));

    let (tx_backend, rx_backend) = match transport {
        DuplexTransport::Encrypted { writer, reader } => {
            (TxBackend::Encrypted(writer), RxBackend::Encrypted(reader))
        }
        DuplexTransport::Plain => (TxBackend::Plain, RxBackend::Plain(Vec::new())),
    };

    let mux = FairMuxSender::new();
    let session_done = Arc::new(AtomicBool::new(false));
    let remote_closed = Arc::new(AtomicBool::new(false));
    let (out_reply_tx, out_reply_rx) = mpsc::channel::<MuxFrame>();
    let (in_msg_tx, in_msg_rx) = mpsc::channel::<MuxFrame>();

    // Forward local staged-file preview changes onto the high-priority mux queue so the peer
    // immediately sees which files we have added to our queue (even before clicking Send).
    {
        let mux_staged = mux.clone();
        let done_staged = Arc::clone(&session_done);
        let cancel_staged = Arc::clone(&cancel);
        std::thread::spawn(move || {
            let mut last_sent_rev: u64 = u64::MAX;
            while !done_staged.load(Ordering::Relaxed) && !cancel_staged.load(Ordering::Relaxed) {
                let maybe_send = {
                    let g = staged_snapshot_store()
                        .lock()
                        .unwrap_or_else(|p| p.into_inner());
                    if last_sent_rev == u64::MAX {
                        last_sent_rev = g.0;
                        if g.1.is_empty() {
                            None
                        } else {
                            Some(g.1.clone())
                        }
                    } else if g.0 != last_sent_rev {
                        last_sent_rev = g.0;
                        Some(g.1.clone())
                    } else {
                        None
                    }
                };
                if let Some(files) = maybe_send {
                    if mux_staged
                        .send_hi(MuxFrame {
                            channel: CH_SYS,
                            op: OP_STAGED_PREVIEW,
                            batch_id: 0,
                            file_id: 0,
                            param: 0,
                            body: encode_staged_preview(&files),
                        })
                        .is_err()
                    {
                        break;
                    }
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        });
    }

    // Optional forwarding from caller's clipboard channel onto the high-priority mux queue.
    if let Some(clip_rx) = clipboard_rx {
        let mux_clip = mux.clone();
        let done_clip = Arc::clone(&session_done);
        let cancel_clip = Arc::clone(&cancel);
        let ev_clip = Arc::clone(&on_event);
        std::thread::spawn(move || {
            while !done_clip.load(Ordering::Relaxed) && !cancel_clip.load(Ordering::Relaxed) {
                match clip_rx.recv_timeout(Duration::from_millis(200)) {
                    Ok(payload) => {
                        if let Ok(wire) = encode_clipboard_frame(&payload) {
                            let is_image = payload.is_image();
                            let bytes = payload.byte_len();
                            if mux_clip
                                .send_hi(MuxFrame {
                                    channel: CH_SYS,
                                    op: OP_CLIPBOARD,
                                    batch_id: 0,
                                    file_id: 0,
                                    param: 0,
                                    body: wire,
                                })
                                .is_err()
                            {
                                break;
                            }
                            ev_clip(DuplexEvent::ClipboardSent { is_image, bytes });
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        });
    }

    // 1. Writer thread: owns tx_stream + TxBackend exclusively.
    let mux_writer = mux.clone();
    let done_writer = Arc::clone(&session_done);
    let cancel_writer = Arc::clone(&cancel);
    let wd_writer = watchdog.clone();
    let peer_reset_writer = peer_reset.clone();
    let writer_handle = std::thread::spawn(move || -> Result<(), String> {
        let mut backend = tx_backend;
        let mut last_ping = Instant::now();
        loop {
            let local_stop = cancel_writer.load(Ordering::Relaxed)
                || peer_reset_writer
                    .as_ref()
                    .map(|p| p.load(Ordering::Relaxed))
                    .unwrap_or(false);
            if local_stop {
                let _ = backend.write_mux_frame(
                    &mut tx_stream,
                    &MuxFrame {
                        channel: CH_SYS,
                        op: OP_CLOSE,
                        batch_id: 0,
                        file_id: 0,
                        param: 0,
                        body: Vec::new(),
                    },
                );
                let _ = tx_stream.flush();
                let _ = tx_stream.shutdown(Shutdown::Both);
                mux_writer.close();
                return Ok(());
            }

            if done_writer.load(Ordering::Acquire) {
                break;
            }
            if let Some(ref wd) = wd_writer {
                if wd.evaluate() == AutoCloseStatus::ExpiredConnectedIdle {
                    cancel_writer.store(true, Ordering::SeqCst);
                    continue;
                }
            }

            if let Some(frame) = mux_writer.pop_next_timeout(Duration::from_millis(120)) {
                if let Err(err) = backend.write_mux_frame(&mut tx_stream, &frame) {
                    mux_writer.close();
                    let _ = tx_stream.shutdown(Shutdown::Both);
                    return Err(err);
                }
                if frame.channel != CH_DATA || mux_writer.inner.0.lock().map(|g| g.data.is_empty()).unwrap_or(true) {
                    let _ = tx_stream.flush();
                }
                if let Some(ref wd) = wd_writer {
                    if frame.op != OP_PING && frame.op != OP_PONG {
                        wd.record_activity();
                    }
                }
                if frame.op == OP_CLOSE {
                    let _ = tx_stream.flush();
                    let _ = tx_stream.shutdown(Shutdown::Both);
                    mux_writer.close();
                    return Ok(());
                }
            } else if mux_writer.is_closed() {
                if cancel_writer.load(Ordering::Acquire)
                    || peer_reset_writer.as_ref().is_some_and(|flag| flag.load(Ordering::Acquire))
                {
                    // Woke because the main loop cancelled. Send CLOSE on the next pass.
                    continue;
                }
                break;
            } else if last_ping.elapsed() >= HEARTBEAT_INTERVAL {
                last_ping = Instant::now();
                let _ = backend.write_mux_frame(
                    &mut tx_stream,
                    &MuxFrame {
                        channel: CH_SYS,
                        op: OP_PING,
                        batch_id: 0,
                        file_id: 0,
                        param: 0,
                        body: Vec::new(),
                    },
                );
                let _ = tx_stream.flush();
            }
        }
        let _ = tx_stream.shutdown(Shutdown::Both);
        Ok(())
    });

    // 2. Reader demultiplexer thread: owns rx_stream + RxBackend exclusively.
    let mux_reader = mux.clone();
    let done_reader = Arc::clone(&session_done);
    let remote_closed_reader = Arc::clone(&remote_closed);
    let cancel_reader = Arc::clone(&cancel);
    let reset_reader = peer_reset.clone();
    let ev_reader = Arc::clone(&on_event);
    let wd_reader = watchdog.clone();
    let reader_handle = std::thread::spawn(move || -> (bool, String) {
        let mut backend = rx_backend;
        let mut rx_stream = stream;
        let mut probe = [0u8; 1];
        loop {
            let reset_now = reset_reader
                .as_ref()
                .map(|r| r.load(Ordering::Relaxed))
                .unwrap_or(false);
            if done_reader.load(Ordering::Relaxed)
                || cancel_reader.load(Ordering::Relaxed)
                || reset_now
            {
                return (true, "Cancelled".to_string());
            }
            // Poll with 600ms peek BEFORE reading a frame so a slow WAN chunk taking >600ms
            // never aborts mid-frame inside `read_exact` and desyncs TCP/AES-GCM framing.
            let _ = rx_stream.set_read_timeout(Some(Duration::from_millis(600)));
            match rx_stream.peek(&mut probe) {
                Ok(0) => {
                    remote_closed_reader.store(true, Ordering::SeqCst);
                    mux_reader.close();
                    return (false, "Peer closed connection (EOF)".to_string());
                }
                Ok(_) => {}
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut =>
                {
                    continue;
                }
                Err(e) => {
                    let reset_now = reset_reader
                        .as_ref()
                        .map(|r| r.load(Ordering::Relaxed))
                        .unwrap_or(false);
                    if done_reader.load(Ordering::Relaxed)
                        || cancel_reader.load(Ordering::Relaxed)
                        || reset_now
                    {
                        mux_reader.close();
                        return (true, "Stopped".to_string());
                    }
                    remote_closed_reader.store(true, Ordering::SeqCst);
                    mux_reader.close();
                    return (false, format!("Duplex peek failed: {e}"));
                }
            }
            let _ = rx_stream.set_read_timeout(Some(Duration::from_secs(30)));
            match backend.read_mux_frame(&mut rx_stream) {
                Ok(frame) => {
                    if let Some(ref wd) = wd_reader {
                        if frame.op != OP_PING && frame.op != OP_PONG {
                            wd.record_activity();
                        }
                    }
                    match (frame.channel, frame.op) {
                        (CH_SYS, OP_PING) => {
                            let _ = mux_reader.send_hi(MuxFrame {
                                channel: CH_SYS,
                                op: OP_PONG,
                                batch_id: 0,
                                file_id: 0,
                                param: 0,
                                body: Vec::new(),
                            });
                        }
                        (CH_SYS, OP_PONG) => {}
                        (CH_SYS, OP_CLIPBOARD) => {
                            if let Ok(Some(payload)) = decode_clipboard_frame(&frame.body) {
                                ev_reader(DuplexEvent::ClipboardReceived { payload });
                            }
                        }
                        (CH_SYS, OP_STAGED_PREVIEW) => {
                            let files = decode_staged_preview(&frame.body);
                            ev_reader(DuplexEvent::PeerStagedFiles { files });
                        }
                        (CH_SYS, OP_CLOSE) => {
                            remote_closed_reader.store(true, Ordering::SeqCst);
                            mux_reader.close();
                            return (true, "Sender closed the session".to_string());
                        }
                        // Outbound-side responses & ACKs (for batches I am sending)
                        (CH_CTRL, OP_BATCH_ACCEPT | OP_BATCH_DECLINE | OP_BATCH_DONE_ACK)
                        | (CH_DATA, OP_SMALL_BATCH_ACK | OP_FILE_VERIFY_ACK) => {
                            let _ = out_reply_tx.send(frame);
                        }
                        // Inbound-side data & offers (for batches Peer is sending to me)
                        _ => {
                            let _ = in_msg_tx.send(frame);
                        }
                    }
                }
                Err(err) => {
                    let reset_now = reset_reader
                        .as_ref()
                        .map(|r| r.load(Ordering::Relaxed))
                        .unwrap_or(false);
                    if done_reader.load(Ordering::Relaxed)
                        || cancel_reader.load(Ordering::Relaxed)
                        || reset_now
                    {
                        mux_reader.close();
                        return (true, "Stopped".to_string());
                    }
                    remote_closed_reader.store(true, Ordering::SeqCst);
                    mux_reader.close();
                    return (false, err);
                }
            }
        }
    });

    // 3. Inbound Receiver Worker Thread: handles batches peer sends to us concurrently.
    let mux_in = mux.clone();
    let done_in = Arc::clone(&session_done);
    let cancel_in = Arc::clone(&cancel);
    let remote_in = Arc::clone(&remote_closed);
    let ev_in = Arc::clone(&on_event);
    let wd_in = watchdog.clone();
    let confirm_in = Arc::clone(&confirm_offer);
    let peer_name_in = peer_hostname.clone();
    let dest_dir_in = dest_dir;
    let inbound_handle = std::thread::spawn(move || {
        run_inbound_receiver_loop(
            in_msg_rx,
            &mux_in,
            &dest_dir_in,
            &peer_name_in,
            sha256_verify,
            resume_scpart,
            &done_in,
            &remote_in,
            &cancel_in,
            wd_in.as_deref(),
            &*confirm_in,
            &*ev_in,
        );
    });

    // 4. Outbound Sender Worker Loop (on current thread): sends batches we queue simultaneously!
    let next_batch_id = AtomicU32::new(1);
    while !session_done.load(Ordering::Relaxed)
        && !cancel.load(Ordering::Relaxed)
        && !remote_closed.load(Ordering::Relaxed)
        && !mux.is_closed()
    {
        match outbound_batch_rx.recv_timeout(Duration::from_millis(120)) {
            Ok(paths) if !paths.is_empty() => {
                let batch_id = next_batch_id.fetch_add(1, Ordering::Relaxed);
                if let Some(ref wd) = watchdog {
                    wd.set_transfer_active(true);
                }
                match send_outbound_duplex_batch(
                    batch_id,
                    &paths,
                    &local_hostname_str,
                    &peer_hostname,
                    sha256_verify,
                    &mux,
                    &out_reply_rx,
                    &cancel,
                    &remote_closed,
                    &*on_event,
                ) {
                    Ok((bytes, first_item, files, elapsed_ms, all_verified)) => {
                        on_event(DuplexEvent::BatchDone {
                            sending: true, files, elapsed_ms, all_verified,
                            bytes,
                            first_item,
                        });
                    }
                    Err(detail) => {
                        let _ = mux.send_data(MuxFrame {
                            channel: CH_CTRL, op: OP_BATCH_ABORT, batch_id,
                            file_id: 0, param: 0, body: Vec::new(),
                        }, &cancel);
                        on_event(DuplexEvent::BatchFailed {
                            sending: true,
                            detail,
                        });
                    }
                }
                if let Some(ref wd) = watchdog {
                    wd.set_transfer_active(false);
                }
            }
            Ok(_) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    session_done.store(true, Ordering::SeqCst);
    mux.close();
    let (clean, reason) = reader_handle
        .join()
        .unwrap_or((false, "Reader thread panicked".to_string()));
    let _ = writer_handle.join();
    let _ = inbound_handle.join();
    on_event(DuplexEvent::Disconnected { clean, reason: reason.clone() });
    if clean {
        Ok(())
    } else {
        Err(reason)
    }
}

#[allow(clippy::too_many_arguments)]
fn send_outbound_duplex_batch(
    batch_id: u32,
    paths: &[PathBuf],
    local_host: &str,
    peer_host: &str,
    sha256_verify: bool,
    mux: &FairMuxSender,
    reply_rx: &mpsc::Receiver<MuxFrame>,
    cancel: &Arc<AtomicBool>,
    remote_closed: &Arc<AtomicBool>,
    on_event: &(dyn Fn(DuplexEvent) + Send + Sync),
) -> Result<(u64, String, u64, u64, bool), String> {
    let started = Instant::now();
    let mut meter = Meter::new(true, batch_id, 0, 0);
    meter.report(DuplexPhase::Preparing, "", 0, 0, 0, on_event);
    mux.send_hi(MuxFrame { channel: CH_CTRL, op: OP_BATCH_PREPARING, batch_id,
        file_id: 0, param: 0, body: Vec::new() })?;
    let (pack_folders, _) = super::transfer_archive::configured();
    let mut archives = Vec::new();
    let mut sources = Vec::with_capacity(paths.len());
    let mut remote_stage = None;
    let mut payload_is_dir = false;
    for (index, path) in paths.iter().enumerate() {
        let endpoint = crate::core::remote::RemoteEndpoint::parse(&path.to_string_lossy());
        let path = if endpoint.is_remote() {
            if remote_stage.is_none() {
                remote_stage = Some(super::remote_sources::RemoteSources::new()?);
            }
            let staging = remote_stage.as_ref().ok_or("Remote staging unavailable")?;
            let name = crate::core::relay::remote_file_name(
                crate::core::relay::remote_endpoint_path(&endpoint).trim_end_matches('/')
            );
            meter.report(DuplexPhase::Preparing, &name, 0, 0, 0, on_event);
            staging.download(&endpoint, index, path.to_string_lossy().ends_with('/'), cancel)?
        } else {
            path.clone()
        };
        let is_directory = path.is_dir();
        payload_is_dir |= is_directory;
        if pack_folders && is_directory {
            let (mut entries, _) = collect_manifest_files(std::slice::from_ref(&path))?;
            let name = path.file_name().and_then(|v| v.to_str()).ok_or("Invalid folder name")?;
            for (entry, source) in &mut entries {
                let relative = source.strip_prefix(&path).map_err(|_| "Invalid folder entry")?;
                entry.relative_path = relative.to_str().ok_or("Invalid folder entry")?.replace('\\', "/");
            }
            meter.report(DuplexPhase::Packing, name, 0, 0, 0, on_event);
            mux.send_hi(MuxFrame { channel: CH_CTRL, op: OP_BATCH_PREPARING, batch_id,
                file_id: 0, param: 1, body: Vec::new() })?;
            let archive = super::transfer_archive::pack(&entries, &std::env::temp_dir(), name,
                super::transfer_archive::Format::Zip,
                &|| cancel.load(Ordering::Acquire) || remote_closed.load(Ordering::Acquire))?;
            sources.push(archive.path.clone());
            archives.push(archive);
        } else {
            sources.push(path);
        }
    }
    let (files_with_paths, total_bytes) = collect_manifest_files(&sources)?;
    meter.snapshot.total_bytes = total_bytes;
    meter.snapshot.files_total = files_with_paths.len();
    if files_with_paths.is_empty() {
        return Err("No files matched for transfer".to_string());
    }
    let first_item = sources
        .first()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();

    // Drain any stale replies from previous aborted batches
    while reply_rx.try_recv().is_ok() {}

    let entries: Vec<ManifestFileEntry> =
        files_with_paths.iter().map(|(e, _)| e.clone()).collect();
    let offer = ManifestOffer {
        session_token: format!("duplex-{batch_id}"),
        sender_hostname: local_host.to_string(),
        sender_ip: String::new(),
        pin: String::new(),
        total_bytes,
        files: entries,
        payload_is_dir,
        transport_mode: "duplex".to_string(),
    };

    on_event(DuplexEvent::BatchStarted {
        sending: true,
        batch_id,
        title: if peer_host.is_empty() {
            first_item.clone()
        } else {
            format!("→ {peer_host}")
        },
        total_bytes,
        resumed_bytes: 0,
        file_count: files_with_paths.len(),
        payload_is_dir,
    });

    let want_dedupe = super::transfer_archive::dedupe_enabled();
    mux.send_hi(MuxFrame {
        channel: CH_CTRL,
        op: OP_BATCH_OFFER,
        batch_id,
        file_id: 0,
        param: CAPABILITIES
            | if sha256_verify { CAP_WANT_HASH } else { 0 }
            | if want_dedupe { CAP_WANT_DEDUPE } else { 0 },
        body: offer.to_json().into_bytes(),
    })?;

    meter.report(DuplexPhase::WaitingForPeer, &first_item, 0, 0, 0, on_event);
    let (accept, caps) = wait_for_reply(reply_rx, batch_id, cancel, remote_closed,
        "manifest acceptance", Duration::from_secs(120 + (offer.files.len() as u64 / 100).min(600)), |f| {
        if f.op == OP_BATCH_ACCEPT {
            let json = String::from_utf8_lossy(&f.body);
            return Some(ManifestAccept::from_json(&json).map(|ack| (ack, f.param)));
        }
        None
    })?;
    if accept.session_token != offer.session_token {
        return Err("Mismatched manifest session token".into());
    }
    let requested_hash = sha256_verify || caps & CAP_WANT_HASH != 0;
    let hash_files = caps & CAP_OPTIONAL_HASH == 0 || requested_hash;
    let dedupe_enabled = want_dedupe && !requested_hash
        && caps & CAP_OPTIONAL_HASH != 0 && caps & CAP_DUP_ACK != 0;
    let mut resume_map: HashMap<u32, u64> = HashMap::new();
    let mut skipped_bytes = 0u64;
    for r in &accept.resume_offsets {
        resume_map.insert(r.file_id, r.offset);
        skipped_bytes = skipped_bytes.saturating_add(r.offset);
    }

    let mut done_bytes = skipped_bytes;
    let mut last_emit = Instant::now() - Duration::from_millis(200);
    let mut dedupe = SessionDedupeTracker::new();
    let mut compressor = NtdllCompressor::new();
    let mut packer = SmallFilePacker::default();
    let mut packed_items: Vec<(ManifestFileEntry, PathBuf)> = Vec::new();
    let mut large_items: Vec<(ManifestFileEntry, PathBuf, u64)> = Vec::new();
    let mut dup_items: Vec<(ManifestFileEntry, DuplicateOfEntry)> = Vec::new();
    let mut read_buf = vec![0u8; DUPLEX_CHUNK_BYTES];
    meter.last_bytes = skipped_bytes;
    meter.last_emit = Instant::now();
    let mut pending_small = Vec::<ManifestFileEntry>::new();

    const PACKED_ACK_WINDOW: usize = DEFAULT_PACKED_ACK_WINDOW;
    const MAX_FILES_PER_BATCH: usize = 2048;
    let mut inflight = VecDeque::with_capacity(PACKED_ACK_WINDOW);
    let send_small_packet = |pkt: SmallFileBatchPacket, pending: &mut Vec<ManifestFileEntry>,
                             inflight: &mut VecDeque<(u64, Vec<ManifestFileEntry>)>| -> Result<(), String> {
        let raw_bytes = pkt.to_wire_bytes();
        let file_count = pkt.file_count as u32;
        mux.send_data(
            MuxFrame {
                channel: CH_DATA,
                op: OP_SMALL_BATCH,
                batch_id,
                file_id: 0,
                param: file_count as u64,
                body: raw_bytes,
            },
            cancel,
        )?;
        inflight.push_back((pkt.batch_id, std::mem::take(pending)));
        Ok(())
    };
    let confirm_small_packet = |(packet_id, pending): (u64, Vec<ManifestFileEntry>),
                                meter: &mut Meter, done: &mut u64| -> Result<(), String> {
        let file_count = pending.len() as u32;
        let ack = wait_for_reply(
            reply_rx,
            batch_id,
            cancel,
            remote_closed,
            "packed file confirmation", Duration::from_secs(90 + (file_count as u64 / 50).min(300)),
            |f| {
                if f.op == OP_SMALL_BATCH_ACK {
                    return Some(BatchAck::from_bytes(&f.body));
                }
                None
            },
        )?;
        if ack.batch_id != packet_id || ack.files_written != file_count {
            return Err(format!("Invalid packed ACK #{} (expected #{} and {} files, got {})",
                ack.batch_id, packet_id, file_count, ack.files_written));
        }
        for entry in pending {
            *done = done.saturating_add(entry.size);
            meter.complete(&entry, *done, false, on_event);
        }
        Ok(())
    };

    let mut stage_tick = Instant::now() - Duration::from_millis(200);
    let mut hashed_files = 0usize;
    for (entry, src_path) in &files_with_paths {
        if cancel.load(Ordering::Relaxed) || remote_closed.load(Ordering::Relaxed) {
            return Err("Transfer cancelled".to_string());
        }
        let off = resume_map
            .get(&entry.file_id)
            .copied()
            .unwrap_or(0)
            .min(entry.size);
        if off == entry.size && entry.size > 0 {
            meter.complete(entry, done_bytes, false, on_event);
            continue;
        }
        // Legacy receivers do not confirm duplicate writes. Send ordinary files
        // to those peers so the final wave never hides unbounded unconfirmed I/O.
        if dedupe_enabled && off == 0 {
            meter.snapshot.phase_files_completed = hashed_files;
            meter.report(DuplexPhase::Hashing, &entry.relative_path, 0, entry.size, done_bytes, on_event);
            if caps & CAP_PHASE_PROGRESS != 0 && stage_tick.elapsed() >= Duration::from_millis(100) {
                mux.send_hi(MuxFrame { channel: CH_CTRL, op: OP_STAGE_PROGRESS, batch_id,
                    file_id: entry.file_id, param: hashed_files as u64, body: vec![1] })?;
                stage_tick = Instant::now();
            }
            let duplicate = dedupe.check_or_register(&entry.relative_path, src_path, entry.size);
            hashed_files += 1;
            if let Ok(Some(dup)) = duplicate {
                // Defer OP_DUP_ENTRY until after both small and large source files are finalized
                // on the receiver so local CopyFileW always finds the source file on disk.
                dup_items.push((entry.clone(), dup));
                continue;
            }
        }
        if !requested_hash && off == 0 && entry.size <= SMALL_FILE_THRESHOLD_BYTES {
            packed_items.push((entry.clone(), src_path.clone()));
        } else {
            large_items.push((entry.clone(), src_path.clone(), off));
        }
    }

    let mut packed_files = 0usize;
    stage_tick = Instant::now() - Duration::from_millis(200);
    // Stream small files via ParallelSmallFileReader (8-12 reader threads) -> SmallFilePacker
    let reader_threads = std::thread::available_parallelism()
        .map(|n| n.get().clamp(4, 12))
        .unwrap_or(8);
    let prefetch_work: Vec<(ManifestFileEntry, PathBuf, u64)> = packed_items
        .into_iter()
        .map(|(entry, src_path)| {
            let sz = entry.size;
            (entry, src_path, sz)
        })
        .collect();
    let reader_pool = ParallelSmallFileReader::spawn(prefetch_work, Arc::clone(&cancel), reader_threads);
    while let Some(fetched) = reader_pool.next_file() {
        let entry = fetched.meta;
        let src_path = fetched.path;
        if cancel.load(Ordering::Relaxed) || remote_closed.load(Ordering::Relaxed) {
            return Err("Transfer cancelled".to_string());
        }
        meter.snapshot.phase_files_completed = packed_files;
        meter.report(DuplexPhase::Packing, &entry.relative_path, 0, entry.size, done_bytes, on_event);
        if caps & CAP_PHASE_PROGRESS != 0 && stage_tick.elapsed() >= Duration::from_millis(100) {
            mux.send_hi(MuxFrame { channel: CH_CTRL, op: OP_STAGE_PROGRESS, batch_id,
                file_id: entry.file_id, param: packed_files as u64, body: vec![2] })?;
            stage_tick = Instant::now();
        }
        packed_files += 1;
        let Ok(data) = fetched.data else {
            // Changed or unreadable mid-batch: stream it on the chunked path instead.
            large_items.push((entry, src_path, 0));
            continue;
        };
        if let Some(pkt) =
            packer.push_file(&entry.relative_path, entry.last_write_time_100ns, &data)?
        {
            send_small_packet(pkt, &mut pending_small, &mut inflight)?;
        }
        pending_small.push(entry);
        // Limit both pending file metadata and worst-case disk latency per ACK.
        if pending_small.len() >= MAX_FILES_PER_BATCH {
            if let Some(pkt) = packer.flush() {
                send_small_packet(pkt, &mut pending_small, &mut inflight)?;
            }
        }
        if inflight.len() >= PACKED_ACK_WINDOW {
            if let Some(packet) = inflight.pop_front() {
                confirm_small_packet(packet, &mut meter, &mut done_bytes)?;
            }
        }
    }
    if let Some(pkt) = packer.flush() {
        send_small_packet(pkt, &mut pending_small, &mut inflight)?;
    }
    while let Some(packet) = inflight.pop_front() {
        confirm_small_packet(packet, &mut meter, &mut done_bytes)?;
    }

    // Stream large / resumed files in interleaved 128 KiB chunks on the same single stream.
    // Use shared OS mmap (`OutgoingFileReader`) for >= 4 MiB files, falling back transparently
    // to `open_shared_read_resilient` (including VSS shadow-copy fallback for locked files).
    for (entry, src_path, start_offset) in large_items {
        let mut f: Box<dyn Read> =
            match crate::net_transfer::mmap_cache::OutgoingFileReader::open(&src_path, entry.size) {
                Ok(reader) => Box::new(reader),
                Err(_) => Box::new(open_shared_read_resilient(&src_path)?),
            };
        let mut hasher = hash_files.then(CngSha256::new).transpose()?;
        let mut rem_prefix = start_offset;
        while rem_prefix > 0 {
            let n = rem_prefix.min(read_buf.len() as u64) as usize;
            f.read_exact(&mut read_buf[..n])
                .map_err(|e| format!("Read resume prefix failed: {e}"))?;
            if let Some(hasher) = &mut hasher { hasher.update(&read_buf[..n])?; }
            rem_prefix -= n as u64;
        }
        mux.send_data(
            MuxFrame {
                channel: CH_DATA,
                op: OP_FILE_SEEK,
                batch_id,
                file_id: entry.file_id,
                param: start_offset,
                body: Vec::new(),
            },
            cancel,
        )?;

        let mut remaining = entry.size.saturating_sub(start_offset);
        let skip_comp = should_skip_extension(&src_path);
        while remaining > 0 {
            let n = remaining.min(DUPLEX_CHUNK_BYTES as u64) as usize;
            f.read_exact(&mut read_buf[..n])
                .map_err(|e| format!("Read file chunk failed: {e}"))?;
            if let Some(hasher) = &mut hasher { hasher.update(&read_buf[..n])?; }

            let (comp_flag, comp_owned): (CompressionFlag, Option<Vec<u8>>) = if skip_comp {
                (CompressionFlag::Raw, None)
            } else {
                let (flag, data) = compressor.compress_smart(&read_buf[..n], DEFAULT_MIN_SAVINGS_PCT);
                if flag == CompressionFlag::Raw {
                    (CompressionFlag::Raw, None)
                } else {
                    (flag, Some(data))
                }
            };
            let payload_slice: &[u8] = comp_owned.as_deref().unwrap_or(&read_buf[..n]);
            let mut body = Vec::with_capacity(5 + payload_slice.len());
            body.push(comp_flag as u8);
            body.extend_from_slice(&(n as u32).to_le_bytes());
            body.extend_from_slice(payload_slice);

            mux.send_data(
                MuxFrame {
                    channel: CH_DATA,
                    op: OP_FILE_CHUNK,
                    batch_id,
                    file_id: entry.file_id,
                    param: n as u64,
                    body,
                },
                cancel,
            )?;

            remaining -= n as u64;
            done_bytes = done_bytes.saturating_add(n as u64);
            if remaining == 0 || last_emit.elapsed() >= Duration::from_millis(90) {
                last_emit = Instant::now();
                meter.report(DuplexPhase::Transferring, &entry.relative_path, entry.size - remaining,
                    entry.size, done_bytes, on_event);
            }
        }

        let digest = hasher.map(|hasher| hasher.finalize().map(|bytes| bytes.to_vec())).transpose()?.unwrap_or_default();
        mux.send_data(
            MuxFrame {
                channel: CH_DATA,
                op: OP_FILE_END,
                batch_id,
                file_id: entry.file_id,
                param: entry.size,
                body: digest,
            },
            cancel,
        )?;
        if hash_files && (last_emit.elapsed() >= Duration::from_millis(90) || entry.size >= 4 * 1024 * 1024) {
            meter.report(DuplexPhase::Verifying, &entry.relative_path, entry.size, entry.size, done_bytes, on_event);
        }
        // The peer always acknowledges publication even when hashing is off.
        wait_for_file_ack(reply_rx, batch_id, &entry, cancel, remote_closed)?;
        meter.complete(&entry, done_bytes, hash_files, on_event);
    }

    // At most a window of uncommitted local copies can accumulate. Each ACK
    // advances the timeout independently even for tens of thousands of clones.
    for window in dup_items.chunks(DUP_ACK_WINDOW) {
        for (entry, dup) in window {
            mux.send_data(MuxFrame {
                channel: CH_DATA, op: OP_DUP_ENTRY, batch_id, file_id: entry.file_id,
                param: entry.last_write_time_100ns,
                body: format!("{}|{}", dup.target_rel_path, dup.source_rel_path).into_bytes(),
            }, cancel)?;
        }
        for (entry, _) in window {
            wait_for_file_ack(reply_rx, batch_id, entry, cancel, remote_closed)?;
            done_bytes = done_bytes.saturating_add(entry.size);
            meter.complete(entry, done_bytes, false, on_event);
        }
    }
    if done_bytes != total_bytes || meter.snapshot.files_completed != meter.snapshot.files_total {
        return Err("Duplex acknowledgements did not cover the manifest".into());
    }
    meter.report(DuplexPhase::Finalizing, &first_item, 0, 0, done_bytes, on_event);
    mux.send_data(
        MuxFrame {
            channel: CH_CTRL,
            op: OP_WAVE_DONE,
            batch_id,
            file_id: 0,
            param: total_bytes,
            body: Vec::new(),
        },
        cancel,
    )?;

    wait_for_reply(
        reply_rx,
        batch_id,
        cancel,
        remote_closed,
        "final batch acknowledgement", Duration::from_secs(90 + (total_bytes / (8 * 1024 * 1024)).min(900)),
        |f| if f.op == OP_BATCH_DONE_ACK { Some(Ok(())) } else { None },
    )?;

    meter.report(DuplexPhase::Completed, &first_item, 0, 0, total_bytes, on_event);
    Ok((total_bytes, first_item, meter.snapshot.files_completed as u64,
        started.elapsed().as_millis().max(1) as u64, meter.all_verified))
}

fn wait_for_file_ack(
    replies: &mpsc::Receiver<MuxFrame>, batch_id: u32, entry: &ManifestFileEntry,
    cancel: &AtomicBool, remote_closed: &AtomicBool,
) -> Result<(), String> {
    let timeout = Duration::from_secs(90 + (entry.size / (1024 * 1024)).min(900));
    wait_for_reply(replies, batch_id, cancel, remote_closed, "file commit", timeout, |f| {
        if f.op != OP_FILE_VERIFY_ACK { return None; }
        Some(if f.file_id != entry.file_id || f.body != [1] {
            Err(format!("Receiver failed to confirm {}", entry.relative_path))
        } else {
            Ok(())
        })
    })
}

fn wait_for_reply<T, F>(
    reply_rx: &mpsc::Receiver<MuxFrame>,
    expected_batch: u32,
    cancel: &AtomicBool,
    remote_closed: &AtomicBool,
    phase: &str,
    timeout: Duration,
    mut match_fn: F,
) -> Result<T, String>
where
    F: FnMut(MuxFrame) -> Option<Result<T, String>>,
{
    let deadline = Instant::now() + timeout;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("Transfer cancelled".to_string());
        }
        if Instant::now() >= deadline {
            return Err(format!("Timed out waiting for {phase} (batch {expected_batch}, {}s)", timeout.as_secs()));
        }
        match reply_rx.recv_timeout(Duration::from_millis(120)) {
            Ok(f) => {
                if f.batch_id != expected_batch {
                    continue;
                }
                if f.op == OP_BATCH_DECLINE {
                    let reason = String::from_utf8_lossy(&f.body);
                    return Err(if reason.is_empty() { "Peer declined transfer".into() } else { reason.into_owned() });
                }
                if let Some(res) = match_fn(f) {
                    return res;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // CLOSE and EOF can follow a final ACK immediately. Read the already
                // queued reply before classifying the connection as disconnected.
                if remote_closed.load(Ordering::Acquire) {
                    return Err("Peer disconnected before confirming the transfer".into());
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err("Duplex reply channel closed".to_string());
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_inbound_receiver_loop(
    in_rx: mpsc::Receiver<MuxFrame>,
    mux: &FairMuxSender,
    dest_dir: &Path,
    peer_name: &str,
    sha256_verify: bool,
    resume_scpart: bool,
    done: &AtomicBool,
    remote_closed: &AtomicBool,
    cancel: &AtomicBool,
    watchdog: Option<&AutoCloseWatchdog>,
    confirm_offer: &(dyn Fn(&ManifestOffer) -> DuplexOfferDecision + Send + Sync),
    on_event: &(dyn Fn(DuplexEvent) + Send + Sync),
) {
    struct ActiveInBatch {
        offer: ManifestOffer,
        file_map: HashMap<u32, (ManifestFileEntry, PathBuf, PathBuf)>,
        started: Instant,
        bytes_done: u64,
        last_emit: Instant,
        first_item: String,
        current_file_id: Option<u32>,
        current_writer: Option<File>,
        current_hasher: Option<CngSha256>,
        hash_files: bool,
        extract_paths: Vec<PathBuf>,
        write_failed: bool,
        current_written: u64,
        pending: HashMap<String, u32>,
        ready: HashMap<String, u64>,
        caps: u64,
        meter: Meter,
    }

    let dir_cache = DirCache::new();
    let sf_receiver =
        SmallFileBatchReceiver::new(dest_dir.to_path_buf(), DEFAULT_RECEIVER_WRITER_THREADS);
    let mut batches: HashMap<u32, ActiveInBatch> = HashMap::new();
    let mut preparing = None;

    while !done.load(Ordering::Relaxed)
        && !cancel.load(Ordering::Relaxed)
        && !remote_closed.load(Ordering::Relaxed)
    {
        let frame = match in_rx.recv_timeout(Duration::from_millis(120)) {
            Ok(f) => f,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };

        let reject = |detail: String| {
            let _ = mux.send_hi(MuxFrame {
                channel: CH_CTRL, op: OP_BATCH_DECLINE, batch_id: frame.batch_id,
                file_id: 0, param: 0, body: detail.as_bytes().to_vec(),
            });
            on_event(DuplexEvent::BatchFailed { sending: false, detail });
            if let Some(wd) = watchdog { wd.set_transfer_active(false); }
        };
        match (frame.channel, frame.op) {
            (CH_CTRL, OP_BATCH_ABORT) => {
                let was_preparing = preparing == Some(frame.batch_id);
                if was_preparing { preparing = None; }
                if batches.remove(&frame.batch_id).is_some() || was_preparing {
                    on_event(DuplexEvent::BatchFailed {
                        sending: false, detail: "Sender aborted the batch".into(),
                    });
                    if let Some(wd) = watchdog { wd.set_transfer_active(false); }
                }
            }
            (CH_CTRL, OP_BATCH_PREPARING) => {
                if batches.is_empty() && (preparing.is_none() || preparing == Some(frame.batch_id)) {
                    preparing = Some(frame.batch_id);
                    let phase = if frame.param == 1 { DuplexPhase::Packing } else { DuplexPhase::Preparing };
                    Meter::new(false, frame.batch_id, 0, 0).report(phase, "", 0, 0, 0, on_event);
                }
            }
            (CH_CTRL, OP_BATCH_OFFER) => {
                preparing = None;
                let json = String::from_utf8_lossy(&frame.body);
                let Ok(offer) = ManifestOffer::from_json(&json) else {
                    reject("Invalid duplex manifest".into());
                    continue;
                };
                if let DuplexOfferDecision::Decline(reason) = confirm_offer(&offer) {
                    let _ = mux.send_hi(MuxFrame {
                        channel: CH_CTRL,
                        op: OP_BATCH_DECLINE,
                        batch_id: frame.batch_id,
                        file_id: 0,
                        param: 0,
                        body: reason.into_bytes(),
                    });
                    continue;
                }
                if let Some(wd) = watchdog {
                    wd.set_transfer_active(true);
                }
                let _ = std::fs::create_dir_all(dest_dir);
                let mut file_map = HashMap::with_capacity(offer.files.len());
                let mut resume_offsets = Vec::with_capacity(offer.files.len());
                let mut pending = HashMap::new();
                let mut ready = HashMap::new();
                let caps = frame.param & CAPABILITIES;
                let hash_files = caps & CAP_OPTIONAL_HASH == 0 || sha256_verify || frame.param & CAP_WANT_HASH != 0;
                let mut meter = Meter::new(false, frame.batch_id, offer.total_bytes, offer.files.len());
                let mut projected_paths = std::collections::HashSet::new();
                let mut resumed_bytes = 0u64;
                for f in &offer.files {
                    let Ok(target) = resolve_safe_destination_path(dest_dir, &f.relative_path) else {
                        continue;
                    };
                    let part_path = PathBuf::from(format!("{}.scpart", target.display()));
                    let key = f.relative_path.replace('\\', "/");
                    if !projected_paths.insert(key.to_uppercase()) { break; }
                    let off = if !hash_files && frame.param & CAP_WANT_DEDUPE == 0
                        && f.size > 0 && check_file_unchanged_fast(&target, f.size, f.last_write_time_100ns) {
                        ready.insert(key, f.size);
                        f.size
                    } else {
                        pending.insert(key, f.file_id);
                        // A full-sized .scpart may be an interrupted preallocation,
                        // and must never count as a published file.
                        if resume_scpart {
                            std::fs::metadata(&part_path).ok().map(|m| m.len())
                                .filter(|&len| len < f.size).unwrap_or(0)
                        } else { 0 }
                    };
                    resumed_bytes = resumed_bytes.saturating_add(off);
                    resume_offsets.push(ResumeOffset {
                        file_id: f.file_id,
                        offset: off,
                    });
                    file_map.insert(f.file_id, (f.clone(), target, part_path));
                }
                if file_map.len() != offer.files.len() ||
                    offer.files.iter().try_fold(0u64, |n,f| n.checked_add(f.size)) != Some(offer.total_bytes)
                {
                    reject("Duplicate, unsafe or inconsistent manifest entry".into());
                    continue;
                }
                let first_item = offer
                    .files
                    .first()
                    .map(|f| f.relative_path.clone())
                    .unwrap_or_default();
                let accept = ManifestAccept {
                    session_token: offer.session_token.clone(),
                    worker_streams: 1,
                    resume_offsets,
                };
                on_event(DuplexEvent::BatchStarted {
                    sending: false,
                    batch_id: frame.batch_id,
                    title: if !offer.sender_hostname.is_empty() {
                        offer.sender_hostname.clone()
                    } else {
                        peer_name.to_string()
                    },
                    total_bytes: offer.total_bytes,
                    resumed_bytes,
                    file_count: offer.files.len(),
                    payload_is_dir: offer.payload_is_dir,
                });
                let _ = mux.send_hi(MuxFrame {
                    channel: CH_CTRL,
                    op: OP_BATCH_ACCEPT,
                    batch_id: frame.batch_id,
                    file_id: 0,
                    param: caps | if sha256_verify { CAP_WANT_HASH } else { 0 },
                    body: accept.to_json().into_bytes(),
                });
                meter.last_bytes = resumed_bytes;
                for f in &offer.files {
                    if ready.contains_key(&f.relative_path.replace('\\', "/")) {
                        meter.complete(f, resumed_bytes, false, on_event);
                    }
                }
                let extract_paths = if super::transfer_archive::configured().1 {
                    offer.files.iter().filter_map(|entry| {
                        let (_, path, _) = file_map.get(&entry.file_id)?;
                        (pending.contains_key(&entry.relative_path.replace('\\', "/"))
                            && super::transfer_archive::is_archive(path)).then(|| path.clone())
                    }).collect()
                } else { Vec::new() };
                batches.insert(
                    frame.batch_id,
                    ActiveInBatch {
                        offer,
                        file_map,
                        started: Instant::now(),
                        bytes_done: resumed_bytes,
                        last_emit: Instant::now() - Duration::from_millis(200),
                        first_item,
                        current_file_id: None,
                        current_writer: None,
                        current_hasher: None,
                        hash_files,
                        extract_paths,
                        write_failed: false,
                        pending, ready, caps, meter, current_written: 0,
                    },
                );
            }
            (CH_DATA, OP_SMALL_BATCH) => {
                let Some(batch) = batches.get_mut(&frame.batch_id) else {
                    continue;
                };
                let result = SmallFileBatchPacket::from_wire_bytes(&frame.body).and_then(|pkt| {
                    let (data, slices) = super::small_file_batch::unpack_small_file_batch(&pkt)?;
                    let mut ids = Vec::with_capacity(slices.len());
                    for part in &slices {
                        let id = batch.pending.remove(&part.rel_path)
                            .ok_or("Duplicate or unlisted packed entry")?;
                        if batch.file_map[&id].0.size != part.byte_range.len() as u64 {
                            return Err("Packed file size differs from manifest".into());
                        }
                        ids.push(id);
                    }
                    let ack = sf_receiver.write_unpacked(&pkt, data, &slices)?;
                    Ok((ack, ids))
                });
                let (ack, ids) = match result {
                    Ok(pair) => pair,
                    Err(detail) => {
                        // Legacy senders expect a short write indication.
                        let _ = mux.send_hi(MuxFrame {
                            channel: CH_DATA, op: OP_SMALL_BATCH_ACK, batch_id: frame.batch_id,
                            file_id: 0, param: 0,
                            body: BatchAck { batch_id: 0, files_written: 0 }.to_bytes().to_vec(),
                        });
                        batches.remove(&frame.batch_id);
                        reject(detail);
                        continue;
                    }
                };
                let _ = mux.send_hi(MuxFrame {
                    channel: CH_DATA, op: OP_SMALL_BATCH_ACK, batch_id: frame.batch_id,
                    file_id: 0, param: 0, body: ack.to_bytes().to_vec(),
                });
                for id in ids {
                    let entry = &batch.file_map[&id].0;
                    batch.bytes_done += entry.size;
                    batch.ready.insert(entry.relative_path.replace('\\', "/"), entry.size);
                    batch.meter.complete(entry, batch.bytes_done, false, on_event);
                }
            }
            (CH_CTRL, OP_STAGE_PROGRESS) => {
                let Some(batch) = batches.get_mut(&frame.batch_id) else { continue };
                if batch.caps & CAP_PHASE_PROGRESS == 0 || batch.current_file_id.is_some() { continue; }
                let phase = match frame.body.as_slice() {
                    [1] => DuplexPhase::Hashing,
                    [2] => DuplexPhase::Packing,
                    _ => continue,
                };
                if let Some((entry, _, _)) = batch.file_map.get(&frame.file_id) {
                    batch.meter.snapshot.phase_files_completed =
                        frame.param.min(batch.offer.files.len() as u64) as usize;
                    batch.meter.report(phase, &entry.relative_path, 0, entry.size, batch.bytes_done, on_event);
                }
            }
            (CH_DATA, OP_DUP_ENTRY) => {
                let Some(batch) = batches.get_mut(&frame.batch_id) else { continue; };
                let result = (|| -> Result<ManifestFileEntry, String> {
                    let text = std::str::from_utf8(&frame.body).map_err(|_| "Invalid duplicate path")?;
                    let (new_rel, src_rel) = text.split_once('|').ok_or("Missing duplicate path")?;
                    let target = new_rel.replace('\\', "/");
                    let source = src_rel.replace('\\', "/");
                    if batch.pending.remove(&target) != Some(frame.file_id) {
                        return Err("Duplicate target differs from manifest".into());
                    }
                    let entry = &batch.file_map[&frame.file_id].0;
                    if batch.ready.get(&source) != Some(&entry.size) {
                        return Err("Duplicate source has not completed".into());
                    }
                    apply_duplicate_local_clone(dest_dir, &DuplicateOfEntry {
                        target_rel_path: target.clone(), source_rel_path: source, size: entry.size,
                    }, &dir_cache)?;
                    batch.ready.insert(target, entry.size);
                    Ok(entry.clone())
                })();
                if batch.caps & CAP_DUP_ACK != 0 {
                    let _ = mux.send_hi(MuxFrame {
                        channel: CH_DATA, op: OP_FILE_VERIFY_ACK, batch_id: frame.batch_id,
                        file_id: frame.file_id, param: 0, body: vec![u8::from(result.is_ok())],
                    });
                }
                match result {
                    Ok(entry) => {
                        batch.bytes_done += entry.size;
                        batch.meter.complete(&entry, batch.bytes_done, false, on_event);
                    }
                    Err(detail) => {
                        batches.remove(&frame.batch_id);
                        reject(detail);
                    }
                }
            }
            (CH_DATA, OP_FILE_SEEK) => {
                let Some(batch) = batches.get_mut(&frame.batch_id) else {
                    continue;
                };
                let Some((entry, _final_p, scpart)) = batch.file_map.get(&frame.file_id).cloned() else {
                    continue;
                };
                if let Some(parent) = scpart.parent() {
                    let _ = dir_cache.ensure_dir(parent);
                }
                let start_off = frame.param.min(entry.size);
                if batch.current_file_id.is_some()
                    || batch.pending.remove(&entry.relative_path.replace('\\', "/")) != Some(entry.file_id)
                    || frame.param != start_off
                {
                    batches.remove(&frame.batch_id);
                    reject("Unexpected file start".into());
                    continue;
                }
                batch.current_written = start_off;
                batch.write_failed = false;
                if let Ok(mut file) = OpenOptions::new()
                    .create(true)
                    .read(true)
                    .write(true)
                    .truncate(start_off == 0)
                    .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0)
                    .open(&scpart)
                {
                    // Keep EOF equal to received bytes so an interrupted .scpart
                    // provides a truthful resume offset.
                    let mut hasher = if batch.hash_files { CngSha256::new().ok() } else { None };
                    if start_off > 0 {
                        if let Some(ref mut h) = hasher {
                            let mut rem = start_off;
                            let mut tmp = [0u8; 65_536];
                            let _ = file.seek(SeekFrom::Start(0));
                            while rem > 0 {
                                let n = rem.min(tmp.len() as u64) as usize;
                                if file.read_exact(&mut tmp[..n]).is_err() {
                                    batch.write_failed = true;
                                    break;
                                }
                                let _ = h.update(&tmp[..n]);
                                rem -= n as u64;
                            }
                        }
                        if file.seek(SeekFrom::Start(start_off)).is_err() {
                            batch.write_failed = true;
                        }
                    }
                    batch.current_file_id = Some(entry.file_id);
                    batch.current_writer = Some(file);
                    batch.current_hasher = hasher;
                } else {
                    batch.current_file_id = Some(entry.file_id);
                    batch.current_writer = None;
                    batch.current_hasher = None;
                    batch.write_failed = true;
                }
            }
            (CH_DATA, OP_FILE_CHUNK) => {
                let Some(batch) = batches.get_mut(&frame.batch_id) else {
                    continue;
                };
                if batch.current_file_id != Some(frame.file_id) || frame.body.len() < 5 {
                    continue;
                }
                let flag = CompressionFlag::from_u8(frame.body[0]).unwrap_or(CompressionFlag::Raw);
                let orig_len = u32::from_le_bytes([
                    frame.body[1],
                    frame.body[2],
                    frame.body[3],
                    frame.body[4],
                ]) as usize;
                if orig_len > MAX_DATA_CHUNK_LEN || orig_len as u64 != frame.param
                    || batch.current_written.saturating_add(frame.param) > batch.file_map[&frame.file_id].0.size {
                    batch.write_failed = true;
                    continue;
                }
                let data_slice = &frame.body[5..];
                let decoded: Vec<u8>;
                let write_slice: &[u8] = if flag == CompressionFlag::Raw {
                    data_slice
                } else if let Ok(v) = decompress_buffer(flag, data_slice, orig_len) {
                    decoded = v;
                    &decoded
                } else {
                    batch.write_failed = true;
                    continue;
                };
                if write_slice.len() != orig_len || batch.write_failed { batch.write_failed = true; continue; }
                if let Some(ref mut w) = batch.current_writer {
                    if w.write_all(write_slice).is_err() {
                        batch.write_failed = true;
                    }
                } else {
                    batch.write_failed = true;
                }
                if let Some(ref mut h) = batch.current_hasher {
                    if h.update(write_slice).is_err() { batch.write_failed = true; }
                }
                if batch.write_failed { continue; }
                batch.current_written += write_slice.len() as u64;
                batch.bytes_done = batch.bytes_done.saturating_add(write_slice.len() as u64);
                if batch.last_emit.elapsed() >= Duration::from_millis(40)
                    || batch.bytes_done >= batch.offer.total_bytes
                {
                    batch.last_emit = Instant::now();
                    let name = batch
                        .file_map
                        .get(&frame.file_id)
                        .map(|(e, _, _)| e.relative_path.clone())
                        .unwrap_or_default();
                    batch.meter.report(DuplexPhase::Transferring, &name, batch.current_written,
                        batch.file_map[&frame.file_id].0.size, batch.bytes_done, on_event);
                }
            }
            (CH_DATA, OP_FILE_END) => {
                let Some(batch) = batches.get_mut(&frame.batch_id) else {
                    continue;
                };
                if let Some(mut w) = batch.current_writer.take() {
                    if w.flush().is_err() {
                        batch.write_failed = true;
                    }
                }
                let local_sha = batch.current_hasher.take().and_then(|h| h.finalize().ok());
                let verified = local_sha.as_ref().is_some_and(|hash| hash.as_slice() == frame.body.as_slice());
                let mut ok = !batch.write_failed && (!batch.hash_files || verified)
                    && batch.current_file_id.take() == Some(frame.file_id);
                if let Some((entry, final_p, scpart)) = batch.file_map.get(&frame.file_id) {
                    ok = ok && batch.current_written == entry.size && frame.param == entry.size
                        && finalize_scpart_file_with_backoff(scpart, final_p, entry.last_write_time_100ns).is_ok();
                } else { ok = false; }
                let _ = mux.send_hi(MuxFrame {
                    channel: CH_DATA, op: OP_FILE_VERIFY_ACK, batch_id: frame.batch_id,
                    file_id: frame.file_id, param: u64::from(verified), body: vec![u8::from(ok)],
                });
                if !ok {
                    batches.remove(&frame.batch_id);
                    reject("File commit or verification failed".into());
                    continue;
                }
                let entry = &batch.file_map[&frame.file_id].0;
                batch.ready.insert(entry.relative_path.replace('\\', "/"), entry.size);
                batch.meter.complete(entry, batch.bytes_done, verified, on_event);
            }
            (CH_CTRL, OP_WAVE_DONE) => {
                if let Some(mut batch) = batches.remove(&frame.batch_id) {
                    let bytes = batch.offer.total_bytes;
                    if !batch.pending.is_empty() || batch.write_failed || batch.current_file_id.is_some()
                        || batch.bytes_done != bytes || batch.ready.len() != batch.offer.files.len()
                    {
                        reject("Incomplete batch at final acknowledgement".into());
                        continue;
                    }
                    let mut extraction_error = None;
                    for path in &batch.extract_paths {
                        batch.meter.report(DuplexPhase::Extracting, &path.to_string_lossy(), 0, 0, bytes, on_event);
                        if let Err(reason) = super::transfer_archive::extract_sibling(path,
                            &|| cancel.load(Ordering::Acquire) || remote_closed.load(Ordering::Acquire)) {
                            extraction_error = Some(format!("{}: {reason}", path.display()));
                            break;
                        }
                    }
                    if let Some(reason) = extraction_error {
                        reject(reason);
                        continue;
                    }
                    if mux.send_hi(MuxFrame {
                        channel: CH_CTRL, op: OP_BATCH_DONE_ACK, batch_id: frame.batch_id,
                        file_id: 0, param: 0, body: Vec::new(),
                    }).is_err() { break; }
                    batch.meter.report(DuplexPhase::Completed, &batch.first_item, 0, 0, bytes, on_event);
                    on_event(DuplexEvent::BatchDone {
                        sending: false, bytes, first_item: batch.first_item,
                        elapsed_ms: batch.started.elapsed().as_millis().max(1) as u64,
                        files: batch.ready.len() as u64,
                        all_verified: batch.meter.all_verified,
                    });
                }
                if let Some(wd) = watchdog { wd.set_transfer_active(false); }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net_transfer::wan_crypto::{
        derive_session_keys, generate_session_secret, EncryptedFrameCodec, FrameDirection,
    };
    use std::net::{Ipv4Addr, TcpListener};

    #[test]
    fn final_reply_can_arrive_before_peer_closes() {
        let (tx, rx) = mpsc::channel();
        tx.send(MuxFrame {
            channel: CH_CTRL, op: OP_BATCH_DONE_ACK, batch_id: 9,
            file_id: 0, param: 0, body: Vec::new(),
        }).unwrap();
        drop(tx);
        assert!(wait_for_reply(&rx, 9, &AtomicBool::new(false), &AtomicBool::new(true),
            "final confirmation", Duration::from_secs(1),
            |frame| (frame.op == OP_BATCH_DONE_ACK).then_some(Ok(()))
        ).is_ok());
    }

    #[test]
    fn simultaneous_bidirectional_transfers_and_clipboard_over_single_encrypted_wan_socket() {
        exercise_bidirectional_duplex(false);
        exercise_bidirectional_duplex(true);
    }

    fn exercise_bidirectional_duplex(verify: bool) {
        let dir_a = std::env::temp_dir().join(format!("sc_duplex_a_{}", std::process::id()));
        let dir_b = std::env::temp_dir().join(format!("sc_duplex_b_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir_a);
        let _ = std::fs::remove_dir_all(&dir_b);
        std::fs::create_dir_all(dir_a.join("src")).unwrap();
        std::fs::create_dir_all(dir_a.join("recv")).unwrap();
        std::fs::create_dir_all(dir_b.join("src")).unwrap();
        std::fs::create_dir_all(dir_b.join("recv")).unwrap();

        let big_a = vec![0xA5u8; 320 * 1024];
        let small_a = b"hello from A".to_vec();
        let big_b = vec![0x5Au8; 320 * 1024];
        let small_b = b"hello from B".to_vec();
        std::fs::write(dir_a.join("src").join("a_big.bin"), &big_a).unwrap();
        std::fs::write(dir_a.join("src").join("a_small.txt"), &small_a).unwrap();
        std::fs::write(dir_b.join("src").join("b_big.bin"), &big_b).unwrap();
        std::fs::write(dir_b.join("src").join("b_small.txt"), &small_b).unwrap();

        // In packed mode, exceed the four-packet acknowledgement window.
        let extra = if verify { small_a.clone() } else { vec![0x5B; 120 * 1024] };
        let duplicates: Vec<_> = (0..52).map(|n| {
            let path = dir_a.join("src").join(format!("duplicate-{n}.txt"));
            std::fs::write(&path, &extra).unwrap();
            path
        }).collect();
        let secret = generate_session_secret().unwrap();
        let keys_a = derive_session_keys(&secret, 9001).unwrap();
        let keys_b = derive_session_keys(&secret, 9001).unwrap();

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();

        let (batch_a_tx, batch_a_rx) = mpsc::channel();
        let (batch_b_tx, batch_b_rx) = mpsc::channel();
        let (clip_a_tx, clip_a_rx) = mpsc::channel();
        let (clip_b_tx, clip_b_rx) = mpsc::channel();
        let cancel_a = Arc::new(AtomicBool::new(false));
        let cancel_b = Arc::new(AtomicBool::new(false));

        let a_done = Arc::new(AtomicBool::new(false));
        let b_done = Arc::new(AtomicBool::new(false));
        let a_clip_got = Arc::new(Mutex::new(Vec::<ClipboardPayload>::new()));
        let b_clip_got = Arc::new(Mutex::new(Vec::<ClipboardPayload>::new()));

        let a_recv_dir = dir_a.join("recv");
        let a_done_ev = Arc::clone(&a_done);
        let a_clip_ev = Arc::clone(&a_clip_got);
        let cancel_a_run = Arc::clone(&cancel_a);

        let t_a = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let (writer, reader) =
                EncryptedFrameCodec::new_split(&keys_a.enc_key, FrameDirection::HostToPeer)
                    .unwrap();
            let in_done = Arc::new(AtomicBool::new(false));
            let out_done = Arc::new(AtomicBool::new(false));
            let in_d = Arc::clone(&in_done);
            let out_d = Arc::clone(&out_done);
            run_duplex_session(
                stream,
                DuplexTransport::Encrypted { writer, reader },
                "PC-A".to_string(),
                "PC-B".to_string(),
                a_recv_dir,
                verify,
                true,
                batch_a_rx,
                Some(clip_a_rx),
                cancel_a_run,
                None,
                None,
                Arc::new(|_| DuplexOfferDecision::Accept),
                Arc::new(move |ev| match ev {
                    DuplexEvent::BatchDone { sending, .. } => {
                        if sending {
                            out_d.store(true, Ordering::SeqCst);
                        } else {
                            in_d.store(true, Ordering::SeqCst);
                        }
                        if out_d.load(Ordering::SeqCst) && in_d.load(Ordering::SeqCst) {
                            a_done_ev.store(true, Ordering::SeqCst);
                        }
                    }
                    DuplexEvent::ClipboardReceived { payload } => {
                        a_clip_ev.lock().unwrap().push(payload);
                    }
                    _ => {}
                }),
            )
        });

        let b_recv_dir = dir_b.join("recv");
        let b_done_ev = Arc::clone(&b_done);
        let b_clip_ev = Arc::clone(&b_clip_got);
        let cancel_b_run = Arc::clone(&cancel_b);
        let t_b = std::thread::spawn(move || {
            let stream = TcpStream::connect(addr).unwrap();
            let (writer, reader) =
                EncryptedFrameCodec::new_split(&keys_b.enc_key, FrameDirection::PeerToHost)
                    .unwrap();
            let in_done = Arc::new(AtomicBool::new(false));
            let out_done = Arc::new(AtomicBool::new(false));
            let in_d = Arc::clone(&in_done);
            let out_d = Arc::clone(&out_done);
            run_duplex_session(
                stream,
                DuplexTransport::Encrypted { writer, reader },
                "PC-B".to_string(),
                "PC-A".to_string(),
                b_recv_dir,
                false, // The other peer requests SHA-256 for both directions.
                true,
                batch_b_rx,
                Some(clip_b_rx),
                cancel_b_run,
                None,
                None,
                Arc::new(|_| DuplexOfferDecision::Accept),
                Arc::new(move |ev| match ev {
                    DuplexEvent::BatchDone { sending, .. } => {
                        if sending {
                            out_d.store(true, Ordering::SeqCst);
                        } else {
                            in_d.store(true, Ordering::SeqCst);
                        }
                        if out_d.load(Ordering::SeqCst) && in_d.load(Ordering::SeqCst) {
                            b_done_ev.store(true, Ordering::SeqCst);
                        }
                    }
                    DuplexEvent::ClipboardReceived { payload } => {
                        b_clip_ev.lock().unwrap().push(payload);
                    }
                    _ => {}
                }),
            )
        });

        // Fire BOTH directions AND bidirectional clipboard at the exact same moment!
        batch_a_tx
            .send([dir_a.join("src").join("a_big.bin"), dir_a.join("src").join("a_small.txt")]
                .into_iter().chain(duplicates.iter().cloned()).collect())
            .unwrap();
        batch_b_tx
            .send(vec![
                dir_b.join("src").join("b_big.bin"),
                dir_b.join("src").join("b_small.txt"),
            ])
            .unwrap();
        clip_a_tx
            .send(ClipboardPayload::Text("clip-from-A".to_string()))
            .unwrap();
        clip_b_tx
            .send(ClipboardPayload::Text("clip-from-B".to_string()))
            .unwrap();

        // Wait until BOTH peers finish sending, receiving, and exchanging clipboards before
        // shutting down the shared socket — otherwise the faster peer's Shutdown::Both can
        // abort the slower peer before it processes the final ACK/clipboard frame.
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if a_done.load(Ordering::SeqCst)
                && b_done.load(Ordering::SeqCst)
                && !a_clip_got.lock().unwrap().is_empty()
                && !b_clip_got.lock().unwrap().is_empty()
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        cancel_a.store(true, Ordering::SeqCst);
        cancel_b.store(true, Ordering::SeqCst);

        let _ = t_a.join().unwrap();
        let _ = t_b.join().unwrap();

        assert!(a_done.load(Ordering::SeqCst));
        assert!(b_done.load(Ordering::SeqCst));
        assert_eq!(std::fs::read(dir_b.join("recv").join("a_big.bin")).unwrap(), big_a);
        assert_eq!(
            std::fs::read(dir_b.join("recv").join("a_small.txt")).unwrap(),
            small_a
        );
        for path in duplicates {
            assert_eq!(std::fs::read(dir_b.join("recv").join(path.file_name().unwrap())).unwrap(), extra);
        }
        assert_eq!(std::fs::read(dir_a.join("recv").join("b_big.bin")).unwrap(), big_b);
        assert_eq!(
            std::fs::read(dir_a.join("recv").join("b_small.txt")).unwrap(),
            small_b
        );
        assert_eq!(
            *b_clip_got.lock().unwrap(),
            vec![ClipboardPayload::Text("clip-from-A".to_string())]
        );
        assert_eq!(
            *a_clip_got.lock().unwrap(),
            vec![ClipboardPayload::Text("clip-from-B".to_string())]
        );

        let _ = std::fs::remove_dir_all(&dir_a);
        let _ = std::fs::remove_dir_all(&dir_b);
    }

    #[test]
    fn simultaneous_bidirectional_lan_plain_single_stream() {
        let dir_a = std::env::temp_dir().join(format!("sc_duplex_lan_a_{}", std::process::id()));
        let dir_b = std::env::temp_dir().join(format!("sc_duplex_lan_b_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir_a);
        let _ = std::fs::remove_dir_all(&dir_b);
        std::fs::create_dir_all(dir_a.join("src")).unwrap();
        std::fs::create_dir_all(dir_a.join("recv")).unwrap();
        std::fs::create_dir_all(dir_b.join("src")).unwrap();
        std::fs::create_dir_all(dir_b.join("recv")).unwrap();

        let payload_a = vec![0x33u8; 400 * 1024];
        let payload_b = vec![0xCCu8; 400 * 1024];
        std::fs::write(dir_a.join("src").join("lan_a.dat"), &payload_a).unwrap();
        std::fs::write(dir_b.join("src").join("lan_b.dat"), &payload_b).unwrap();

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();

        let (batch_a_tx, batch_a_rx) = mpsc::channel();
        let (batch_b_tx, batch_b_rx) = mpsc::channel();
        let cancel_a = Arc::new(AtomicBool::new(false));
        let cancel_b = Arc::new(AtomicBool::new(false));

        let a_recv = dir_a.join("recv");
        let b_recv = dir_b.join("recv");
        let ca = Arc::clone(&cancel_a);
        let cb = Arc::clone(&cancel_b);
        let a_done = Arc::new(AtomicBool::new(false));
        let b_done = Arc::new(AtomicBool::new(false));
        let a_done_ev = Arc::clone(&a_done);
        let b_done_ev = Arc::clone(&b_done);

        let ta = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let in_d = Arc::new(AtomicBool::new(false));
            let out_d = Arc::new(AtomicBool::new(false));
            let id2 = Arc::clone(&in_d);
            let od2 = Arc::clone(&out_d);
            run_duplex_session(
                stream,
                DuplexTransport::Plain,
                "LAN-A".to_string(),
                "LAN-B".to_string(),
                a_recv,
                true,
                true,
                batch_a_rx,
                None,
                ca,
                None,
                None,
                Arc::new(|_| DuplexOfferDecision::Accept),
                Arc::new(move |ev| {
                    if let DuplexEvent::BatchDone { sending, .. } = ev {
                        if sending {
                            od2.store(true, Ordering::SeqCst);
                        } else {
                            id2.store(true, Ordering::SeqCst);
                        }
                        if od2.load(Ordering::SeqCst) && id2.load(Ordering::SeqCst) {
                            a_done_ev.store(true, Ordering::SeqCst);
                        }
                    }
                }),
            )
        });

        let tb = std::thread::spawn(move || {
            let stream = TcpStream::connect(addr).unwrap();
            let in_d = Arc::new(AtomicBool::new(false));
            let out_d = Arc::new(AtomicBool::new(false));
            let id2 = Arc::clone(&in_d);
            let od2 = Arc::clone(&out_d);
            run_duplex_session(
                stream,
                DuplexTransport::Plain,
                "LAN-B".to_string(),
                "LAN-A".to_string(),
                b_recv,
                true,
                true,
                batch_b_rx,
                None,
                cb,
                None,
                None,
                Arc::new(|_| DuplexOfferDecision::Accept),
                Arc::new(move |ev| {
                    if let DuplexEvent::BatchDone { sending, .. } = ev {
                        if sending {
                            od2.store(true, Ordering::SeqCst);
                        } else {
                            id2.store(true, Ordering::SeqCst);
                        }
                        if od2.load(Ordering::SeqCst) && id2.load(Ordering::SeqCst) {
                            b_done_ev.store(true, Ordering::SeqCst);
                        }
                    }
                }),
            )
        });

        batch_a_tx
            .send(vec![dir_a.join("src").join("lan_a.dat")])
            .unwrap();
        batch_b_tx
            .send(vec![dir_b.join("src").join("lan_b.dat")])
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if a_done.load(Ordering::SeqCst) && b_done.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        cancel_a.store(true, Ordering::SeqCst);
        cancel_b.store(true, Ordering::SeqCst);

        let _ = ta.join().unwrap();
        let _ = tb.join().unwrap();

        assert!(a_done.load(Ordering::SeqCst));
        assert!(b_done.load(Ordering::SeqCst));

        assert_eq!(std::fs::read(dir_b.join("recv").join("lan_a.dat")).unwrap(), payload_a);
        assert_eq!(std::fs::read(dir_a.join("recv").join("lan_b.dat")).unwrap(), payload_b);

        let _ = std::fs::remove_dir_all(&dir_a);
        let _ = std::fs::remove_dir_all(&dir_b);
    }

    #[test]
    fn staged_preview_round_trip_preserves_files_and_dirs() {
        let input = vec![
            StagedFileEntry {
                name: "phison_flash_id-history.txt".to_string(),
                size_bytes: 7475,
                is_dir: false,
            },
            StagedFileEntry {
                name: "Photos".to_string(),
                size_bytes: 0,
                is_dir: true,
            },
        ];
        let wire = encode_staged_preview(&input);
        let decoded = decode_staged_preview(&wire);
        assert_eq!(decoded, input);
        assert!(decode_staged_preview(&[]).is_empty());
    }
}
