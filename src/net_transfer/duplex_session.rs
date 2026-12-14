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
    apply_duplicate_local_clone, BatchAck, DirCache, DuplicateOfEntry,
    SessionDedupeTracker, SmallFileBatchPacket, SmallFileBatchReceiver, SmallFilePacker,
    DEFAULT_RECEIVER_WRITER_THREADS, SMALL_FILE_THRESHOLD_BYTES,
};
use crate::net_transfer::striped_transport::{
    check_file_unchanged_fast, configure_high_bdp_tcp_stream, preallocate_file_win32,
    MAX_HIGH_BDP_SOCKET_BUF_BYTES,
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

const OP_BATCH_OFFER: u8 = 10;
const OP_BATCH_ACCEPT: u8 = 11;
const OP_BATCH_DECLINE: u8 = 12;
const OP_WAVE_DONE: u8 = 13;
const OP_BATCH_DONE_ACK: u8 = 14;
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

/// Unified status events emitted by the symmetric full-duplex session engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DuplexEvent {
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
    configure_high_bdp_tcp_stream(&stream, 30, MAX_HIGH_BDP_SOCKET_BUF_BYTES);
    let tuning = crate::net_transfer::tcp_tuning::apply_optimal_tcp_socket_tuning(&stream);
    if tuning.bbr_enabled {
        crate::platform::console::log_event("P2P-TCP", "Enabled native Windows TCP BBRv2 congestion control");
    }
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
        while !done_writer.load(Ordering::Relaxed) {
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
                    Ok((bytes, first_item)) => {
                        on_event(DuplexEvent::BatchDone {
                            sending: true,
                            bytes,
                            first_item,
                        });
                    }
                    Err(detail) => {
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
) -> Result<(u64, String), String> {
    let (files_with_paths, total_bytes) = collect_manifest_files(paths)?;
    if files_with_paths.is_empty() {
        return Err("No files matched for transfer".to_string());
    }
    let payload_is_dir = paths.iter().any(|p| p.is_dir());
    let first_item = paths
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

    mux.send_hi(MuxFrame {
        channel: CH_CTRL,
        op: OP_BATCH_OFFER,
        batch_id,
        file_id: 0,
        param: 0,
        body: offer.to_json().into_bytes(),
    })?;

    // Wait up to 65s for remote accept/decline (allows peer confirm UI prompt on LAN)
    let accept = wait_for_reply(reply_rx, batch_id, cancel, remote_closed, Duration::from_secs(65), |f| {
        if f.op == OP_BATCH_DECLINE {
            let reason = String::from_utf8_lossy(&f.body).into_owned();
            return Some(Err(if reason.is_empty() {
                "Peer declined transfer".to_string()
            } else {
                reason
            }));
        }
        if f.op == OP_BATCH_ACCEPT {
            let json = String::from_utf8_lossy(&f.body);
            return Some(ManifestAccept::from_json(&json));
        }
        None
    })?;

    let mut resume_map: HashMap<u32, u64> = HashMap::new();
    let mut skipped_bytes = 0u64;
    for r in &accept.resume_offsets {
        resume_map.insert(r.file_id, r.offset);
        skipped_bytes = skipped_bytes.saturating_add(r.offset);
    }

    let started = Instant::now();
    let mut done_bytes = skipped_bytes;
    let mut last_emit = Instant::now() - Duration::from_millis(200);
    let mut dedupe = SessionDedupeTracker::new();
    let mut compressor = NtdllCompressor::new();
    let mut packer = SmallFilePacker::default();
    let mut packed_items: Vec<(ManifestFileEntry, PathBuf)> = Vec::new();
    let mut large_items: Vec<(ManifestFileEntry, PathBuf, u64)> = Vec::new();
    let mut dup_items: Vec<(ManifestFileEntry, DuplicateOfEntry)> = Vec::new();
    let mut read_buf = vec![0u8; DUPLEX_CHUNK_BYTES];
    let mut sent_files_count = 0usize;

    let send_small_packet = |pkt: SmallFileBatchPacket| -> Result<(), String> {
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
        let ack = wait_for_reply(
            reply_rx,
            batch_id,
            cancel,
            remote_closed,
            Duration::from_secs(45),
            |f| {
                if f.op == OP_SMALL_BATCH_ACK {
                    return Some(BatchAck::from_bytes(&f.body));
                }
                None
            },
        )?;
        if ack.files_written < file_count {
            return Err("Small-file batch short write on receiver".to_string());
        }
        Ok(())
    };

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
            let _ = dedupe.check_or_register(&entry.relative_path, src_path, entry.size);
            on_event(DuplexEvent::FileDone {
                sending: true,
                name: entry.relative_path.clone(),
                verified: true,
            });
            continue;
        }
        if off == 0 {
            if let Ok(Some(dup)) =
                dedupe.check_or_register(&entry.relative_path, src_path, entry.size)
            {
                // Defer OP_DUP_ENTRY until after both small and large source files are finalized
                // on the receiver so local CopyFileW always finds the source file on disk.
                dup_items.push((entry.clone(), dup));
                continue;
            }
        }
        if off == 0 && entry.size <= SMALL_FILE_THRESHOLD_BYTES {
            packed_items.push((entry.clone(), src_path.clone()));
        } else {
            large_items.push((entry.clone(), src_path.clone(), off));
        }
    }

    // Stream small files via SmallFilePacker
    for (entry, src_path) in packed_items {
        if cancel.load(Ordering::Relaxed) || remote_closed.load(Ordering::Relaxed) {
            return Err("Transfer cancelled".to_string());
        }
        let mut data = Vec::with_capacity(entry.size as usize);
        let read_ok = open_shared_read_resilient(&src_path)
            .ok()
            .and_then(|mut f| f.read_to_end(&mut data).ok())
            .is_some();
        if !read_ok || data.len() as u64 != entry.size {
            // Changed or unreadable mid-batch: stream it on the chunked path instead.
            large_items.push((entry, src_path, 0));
            continue;
        }
        if let Some(pkt) =
            packer.push_file(&entry.relative_path, entry.last_write_time_100ns, &data)?
        {
            send_small_packet(pkt)?;
        }
        done_bytes = done_bytes.saturating_add(entry.size);
        sent_files_count += 1;
        if last_emit.elapsed() >= Duration::from_millis(90) {
            last_emit = Instant::now();
            emit_progress(true, &entry.relative_path, done_bytes, total_bytes, started, on_event);
        }
    }
    if let Some(pkt) = packer.flush() {
        send_small_packet(pkt)?;
    }

    // Stream large / resumed files in interleaved 128 KiB chunks on the same single stream
    for (entry, src_path, start_offset) in large_items {
        let mut f = open_shared_read_resilient(&src_path)?;
        let mut hasher = CngSha256::new()?;
        let mut rem_prefix = start_offset;
        while rem_prefix > 0 {
            let n = rem_prefix.min(read_buf.len() as u64) as usize;
            f.read_exact(&mut read_buf[..n])
                .map_err(|e| format!("Read resume prefix failed: {e}"))?;
            hasher.update(&read_buf[..n])?;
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
            hasher.update(&read_buf[..n])?;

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
                emit_progress(
                    true,
                    &entry.relative_path,
                    done_bytes,
                    total_bytes,
                    started,
                    on_event,
                );
            }
        }

        let digest = hasher.finalize()?;
        mux.send_data(
            MuxFrame {
                channel: CH_DATA,
                op: OP_FILE_END,
                batch_id,
                file_id: entry.file_id,
                param: entry.size,
                body: digest.to_vec(),
            },
            cancel,
        )?;
        if sha256_verify {
            let ok = wait_for_reply(
                reply_rx,
                batch_id,
                cancel,
                remote_closed,
                Duration::from_secs(30),
                |f| {
                    if f.op == OP_FILE_VERIFY_ACK && f.file_id == entry.file_id {
                        return Some(Ok(f.body.first().copied().unwrap_or(0) == 1));
                    }
                    None
                },
            )?;
            if !ok {
                return Err(format!("Receiver SHA-256 verification failed for {}", entry.relative_path));
            }
        }
        sent_files_count += 1;
        on_event(DuplexEvent::FileDone {
            sending: true,
            name: entry.relative_path.clone(),
            verified: sha256_verify,
        });
    }

    // Now that every source file (small & large) has been written and verified on the receiver,
    // emit deferred DuplicateOf local-clone instructions.
    for (entry, dup) in dup_items {
        if cancel.load(Ordering::Relaxed) || remote_closed.load(Ordering::Relaxed) {
            return Err("Transfer cancelled".to_string());
        }
        let dup_wire = format!("{}|{}", dup.target_rel_path, dup.source_rel_path);
        mux.send_data(
            MuxFrame {
                channel: CH_DATA,
                op: OP_DUP_ENTRY,
                batch_id,
                file_id: entry.file_id,
                param: entry.last_write_time_100ns,
                body: dup_wire.into_bytes(),
            },
            cancel,
        )?;
        done_bytes = done_bytes.saturating_add(entry.size);
        sent_files_count += 1;
        if last_emit.elapsed() >= Duration::from_millis(50) {
            last_emit = Instant::now();
            emit_progress(true, &entry.relative_path, done_bytes, total_bytes, started, on_event);
        }
        on_event(DuplexEvent::FileDone {
            sending: true,
            name: entry.relative_path.clone(),
            verified: true,
        });
    }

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
        Duration::from_secs(30),
        |f| if f.op == OP_BATCH_DONE_ACK { Some(Ok(())) } else { None },
    )?;

    let _ = sent_files_count;
    emit_progress(true, &first_item, total_bytes, total_bytes, started, on_event);
    Ok((total_bytes, first_item))
}

fn wait_for_reply<T, F>(
    reply_rx: &mpsc::Receiver<MuxFrame>,
    expected_batch: u32,
    cancel: &AtomicBool,
    remote_closed: &AtomicBool,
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
        if remote_closed.load(Ordering::Relaxed) {
            return Err("Peer disconnected".to_string());
        }
        if Instant::now() >= deadline {
            return Err("Timed out waiting for peer response".to_string());
        }
        match reply_rx.recv_timeout(Duration::from_millis(120)) {
            Ok(f) => {
                if f.batch_id != expected_batch {
                    continue;
                }
                if let Some(res) = match_fn(f) {
                    return res;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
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
    }

    let dir_cache = DirCache::new();
    let sf_receiver =
        SmallFileBatchReceiver::new(dest_dir.to_path_buf(), DEFAULT_RECEIVER_WRITER_THREADS);
    let mut batches: HashMap<u32, ActiveInBatch> = HashMap::new();

    while !done.load(Ordering::Relaxed)
        && !cancel.load(Ordering::Relaxed)
        && !remote_closed.load(Ordering::Relaxed)
    {
        let frame = match in_rx.recv_timeout(Duration::from_millis(120)) {
            Ok(f) => f,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };

        match (frame.channel, frame.op) {
            (CH_CTRL, OP_BATCH_OFFER) => {
                let json = String::from_utf8_lossy(&frame.body);
                let Ok(offer) = ManifestOffer::from_json(&json) else {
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
                let mut resumed_bytes = 0u64;
                for f in &offer.files {
                    let Ok(target) = resolve_safe_destination_path(dest_dir, &f.relative_path) else {
                        continue;
                    };
                    let part_path = PathBuf::from(format!("{}.scpart", target.display()));
                    let off = if check_file_unchanged_fast(&target, f.size, f.last_write_time_100ns) {
                        f.size
                    } else if resume_scpart && part_path.exists() {
                        std::fs::metadata(&part_path)
                            .map(|m| m.len().min(f.size))
                            .unwrap_or(0)
                    } else {
                        0
                    };
                    resumed_bytes = resumed_bytes.saturating_add(off);
                    resume_offsets.push(ResumeOffset {
                        file_id: f.file_id,
                        offset: off,
                    });
                    file_map.insert(f.file_id, (f.clone(), target, part_path));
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
                    param: 0,
                    body: accept.to_json().into_bytes(),
                });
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
                    },
                );
            }
            (CH_DATA, OP_SMALL_BATCH) => {
                let Some(batch) = batches.get_mut(&frame.batch_id) else {
                    continue;
                };
                match SmallFileBatchPacket::from_wire_bytes(&frame.body).and_then(|pkt| {
                    let approx = pkt.uncompressed_len as u64;
                    sf_receiver.write_batch(&pkt).map(|ack| (ack, approx))
                }) {
                    Ok((ack, approx)) => {
                        batch.bytes_done = batch
                            .bytes_done
                            .saturating_add(approx)
                            .min(batch.offer.total_bytes);
                        emit_progress(
                            false,
                            &batch.first_item,
                            batch.bytes_done,
                            batch.offer.total_bytes,
                            batch.started,
                            on_event,
                        );
                        let _ = mux.send_hi(MuxFrame {
                            channel: CH_DATA,
                            op: OP_SMALL_BATCH_ACK,
                            batch_id: frame.batch_id,
                            file_id: 0,
                            param: 0,
                            body: ack.to_bytes().to_vec(),
                        });
                    }
                    Err(e) => {
                        // Send a 0-written ACK so the sender fails immediately instead of stalling 45s.
                        let fail_ack = BatchAck {
                            batch_id: frame.batch_id as u64,
                            files_written: 0,
                        };
                        let _ = mux.send_hi(MuxFrame {
                            channel: CH_DATA,
                            op: OP_SMALL_BATCH_ACK,
                            batch_id: frame.batch_id,
                            file_id: 0,
                            param: 0,
                            body: fail_ack.to_bytes().to_vec(),
                        });
                        on_event(DuplexEvent::BatchFailed {
                            sending: false,
                            detail: e,
                        });
                        batches.remove(&frame.batch_id);
                    }
                }
            }
            (CH_DATA, OP_DUP_ENTRY) => {
                let Some(batch) = batches.get_mut(&frame.batch_id) else {
                    continue;
                };
                let text = String::from_utf8_lossy(&frame.body);
                if let Some((new_rel, src_rel)) = text.split_once('|') {
                    let dup = DuplicateOfEntry {
                        target_rel_path: new_rel.to_string(),
                        source_rel_path: src_rel.to_string(),
                        size: 0,
                    };
                    match apply_duplicate_local_clone(dest_dir, &dup, &dir_cache) {
                        Ok(()) => {
                            if let Some((entry, _, _)) = batch.file_map.get(&frame.file_id) {
                                batch.bytes_done = batch
                                    .bytes_done
                                    .saturating_add(entry.size)
                                    .min(batch.offer.total_bytes);
                            }
                            if batch.last_emit.elapsed() >= Duration::from_millis(50) {
                                batch.last_emit = Instant::now();
                                emit_progress(
                                    false,
                                    new_rel,
                                    batch.bytes_done,
                                    batch.offer.total_bytes,
                                    batch.started,
                                    on_event,
                                );
                            }
                            on_event(DuplexEvent::FileDone {
                                sending: false,
                                name: new_rel.to_string(),
                                verified: true,
                            });
                        }
                        Err(e) => {
                            on_event(DuplexEvent::BatchFailed {
                                sending: false,
                                detail: format!("Duplicate clone failed for {new_rel}: {e}"),
                            });
                        }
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
                if let Ok(mut file) = OpenOptions::new()
                    .create(true)
                    .read(true)
                    .write(true)
                    .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0)
                    .open(&scpart)
                {
                    if start_off == 0 && entry.size > 0 {
                        let _ = preallocate_file_win32(&file, entry.size);
                    }
                    let mut hasher = CngSha256::new().ok();
                    if start_off > 0 {
                        if let Some(ref mut h) = hasher {
                            let mut rem = start_off;
                            let mut tmp = [0u8; 65_536];
                            let _ = file.seek(SeekFrom::Start(0));
                            while rem > 0 {
                                let n = rem.min(tmp.len() as u64) as usize;
                                if file.read_exact(&mut tmp[..n]).is_err() {
                                    break;
                                }
                                let _ = h.update(&tmp[..n]);
                                rem -= n as u64;
                            }
                        }
                        let _ = file.seek(SeekFrom::Start(start_off));
                    }
                    batch.current_file_id = Some(entry.file_id);
                    batch.current_writer = Some(file);
                    batch.current_hasher = hasher;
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
                let data_slice = &frame.body[5..];
                let decoded: Vec<u8>;
                let write_slice: &[u8] = if flag == CompressionFlag::Raw {
                    data_slice
                } else if let Ok(v) = decompress_buffer(flag, data_slice, orig_len) {
                    decoded = v;
                    &decoded
                } else {
                    continue;
                };
                if let Some(ref mut w) = batch.current_writer {
                    let _ = w.write_all(write_slice);
                }
                if let Some(ref mut h) = batch.current_hasher {
                    let _ = h.update(write_slice);
                }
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
                    emit_progress(
                        false,
                        &name,
                        batch.bytes_done,
                        batch.offer.total_bytes,
                        batch.started,
                        on_event,
                    );
                }
            }
            (CH_DATA, OP_FILE_END) => {
                let Some(batch) = batches.get_mut(&frame.batch_id) else {
                    continue;
                };
                if let Some(mut w) = batch.current_writer.take() {
                    let _ = w.flush();
                }
                let local_sha = batch
                    .current_hasher
                    .take()
                    .and_then(|h| h.finalize().ok())
                    .unwrap_or([0u8; 32]);
                let mut ok = !sha256_verify
                    || (frame.body.len() == 32 && local_sha.as_slice() == frame.body.as_slice());
                let mut name = String::new();
                if let Some((entry, final_p, scpart)) = batch.file_map.get(&frame.file_id).cloned() {
                    name = entry.relative_path.clone();
                    if ok {
                        if finalize_scpart_file_with_backoff(&scpart, &final_p, entry.last_write_time_100ns)
                            .is_err()
                        {
                            ok = false;
                        }
                    }
                    if !ok {
                        let _ = std::fs::remove_file(&scpart);
                    }
                }
                let _ = mux.send_hi(MuxFrame {
                    channel: CH_DATA,
                    op: OP_FILE_VERIFY_ACK,
                    batch_id: frame.batch_id,
                    file_id: frame.file_id,
                    param: 0,
                    body: vec![u8::from(ok)],
                });
                if !name.is_empty() {
                    emit_progress(
                        false,
                        &name,
                        batch.bytes_done.min(batch.offer.total_bytes),
                        batch.offer.total_bytes,
                        batch.started,
                        on_event,
                    );
                    on_event(DuplexEvent::FileDone {
                        sending: false,
                        name,
                        verified: ok && sha256_verify,
                    });
                }
            }
            (CH_CTRL, OP_WAVE_DONE) => {
                if let Some(batch) = batches.remove(&frame.batch_id) {
                    let _ = mux.send_hi(MuxFrame {
                        channel: CH_CTRL,
                        op: OP_BATCH_DONE_ACK,
                        batch_id: frame.batch_id,
                        file_id: 0,
                        param: 0,
                        body: Vec::new(),
                    });
                    emit_progress(
                        false,
                        &batch.first_item,
                        batch.offer.total_bytes,
                        batch.offer.total_bytes,
                        batch.started,
                        on_event,
                    );
                    on_event(DuplexEvent::BatchDone {
                        sending: false,
                        bytes: batch.offer.total_bytes,
                        first_item: batch.first_item,
                    });
                }
                if let Some(wd) = watchdog {
                    wd.set_transfer_active(false);
                }
            }
            _ => {}
        }
    }
}

fn emit_progress(
    sending: bool,
    current_file: &str,
    done_bytes: u64,
    total_bytes: u64,
    started: Instant,
    on_event: &(dyn Fn(DuplexEvent) + Send + Sync),
) {
    let total = total_bytes.max(done_bytes).max(1);
    let elapsed = started.elapsed().as_secs_f64().max(0.05);
    let bps = (done_bytes as f64 / elapsed) as u64;
    let eta = if bps > 0 {
        total.saturating_sub(done_bytes) / bps
    } else {
        0
    };
    on_event(DuplexEvent::Progress {
        sending,
        current_file: current_file.to_string(),
        bytes_transferred: done_bytes.min(total),
        total_bytes: total,
        bytes_per_sec: bps,
        eta_seconds: eta,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net_transfer::wan_crypto::{
        derive_session_keys, generate_session_secret, EncryptedFrameCodec, FrameDirection,
    };
    use std::net::{Ipv4Addr, TcpListener};

    #[test]
    fn simultaneous_bidirectional_transfers_and_clipboard_over_single_encrypted_wan_socket() {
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
        let cancel_a_ev = Arc::clone(&cancel_a);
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
                true,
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
                            cancel_a_ev.store(true, Ordering::SeqCst);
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
        let cancel_b_ev = Arc::clone(&cancel_b);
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
                true,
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
                            cancel_b_ev.store(true, Ordering::SeqCst);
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
            .send(vec![
                dir_a.join("src").join("a_big.bin"),
                dir_a.join("src").join("a_small.txt"),
            ])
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

        let _ = t_a.join().unwrap();
        let _ = t_b.join().unwrap();

        assert!(a_done.load(Ordering::SeqCst));
        assert!(b_done.load(Ordering::SeqCst));
        assert_eq!(std::fs::read(dir_b.join("recv").join("a_big.bin")).unwrap(), big_a);
        assert_eq!(
            std::fs::read(dir_b.join("recv").join("a_small.txt")).unwrap(),
            small_a
        );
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
        let ca_ev = Arc::clone(&cancel_a);
        let cb_ev = Arc::clone(&cancel_b);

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
                            ca_ev.store(true, Ordering::SeqCst);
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
                            cb_ev.store(true, Ordering::SeqCst);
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

        let _ = ta.join().unwrap();
        let _ = tb.join().unwrap();

        assert_eq!(std::fs::read(dir_b.join("recv").join("lan_a.dat")).unwrap(), payload_a);
        assert_eq!(std::fs::read(dir_a.join("recv").join("lan_b.dat")).unwrap(), payload_b);

        let _ = std::fs::remove_dir_all(&dir_a);
        let _ = std::fs::remove_dir_all(&dir_b);
    }
}
