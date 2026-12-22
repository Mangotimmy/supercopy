//! Serverless Dual-Mode (TCP & UDP) File Transfer Share Code System (`src/net_transfer/share_code.rs`).
//!
//! 100% Native Rust `std` + `windows = "0.58"` (zero external crates), aligned with
//! `docs/tcp-frame-format.md` (`PacketHeader` 16-byte little-endian framing, `MsgType::HelloHandshake = 0x01`..`0x08`).
//!
//! Key capabilities:
//! 1. **Dynamic Ephemeral Port Binding (`:0`)**: Sender binds `0.0.0.0:0` (TCP or UDP), reads OS-assigned port.
//! 2. **Big-Endian Binary Payload + CRC-8**:
//!    `[version:1 (0x01), mode:1 (0x01=TCP|0x02=UDP), session_id:4 BE, count:1 (1..=3), (ipv4:4, port:2 BE)*count, crc8:1]`
//! 3. **Anti-Typo Base32 Codec**: 32-char alphabet `ABCDEFGHJKMNPQRSTUVWXYZ23456789@` (no `0, O, 1, I, L`),
//!    formatted as `COPY-XXXX-XXXX-...`.
//! 4. **Parallel Connection Race**: TCP (`TCP_NODELAY=true`, 10s timeout, 3s server handshake read timeout)
//!    and UDP (500ms probe interval to all endpoints, 10s timeout).
//! 5. **Path Traversal Guard & Resume**: `resolve_safe_destination_path` + `.scpart` resume offset & SHA-256 check.
//! 6. **Single-Use Lifecycle & 45s Grace Period Auto-Reconnect**: Exclusive `ClientInstanceId` lock,
//!    45s disconnect grace window, receiver exponential backoff (`1s -> 2s -> 4s`), immediate port teardown on done/cancel/expiry.

use crate::net_transfer::async_rt;
use crate::net_transfer::discovery::{scan_share_code_ipv4_endpoints, MappingMethod, NatReport};
use crate::net_transfer::nat::{NatOptions, NatSession};
use tokio_util::sync::CancellationToken;
use crate::net_transfer::engine::{
    collect_manifest_files, configure_tcp_stream, finalize_scpart_file_with_backoff, local_hostname,
    open_shared_read,
};
use crate::net_transfer::protocol::{
    resolve_safe_destination_path, CngSha256, ManifestAccept, ManifestOffer, MsgType,
    PacketHeader, ResumeOffset, ShareHandshakePayload, MAX_CONTROL_PAYLOAD_LEN,
};
use crate::net_transfer::striped_transport::{
    check_file_unchanged_fast, preallocate_file_win32,
};
use crate::net_transfer::udp_transport::{
    receive_writer_over_rudp, send_reader_over_rudp, LanTransferConfig,
};
use crate::net_transfer::wan_crypto::{
    derive_session_keys, generate_session_secret, mutual_handshake_host, mutual_handshake_peer,
    AutoCloseStatus, AutoCloseWatchdog, EncryptedFrameCodec, FrameDirection, IpBanTracker,
    CONNECTED_IDLE_AUTO_CLOSE_SECS, MAX_AUTH_FAILURES_PER_IP, SESSION_SECRET_LEN,
};
use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, SocketAddrV4, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use windows::Win32::Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG};

pub const SHARE_CODE_VERSION: u8 = 0x01;
pub const SHARE_CODE_VERSION_V2: u8 = 0x02;
pub const SHARE_CODE_VERSION_V3: u8 = 0x03;
pub const SHARE_CODE_PREFIX: &str = "COPY-";
/// 32-character anti-typo Base32 dictionary (strictly excludes `0`, `O`, `1`, `I`, `L`).
/// Crockford Base32 alphabet (32 pure alphanumeric chars; excludes `I`, `L`, `O`, `U` and never
/// emits `@` or punctuation).
pub const BASE32_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

pub const DEFAULT_HANDSHAKE_RACE_TIMEOUT: Duration = Duration::from_secs(10);
pub const DEFAULT_SERVER_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(3);
pub const DEFAULT_UDP_PROBE_INTERVAL: Duration = Duration::from_millis(500);
pub const DEFAULT_GRACE_PERIOD: Duration = Duration::from_secs(45);
/// How long a persistent sender holds a connected peer while no batch is queued (Stage 2: 600s).
pub const DEFAULT_PERSISTENT_IDLE_HOLD: Duration = Duration::from_secs(CONNECTED_IDLE_AUTO_CLOSE_SECS);
/// How often the "connected, no files yet" manifest beacon is re-sent while idle.
pub const PERSISTENT_BEACON_INTERVAL: Duration = Duration::from_secs(10);

/// Why a share-code attempt failed, so the UI can render a translated, actionable message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShareFailureKind {
    Timeout,
    Refused,
    Reset,
    Rejected,
    InvalidCode,
    NoEndpoints,
    CloudflaredMissing,
    Other,
}

/// Progress/status events emitted by the share-code sender and receiver workers.
///
/// The UI maps these to translated text; the core never builds user-facing sentences.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShareCodeEvent {
    DuplexProgress(crate::net_transfer::duplex_session::DuplexProgress),
    /// A receiving attempt is starting.
    Connecting { attempt: u32, endpoints: usize },
    /// The peer handshake succeeded and the sender has no files queued yet.
    ConnectedWaitingForFiles {
        peer_name: String,
        active_mode: String,
        relay_mode: String,
    },
    /// Still waiting for the sender to queue files (periodic reminder).
    WaitingForFiles,
    /// A file transfer is starting.
    ReceivingFile { name: String, index: usize, total: usize },
    /// Live byte/speed/ETA progress for a share-code or tunnel batch (sender or receiver).
    TransferProgress {
        sending: bool,
        current_file: String,
        bytes_transferred: u64,
        total_bytes: u64,
        bytes_per_sec: u64,
        eta_seconds: u64,
    },
    /// A file was written and verified.
    FileDone { name: String, verified: bool },
    /// One batch finished successfully (receiver side).
    BatchDone { bytes: u64 },
    /// The sender finished shipping one batch.
    SenderBatchDone { bytes: u64 },
    /// The sender failed while collecting or shipping a batch (session stays open).
    SenderBatchFailed { detail: String },
    /// The attempt failed and will be retried.
    Retry {
        attempt: u32,
        kind: ShareFailureKind,
        endpoints: String,
        /// Transport error text for diagnostics (not shown verbatim to the user).
        detail: String,
    },
    /// The attempt/session failed for good.
    Failed { kind: ShareFailureKind, detail: String },
    /// The sender is waiting for a friend to enter the code.
    SenderWaitingForPeer,
    /// A friend completed the handshake.
    SenderPeerConnected {
        peer_name: String,
        peer_mode: String,
    },
    /// A friend is connected but no batch is queued on this side yet.
    SenderWaitingForFiles,
    /// The connected friend stopped receiving / closed the session.
    ///
    /// Emitted by the host session when the remote side goes away (EOF, reset, or a broken frame)
    /// while the session itself was not cancelled locally. The hosted session and its share code
    /// stay alive so the same friend can reconnect; the UI must leave the "connected/live transfer"
    /// state and show the translated waiting status instead.
    SenderPeerDisconnected,
    /// Result of the gateway port-mapping attempt for the session port (`mapped`/`verified` are
    /// independent: a router may accept a mapping that cannot be read back).
    SenderMapping {
        mapped: bool,
        verified: bool,
        method: Option<MappingMethod>,
        port: u16,
        external_port: Option<u16>,
        /// Advertised inbound address (mapped WAN, STUN candidate or tunnel endpoint).
        wan_ip: Option<Ipv4Addr>,
        lan_ip: Option<Ipv4Addr>,
        in_firewall_range: bool,
    },
    /// The background relay assigned a public endpoint; the session code was re-encoded to
    /// include it.
    SenderTunnelReady { endpoint: SocketAddrV4, share_code: String },
    /// The router itself sits behind another NAT: direct WAN transfer is impossible.
    SenderCgnat,
    /// Periodic countdown tick while waiting for a peer before the 180s Stage-1 auto-close.
    AutoCloseCountdown { remaining_secs: u64 },
    /// A clipboard item (UTF-8 text or lossless PNG screenshot) arrived over the encrypted v3 session.
    ClipboardReceived {
        payload: crate::net_transfer::clipboard_portal::ClipboardPayload,
    },
    /// A clipboard item was sent to the peer over the encrypted v3 session.
    ClipboardSent { is_image: bool, bytes: usize },
    /// Live preview of files the remote peer has staged in its send queue.
    PeerStagedFiles {
        files: Vec<crate::net_transfer::duplex_session::StagedFileEntry>,
    },
    /// Reports which WAN relay mode was requested vs. actually active (and any fallback reason,
    /// e.g. Cloudflare Tunnel selected while `cloudflared.exe` is not installed).
    RelayStatus {
        requested_mode: String,
        active_mode: String,
        fallback_reason: Option<String>,
    },
    /// The browser-facing HTTP Quick Tunnel became ready; the share dialog should recompute its
    /// QR/URL (the app's TCP relay status is unaffected).
    BrowserUrlReady,
    /// The session was cancelled/stopped by the user.
    Stopped,
}

impl ShareCodeEvent {
    /// `true` when the event represents an error the UI should render as a warning.
    pub fn is_error(&self) -> bool {
        matches!(
            self,
            Self::Failed { .. }
                | Self::Retry { .. }
                | Self::SenderCgnat
                | Self::SenderBatchFailed { .. }
                | Self::RelayStatus {
                    fallback_reason: Some(_),
                    ..
                }
        )
    }
}

/// Classifies a transport error into a [`ShareFailureKind`] for translated status text.
pub fn classify_failure(message: &str) -> ShareFailureKind {
    let lower = message.to_ascii_lowercase();
    if lower.contains("cloudflared") && (lower.contains("not found") || lower.contains("missing")) {
        return ShareFailureKind::CloudflaredMissing;
    }
    if lower.contains("rejected")
        || lower.contains("invalid session")
        || lower.contains("locked to another")
    {
        return ShareFailureKind::Rejected;
    }
    if lower.contains("refused") || lower.contains("reject") {
        return ShareFailureKind::Refused;
    }
    if lower.contains("reset") || lower.contains("forcibly closed") || lower.contains("broken pipe")
    {
        return ShareFailureKind::Reset;
    }
    if lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("10060")
        || lower.contains("10065")
    {
        return ShareFailureKind::Timeout;
    }
    if lower.contains("no endpoints") || lower.contains("no udp endpoints") {
        return ShareFailureKind::NoEndpoints;
    }
    ShareFailureKind::Other
}

/// `true` when retrying the same share code cannot possibly succeed.
pub(crate) fn failure_is_terminal(kind: ShareFailureKind, message: &str) -> bool {
    if matches!(
        kind,
        ShareFailureKind::InvalidCode | ShareFailureKind::CloudflaredMissing
    ) {
        return true;
    }
    let lower = message.to_ascii_lowercase();
    lower.contains("cancelled")
        || lower.contains("session was rejected")
        || lower.contains("closed the session")
        || lower.contains("closed the connection")
        || lower.contains("path traversal")
        || lower.contains("escapes target directory")
        || lower.contains("invalid session")
}

/// Decides whether `receive_share_code_persistent` should stop retrying after an unclean disconnect.
/// - `Refused`: stops after 3 consecutive failures (~6s).
/// - `Timeout` / `Reset` / `Other`: stops after 5 consecutive failures (~15–20s).
pub(crate) fn should_stop_after_consecutive_failure(
    kind: ShareFailureKind,
    consecutive_refused: u32,
    consecutive_failures: u32,
) -> bool {
    (kind == ShareFailureKind::Refused && consecutive_refused >= 3) || consecutive_failures >= 5
}

fn describe_endpoints(endpoints: &[SocketAddrV4]) -> String {
    endpoints
        .iter()
        .map(|ep| ep.to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// `true` for RFC 6598 shared address space (`100.64.0.0/10`), used by CGNAT and Tailscale.
fn is_shared_address(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    octets[0] == 100 && (64..=127).contains(&octets[1])
}

/// Chooses the browser download URL for a share session (pure; unit-tested).
///
/// `wan_ip` is only used when the router mapping was **verified**; a guessed/unverified WAN
/// address is never advertised. `endpoints` is the fallback list of likely-local addresses.
#[allow(clippy::too_many_arguments)]
pub(crate) fn choose_browser_url(
    browser_slug: Option<&str>,
    relay: Option<SocketAddrV4>,
    wan_ip: Option<Ipv4Addr>,
    wan_port: u16,
    mapping_mapped: bool,
    mapping_verified: bool,
    lan_ip: Option<Ipv4Addr>,
    port: u16,
    endpoints: &[SocketAddrV4],
) -> Option<(String, BrowserUrlKind)> {
    if let Some(slug) = browser_slug.filter(|slug| !slug.is_empty()) {
        return Some((
            format!("https://{slug}.trycloudflare.com/"),
            BrowserUrlKind::Tunnel,
        ));
    }
    if let Some(endpoint) = relay {
        return Some((
            format!("http://{}:{}/", endpoint.ip(), endpoint.port()),
            BrowserUrlKind::Relay,
        ));
    }
    if let Some(ip) = wan_ip {
        if mapping_mapped && mapping_verified && !ip.is_private() && !is_shared_address(ip) {
            return Some((
                format!("http://{ip}:{wan_port}/"),
                BrowserUrlKind::VerifiedWan,
            ));
        }
    }
    let private = lan_ip
        .map(|ip| SocketAddrV4::new(ip, port))
        .or_else(|| {
            endpoints.iter().copied().find(|endpoint| {
                endpoint.ip().is_private()
                    || is_shared_address(*endpoint.ip())
                    || endpoint.ip().is_link_local()
            })
        });
    private.map(|endpoint| {
        (
            format!("http://{}:{}/", endpoint.ip(), endpoint.port()),
            BrowserUrlKind::Private,
        )
    })
}

/// Removes and returns everything currently queued for the next batch (`None` when empty).
///
/// The shared queue is only emptied when a batch really starts, so files enqueued while a batch
/// is streaming stay queued for the next session instead of being lost.
fn take_shared_pending(pending: &Arc<Mutex<Vec<PathBuf>>>) -> Option<Vec<PathBuf>> {
    let mut guard = pending.lock().ok()?;
    if guard.is_empty() {
        None
    } else {
        Some(std::mem::take(&mut *guard))
    }
}

fn set_session_state(state: &Arc<Mutex<ShareSessionState>>, next: ShareSessionState) {
    if let Ok(mut guard) = state.lock() {
        *guard = next;
    }
}

/// Emits [`ShareCodeEvent::SenderPeerDisconnected`] when a host session ends because the remote
/// peer went away.
///
/// Host session loops have many early `return`s (EOF, reset, broken frame, watchdog). Putting the
/// notification in `Drop` keeps every one of them honest: the UI learns that the friend left
/// instead of keeping the "connected / live transfer" panel up forever. Locally initiated ends
/// (user stop, "Disconnect & reset") and a normally completed batch must not emit it.
pub(crate) struct PeerDisconnectGuard<'a> {
    on_status: &'a (dyn Fn(ShareCodeEvent) + Send + Sync),
    cancel: &'a AtomicBool,
    peer_reset: &'a AtomicBool,
    batch_finished: std::cell::Cell<bool>,
    local_stop: std::cell::Cell<bool>,
}

impl<'a> PeerDisconnectGuard<'a> {
    pub(crate) fn new(
        on_status: &'a (dyn Fn(ShareCodeEvent) + Send + Sync),
        cancel: &'a AtomicBool,
        peer_reset: &'a AtomicBool,
    ) -> Self {
        Self {
            on_status,
            cancel,
            peer_reset,
            batch_finished: std::cell::Cell::new(false),
            local_stop: std::cell::Cell::new(false),
        }
    }

    /// The user stopped hosting or asked to disconnect the peer: not a remote disconnect.
    pub(crate) fn mark_local_stop(&self) {
        self.local_stop.set(true);
    }

    /// The batch completed normally: the connection closing afterwards is expected.
    pub(crate) fn mark_batch_finished(&self) {
        self.batch_finished.set(true);
    }
}

impl Drop for PeerDisconnectGuard<'_> {
    fn drop(&mut self) {
        if self.batch_finished.get() || self.local_stop.get() {
            return;
        }
        if self.cancel.load(Ordering::SeqCst) || self.peer_reset.load(Ordering::SeqCst) {
            return;
        }
        (self.on_status)(ShareCodeEvent::SenderPeerDisconnected);
    }
}

/// Serializes an empty `ManifestOffer` ("connected, no files queued yet") for `session_id`.
fn empty_manifest_offer_bytes(session_id: u32) -> Vec<u8> {
    ManifestOffer {
        session_token: format!("{session_id:08x}"),
        sender_hostname: local_hostname(),
        sender_ip: String::new(),
        pin: String::new(),
        total_bytes: 0,
        files: Vec::new(),
        payload_is_dir: false,
        transport_mode: "tcp".to_string(),
    }
    .to_json()
    .into_bytes()
}

/// Transport mode encoded in the Share Code binary payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ShareTransportMode {
    Tcp = 0x01,
    Udp = 0x02,
    CloudflareTcp = 0x03,
}

impl ShareTransportMode {
    pub fn from_u8(v: u8) -> Result<Self, String> {
        match v {
            0x01 => Ok(Self::Tcp),
            0x02 => Ok(Self::Udp),
            0x03 => Ok(Self::CloudflareTcp),
            other => Err(format!("Unsupported share code transport mode: 0x{other:02X}")),
        }
    }
}

/// Decoded Share Code binary payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareCodePayload {
    pub version: u8,
    pub mode: ShareTransportMode,
    pub session_id: u32,
    pub endpoints: Vec<SocketAddrV4>,
    /// Optional `<slug>` for `v2`/`v3` Cloudflare Tunnel codes (`<slug>.trycloudflare.com`).
    pub tunnel_slug: Option<String>,
    /// Optional 128-bit cryptographic session secret for `v3` E2EE share codes (`BCryptGenRandom`).
    pub session_secret: Option<[u8; SESSION_SECRET_LEN]>,
}

/// Computes CRC-8/SMBUS (polynomial `0x07`, init `0x00`) over `data`.
pub fn crc8_smbus(data: &[u8]) -> u8 {
    let mut crc: u8 = 0x00;
    for &byte in data {
        crc ^= byte;
        for _ in 0..8 {
            if (crc & 0x80) != 0 {
                crc = (crc << 1) ^ 0x07;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

/// Serializes a [`ShareCodePayload`] into Big-Endian binary bytes with trailing CRC-8 checksum.
pub fn serialize_share_payload(payload: &ShareCodePayload) -> Result<Vec<u8>, String> {
    if payload.version == SHARE_CODE_VERSION {
        if payload.endpoints.is_empty() || payload.endpoints.len() > 3 {
            return Err(format!(
                "Share code endpoint count must be 1..=3, got {}",
                payload.endpoints.len()
            ));
        }
        let mut buf = Vec::with_capacity(7 + payload.endpoints.len() * 6 + 1);
        buf.push(payload.version);
        buf.push(payload.mode as u8);
        buf.extend_from_slice(&payload.session_id.to_be_bytes());
        buf.push(payload.endpoints.len() as u8);
        for ep in &payload.endpoints {
            buf.extend_from_slice(&ep.ip().octets());
            buf.extend_from_slice(&ep.port().to_be_bytes());
        }
        let checksum = crc8_smbus(&buf);
        buf.push(checksum);
        return Ok(buf);
    }
    if payload.version == SHARE_CODE_VERSION_V2 {
        let slug = payload
            .tunnel_slug
            .as_deref()
            .filter(|s| !s.is_empty() && s.len() <= 63 && s.is_ascii())
            .ok_or_else(|| "v2 share code requires a valid ASCII tunnel slug (1..=63 chars)".to_owned())?;
        if payload.endpoints.len() > 3 {
            return Err(format!(
                "Share code endpoint count must be 0..=3, got {}",
                payload.endpoints.len()
            ));
        }
        let mut buf = Vec::with_capacity(7 + payload.endpoints.len() * 6 + 1 + slug.len() + 1);
        buf.push(SHARE_CODE_VERSION_V2);
        buf.push(payload.mode as u8);
        buf.extend_from_slice(&payload.session_id.to_be_bytes());
        buf.push(payload.endpoints.len() as u8);
        for ep in &payload.endpoints {
            buf.extend_from_slice(&ep.ip().octets());
            buf.extend_from_slice(&ep.port().to_be_bytes());
        }
        buf.push(slug.len() as u8);
        buf.extend_from_slice(slug.as_bytes());
        let checksum = crc8_smbus(&buf);
        buf.push(checksum);
        return Ok(buf);
    }
    if payload.version == SHARE_CODE_VERSION_V3 {
        let secret = payload
            .session_secret
            .ok_or_else(|| "v3 share code requires a 16-byte cryptographic session_secret".to_owned())?;
        if payload.endpoints.len() > 3 {
            return Err(format!(
                "Share code endpoint count must be 0..=3, got {}",
                payload.endpoints.len()
            ));
        }
        let slug = payload.tunnel_slug.as_deref().unwrap_or("");
        if slug.len() > 63 || !slug.is_ascii() {
            return Err("v3 share code tunnel slug must be 0..=63 ASCII chars".to_owned());
        }
        if payload.endpoints.is_empty() && slug.is_empty() {
            return Err("v3 share code requires at least one endpoint or tunnel slug".to_owned());
        }
        let mut buf = Vec::with_capacity(
            1 + 1 + 4 + SESSION_SECRET_LEN + 1 + payload.endpoints.len() * 6 + 1 + slug.len() + 1,
        );
        buf.push(SHARE_CODE_VERSION_V3);
        buf.push(payload.mode as u8);
        buf.extend_from_slice(&payload.session_id.to_be_bytes());
        buf.extend_from_slice(&secret);
        buf.push(payload.endpoints.len() as u8);
        for ep in &payload.endpoints {
            buf.extend_from_slice(&ep.ip().octets());
            buf.extend_from_slice(&ep.port().to_be_bytes());
        }
        buf.push(slug.len() as u8);
        buf.extend_from_slice(slug.as_bytes());
        let checksum = crc8_smbus(&buf);
        buf.push(checksum);
        return Ok(buf);
    }
    Err(format!("Unsupported share code version: 0x{:02X}", payload.version))
}

/// Deserializes and validates a Big-Endian binary payload including `version` and `CRC-8`.
pub fn deserialize_share_payload(bytes: &[u8]) -> Result<ShareCodePayload, String> {
    if bytes.len() < 10 {
        return Err(format!("Share code payload too short ({} bytes)", bytes.len()));
    }
    let version = bytes[0];
    if version == SHARE_CODE_VERSION {
        if bytes.len() < 14 {
            return Err(format!("Share code payload too short ({} bytes)", bytes.len()));
        }
        let mode = ShareTransportMode::from_u8(bytes[1])?;
        let session_id = u32::from_be_bytes([bytes[2], bytes[3], bytes[4], bytes[5]]);
        let count = bytes[6] as usize;
        if !(1..=3).contains(&count) {
            return Err(format!("Invalid share code endpoint count: {count}"));
        }
        let expected_len = 7 + count * 6 + 1;
        if bytes.len() != expected_len {
            return Err(format!(
                "Share code payload length mismatch: expected {expected_len}, got {}",
                bytes.len()
            ));
        }
        let expected_crc = crc8_smbus(&bytes[..expected_len - 1]);
        let actual_crc = bytes[expected_len - 1];
        if expected_crc != actual_crc {
            return Err(format!(
                "Share code checksum mismatch (expected 0x{expected_crc:02X}, got 0x{actual_crc:02X})"
            ));
        }

        let mut endpoints = Vec::with_capacity(count);
        for i in 0..count {
            let base = 7 + i * 6;
            let ip = Ipv4Addr::new(bytes[base], bytes[base + 1], bytes[base + 2], bytes[base + 3]);
            let port = u16::from_be_bytes([bytes[base + 4], bytes[base + 5]]);
            endpoints.push(SocketAddrV4::new(ip, port));
        }

        return Ok(ShareCodePayload {
            version,
            mode,
            session_id,
            endpoints,
            tunnel_slug: None,
            session_secret: None,
        });
    }
    if version == SHARE_CODE_VERSION_V2 {
        let mode = ShareTransportMode::from_u8(bytes[1])?;
        let session_id = u32::from_be_bytes([bytes[2], bytes[3], bytes[4], bytes[5]]);
        let count = bytes[6] as usize;
        if count > 3 {
            return Err(format!("Invalid share code endpoint count: {count}"));
        }
        let slug_len_idx = 7 + count * 6;
        if bytes.len() < slug_len_idx + 2 {
            return Err("Truncated v2 share code payload".to_owned());
        }
        let slug_len = bytes[slug_len_idx] as usize;
        if !(1..=63).contains(&slug_len) {
            return Err(format!("Invalid v2 tunnel slug length: {slug_len}"));
        }
        let expected_len = slug_len_idx + 1 + slug_len + 1;
        if bytes.len() != expected_len {
            return Err(format!(
                "Share code payload length mismatch: expected {expected_len}, got {}",
                bytes.len()
            ));
        }
        let expected_crc = crc8_smbus(&bytes[..expected_len - 1]);
        let actual_crc = bytes[expected_len - 1];
        if expected_crc != actual_crc {
            return Err(format!(
                "Share code checksum mismatch (expected 0x{expected_crc:02X}, got 0x{actual_crc:02X})"
            ));
        }
        let mut endpoints = Vec::with_capacity(count);
        for i in 0..count {
            let base = 7 + i * 6;
            let ip = Ipv4Addr::new(bytes[base], bytes[base + 1], bytes[base + 2], bytes[base + 3]);
            let port = u16::from_be_bytes([bytes[base + 4], bytes[base + 5]]);
            endpoints.push(SocketAddrV4::new(ip, port));
        }
        let slug_bytes = &bytes[slug_len_idx + 1..slug_len_idx + 1 + slug_len];
        let slug = std::str::from_utf8(slug_bytes)
            .map_err(|_| "Invalid UTF-8 in v2 tunnel slug".to_owned())?
            .to_owned();
        return Ok(ShareCodePayload {
            version,
            mode,
            session_id,
            endpoints,
            tunnel_slug: Some(slug),
            session_secret: None,
        });
    }
    if version == SHARE_CODE_VERSION_V3 {
        let min_len = 1 + 1 + 4 + SESSION_SECRET_LEN + 1 + 1 + 1;
        if bytes.len() < min_len {
            return Err(format!("Truncated v3 share code payload ({} bytes)", bytes.len()));
        }
        let mode = ShareTransportMode::from_u8(bytes[1])?;
        let session_id = u32::from_be_bytes([bytes[2], bytes[3], bytes[4], bytes[5]]);
        let mut secret = [0u8; SESSION_SECRET_LEN];
        secret.copy_from_slice(&bytes[6..6 + SESSION_SECRET_LEN]);
        let count_idx = 6 + SESSION_SECRET_LEN;
        let count = bytes[count_idx] as usize;
        if count > 3 {
            return Err(format!("Invalid share code endpoint count: {count}"));
        }
        let slug_len_idx = count_idx + 1 + count * 6;
        if bytes.len() < slug_len_idx + 2 {
            return Err("Truncated v3 share code payload".to_owned());
        }
        let slug_len = bytes[slug_len_idx] as usize;
        if slug_len > 63 {
            return Err(format!("Invalid v3 tunnel slug length: {slug_len}"));
        }
        let expected_len = slug_len_idx + 1 + slug_len + 1;
        if bytes.len() != expected_len {
            return Err(format!(
                "Share code payload length mismatch: expected {expected_len}, got {}",
                bytes.len()
            ));
        }
        let expected_crc = crc8_smbus(&bytes[..expected_len - 1]);
        let actual_crc = bytes[expected_len - 1];
        if expected_crc != actual_crc {
            return Err(format!(
                "Share code checksum mismatch (expected 0x{expected_crc:02X}, got 0x{actual_crc:02X})"
            ));
        }
        let mut endpoints = Vec::with_capacity(count);
        for i in 0..count {
            let base = count_idx + 1 + i * 6;
            let ip = Ipv4Addr::new(bytes[base], bytes[base + 1], bytes[base + 2], bytes[base + 3]);
            let port = u16::from_be_bytes([bytes[base + 4], bytes[base + 5]]);
            endpoints.push(SocketAddrV4::new(ip, port));
        }
        let tunnel_slug = if slug_len > 0 {
            let slug_bytes = &bytes[slug_len_idx + 1..slug_len_idx + 1 + slug_len];
            let slug = std::str::from_utf8(slug_bytes)
                .map_err(|_| "Invalid UTF-8 in v3 tunnel slug".to_owned())?
                .to_owned();
            if !slug
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            {
                return Err("Invalid characters in v3 tunnel slug".to_owned());
            }
            Some(slug)
        } else {
            None
        };
        if endpoints.is_empty() && tunnel_slug.is_none() {
            return Err("v3 share code has neither endpoints nor tunnel slug".to_owned());
        }
        return Ok(ShareCodePayload {
            version,
            mode,
            session_id,
            endpoints,
            tunnel_slug,
            session_secret: Some(secret),
        });
    }
    Err(format!("Unsupported share code version: 0x{version:02X}"))
}

/// Encodes arbitrary bytes using the anti-typo 32-char Base32 alphabet (`BASE32_ALPHABET`).
pub fn base32_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity((data.len() * 8 + 4) / 5);
    let mut bit_buf: u32 = 0;
    let mut bit_count: u32 = 0;
    for &b in data {
        bit_buf = (bit_buf << 8) | (b as u32);
        bit_count += 8;
        while bit_count >= 5 {
            bit_count -= 5;
            let idx = ((bit_buf >> bit_count) & 0x1F) as usize;
            out.push(BASE32_ALPHABET[idx] as char);
        }
    }
    if bit_count > 0 {
        let idx = ((bit_buf << (5 - bit_count)) & 0x1F) as usize;
        out.push(BASE32_ALPHABET[idx] as char);
    }
    out
}

/// Decodes a string encoded with `BASE32_ALPHABET` back into raw bytes.
pub fn base32_decode(encoded: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity((encoded.len() * 5) / 8);
    let mut bit_buf: u32 = 0;
    let mut bit_count: u32 = 0;
    for ch in encoded.chars() {
        let normalized = match ch.to_ascii_uppercase() {
            'O' => '0',
            'I' | 'L' => '1',
            other => other,
        };
        let b = normalized as u8;
        let val = BASE32_ALPHABET
            .iter()
            .position(|&c| c == b)
            .ok_or_else(|| format!("Invalid Base32 character in share code: '{ch}'"))?
            as u32;
        bit_buf = (bit_buf << 5) | val;
        bit_count += 5;
        if bit_count >= 8 {
            bit_count -= 8;
            out.push(((bit_buf >> bit_count) & 0xFF) as u8);
        }
    }
    // Verify leftover padding bits are zero
    if bit_count > 0 {
        let mask = (1u32 << bit_count) - 1;
        if (bit_buf & mask) != 0 {
            return Err("Corrupted trailing Base32 padding bits".to_string());
        }
    }
    Ok(out)
}

/// Upgrades a freshly accepted host TCP socket using the `v3` share-code secret:
/// performs the replay-proof mutual HMAC-SHA256 handshake (3s deadline, silent drop on failure)
/// and returns a ready [`EncryptedFrameCodec`] for AES-256-GCM framing.
pub fn upgrade_host_stream_v3(
    stream: &mut TcpStream,
    session_id: u32,
    secret: &[u8; SESSION_SECRET_LEN],
) -> Result<EncryptedFrameCodec, String> {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(DEFAULT_SERVER_HANDSHAKE_TIMEOUT));
    let _ = stream.set_write_timeout(Some(DEFAULT_SERVER_HANDSHAKE_TIMEOUT));
    let keys = derive_session_keys(secret, session_id)?;
    mutual_handshake_host(stream, &keys.auth_key)?;
    configure_tcp_stream(stream, 30);
    EncryptedFrameCodec::new(&keys.enc_key, FrameDirection::HostToPeer)
}

/// Upgrades a connected peer TCP socket using the `v3` share-code secret:
/// performs the mutual HMAC-SHA256 handshake and returns an [`EncryptedFrameCodec`].
pub fn upgrade_peer_stream_v3(
    stream: &mut TcpStream,
    session_id: u32,
    secret: &[u8; SESSION_SECRET_LEN],
) -> Result<EncryptedFrameCodec, String> {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(DEFAULT_SERVER_HANDSHAKE_TIMEOUT));
    let _ = stream.set_write_timeout(Some(DEFAULT_SERVER_HANDSHAKE_TIMEOUT));
    let keys = derive_session_keys(secret, session_id)?;
    mutual_handshake_peer(stream, &keys.auth_key)?;
    configure_tcp_stream(stream, 30);
    EncryptedFrameCodec::new(&keys.enc_key, FrameDirection::PeerToHost)
}

/// Encodes a `v3` E2EE share code with a freshly generated 128-bit `BCryptGenRandom` secret.
pub fn encode_v3_share_code(
    mode: ShareTransportMode,
    session_id: u32,
    endpoints: Vec<SocketAddrV4>,
    tunnel_slug: Option<String>,
) -> Result<(String, [u8; SESSION_SECRET_LEN]), String> {
    let secret = generate_session_secret()?;
    let payload = ShareCodePayload {
        version: SHARE_CODE_VERSION_V3,
        mode,
        session_id,
        endpoints,
        tunnel_slug,
        session_secret: Some(secret),
    };
    let code = encode_share_code(&payload)?;
    Ok((code, secret))
}

/// Encodes a [`ShareCodePayload`] into a formatted `COPY-XXXX-XXXX-...` share code string.
pub fn encode_share_code(payload: &ShareCodePayload) -> Result<String, String> {
    let raw = serialize_share_payload(payload)?;
    let b32 = base32_encode(&raw);
    let mut formatted = String::with_capacity(SHARE_CODE_PREFIX.len() + b32.len() + b32.len() / 4);
    formatted.push_str(SHARE_CODE_PREFIX);
    for (idx, ch) in b32.chars().enumerate() {
        if idx > 0 && idx % 4 == 0 {
            formatted.push('-');
        }
        formatted.push(ch);
    }
    Ok(formatted)
}

/// Scans arbitrary clipboard/chat text (e.g. from Discord or Telegram) for a valid
/// `COPY-XXXX-...` share code, validates its CRC-8 checksum via [`decode_share_code`],
/// and returns the canonical formatted share code if found.
pub fn detect_share_code_in_text(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 {
        return None;
    }
    // Fast path: the entire clipboard string is a share code.
    if trimmed.len() <= 160 && trimmed.to_ascii_uppercase().starts_with("COPY") {
        if let Ok(payload) = decode_share_code(trimmed) {
            if let Ok(canonical) = encode_share_code(&payload) {
                return Some(canonical);
            }
        }
    }
    // Token scan: extract `COPY-...` embedded inside chat prose.
    let upper = trimmed.to_ascii_uppercase();
    let mut search_from = 0usize;
    while let Some(rel_pos) = upper[search_from..].find("COPY-") {
        let start = search_from + rel_pos;
        let rest = &upper[start..];
        let token_len = rest
            .bytes()
            .take_while(|&b| b.is_ascii_alphanumeric() || b == b'-')
            .count();
        let candidate = &rest[..token_len];
        if candidate.len() >= 12 && candidate.len() <= 160 {
            if let Ok(payload) = decode_share_code(candidate) {
                if let Ok(canonical) = encode_share_code(&payload) {
                    return Some(canonical);
                }
            }
        }
        search_from = start + 5;
    }
    None
}

/// Decodes a `COPY-XXXX-XXXX-...` share code string, verifying version and CRC-8 checksum.
pub fn decode_share_code(input: &str) -> Result<ShareCodePayload, String> {
    let cleaned_all: String = input
        .trim()
        .to_ascii_uppercase()
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .collect();
    // 'O' is excluded from BASE32_ALPHABET, so a leading "COPY" is unambiguously the prefix.
    let cleaned = cleaned_all.strip_prefix("COPY").unwrap_or(&cleaned_all);
    if cleaned.is_empty() {
        return Err("Empty share code".to_string());
    }
    let bytes = base32_decode(cleaned)?;
    deserialize_share_payload(&bytes)
}

/// Generates cryptographic random bytes using Win32 CNG `BCryptGenRandom`.
pub fn fill_random_bytes(dest: &mut [u8]) {
    let status = unsafe {
        BCryptGenRandom(
            None,
            dest,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status.0 != 0 {
        // Deterministic fallback if CNG is unavailable in constrained test environments
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x5EED_CAFE_BABE_1234);
        let mut x = seed ^ (std::process::id() as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        for b in dest.iter_mut() {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            *b = (x & 0xFF) as u8;
        }
    }
}

/// Generates a random non-zero 32-bit `SessionId`.
pub fn generate_session_id() -> u32 {
    let mut b = [0u8; 4];
    fill_random_bytes(&mut b);
    let id = u32::from_be_bytes(b);
    if id == 0 { 1 } else { id }
}

/// Generates a 16-byte random `ClientInstanceId` formatted as a canonical 36-char UUID string.
pub fn generate_client_instance_id() -> String {
    let mut b = [0u8; 16];
    fill_random_bytes(&mut b);
    // RFC 4122 version 4 variant bits
    b[6] = (b[6] & 0x0F) | 0x40;
    b[8] = (b[8] & 0x3F) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3],
        b[4], b[5],
        b[6], b[7],
        b[8], b[9],
        b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

/// Binds a TCP listener to an OS-assigned dynamic ephemeral port (`0.0.0.0:0`).
pub fn bind_ephemeral_tcp() -> Result<(TcpListener, u16), String> {
    let listener = TcpListener::bind("0.0.0.0:0")
        .map_err(|e| format!("Failed to bind dynamic TCP port 0: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("Failed to read dynamic TCP local_addr: {e}"))?
        .port();
    Ok((listener, port))
}

/// Binds a UDP socket to an OS-assigned dynamic ephemeral port (`0.0.0.0:0`).
pub fn bind_ephemeral_udp() -> Result<(UdpSocket, u16), String> {
    let socket = UdpSocket::bind("0.0.0.0:0")
        .map_err(|e| format!("Failed to bind dynamic UDP port 0: {e}"))?;
    let port = socket
        .local_addr()
        .map_err(|e| format!("Failed to read dynamic UDP local_addr: {e}"))?
        .port();
    Ok((socket, port))
}

fn read_control_frame<R: Read>(reader: &mut R) -> Result<(PacketHeader, Vec<u8>), String> {
    let hdr = PacketHeader::read_from(reader)?;
    if hdr.payload_len > MAX_CONTROL_PAYLOAD_LEN {
        return Err(format!("Control payload exceeds safety cap: {}", hdr.payload_len));
    }
    let mut buf = vec![0u8; hdr.payload_len as usize];
    if !buf.is_empty() {
        reader
            .read_exact(&mut buf)
            .map_err(|e| format!("Failed to read frame payload: {e}"))?;
    }
    Ok((hdr, buf))
}

fn write_control_frame<W: Write>(
    writer: &mut W,
    msg_type: MsgType,
    file_id: u32,
    payload: &[u8],
) -> Result<(), String> {
    let hdr = PacketHeader::new(msg_type, file_id, payload.len() as u64);
    hdr.write_to(writer)?;
    if !payload.is_empty() {
        writer
            .write_all(payload)
            .map_err(|e| format!("Failed to write frame payload: {e}"))?;
    }
    writer.flush().ok();
    Ok(())
}

/// Encodes a control frame (`PacketHeader` + payload) into a single contiguous UDP datagram buffer.
fn encode_udp_control_datagram(msg_type: MsgType, file_id: u32, payload: &[u8]) -> Vec<u8> {
    let hdr = PacketHeader::new(msg_type, file_id, payload.len() as u64);
    let mut out = Vec::with_capacity(16 + payload.len());
    out.extend_from_slice(&hdr.to_bytes());
    out.extend_from_slice(payload);
    out
}

/// Decodes a single UDP control datagram into `(PacketHeader, payload)`.
fn decode_udp_control_datagram(buf: &[u8]) -> Result<(PacketHeader, Vec<u8>), String> {
    if buf.len() < 16 {
        return Err("UDP datagram shorter than 16-byte PacketHeader".to_string());
    }
    let mut hdr_bytes = [0u8; 16];
    hdr_bytes.copy_from_slice(&buf[..16]);
    let hdr = PacketHeader::from_bytes(&hdr_bytes)?;
    let expected = 16usize.saturating_add(hdr.payload_len as usize);
    if buf.len() < expected {
        return Err("Truncated UDP control datagram".to_string());
    }
    Ok((hdr, buf[16..expected].to_vec()))
}

/// Parallel TCP race for `v3` E2EE share codes: connects to the winning endpoint,
/// completes the `SCW1` mutual HMAC-SHA256 challenge-response handshake, and returns
/// `(TcpStream, EncryptedFrameCodec, winning_endpoint)`.
pub fn race_tcp_connect_and_handshake_v3(
    endpoints: &[SocketAddrV4],
    session_id: u32,
    secret: &[u8; SESSION_SECRET_LEN],
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<(TcpStream, EncryptedFrameCodec, SocketAddrV4), String> {
    if endpoints.is_empty() {
        return Err("No endpoints to connect".to_string());
    }
    let secret_copy = *secret;
    async_rt::block_on(async move {
        let winner = Arc::new(AtomicBool::new(false));
        let deadline = Instant::now() + timeout;
        let mut set = tokio::task::JoinSet::new();
        for &endpoint in endpoints {
            let attempt_winner = Arc::clone(&winner);
            set.spawn(async move {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() || attempt_winner.load(Ordering::Acquire) {
                    return Err(format!("Timeout/aborted before connect to {endpoint}"));
                }
                let stream = match tokio::time::timeout(
                    remaining,
                    tokio::net::TcpStream::connect(SocketAddr::V4(endpoint)),
                )
                .await
                {
                    Ok(Ok(s)) => s,
                    Ok(Err(e)) => return Err(format!("TCP connect to {endpoint} failed: {e}")),
                    Err(_) => return Err(format!("TCP connect to {endpoint} failed: timed out")),
                };
                let _ = stream.set_nodelay(true);
                let std_stream = stream
                    .into_std()
                    .map_err(|e| format!("TCP connect to {endpoint} failed: {e}"))?;
                let _ = std_stream.set_nonblocking(false);
                tokio::task::spawn_blocking(move || {
                    if attempt_winner.load(Ordering::Acquire) {
                        return Err(format!("Lost race to {endpoint}"));
                    }
                    let mut s = std_stream;
                    let codec = crate::net_transfer::v3_session::connect_v3_peer_codec(
                        &mut s,
                        session_id,
                        &secret_copy,
                    )
                    .map_err(|e| format!("E2EE handshake to {endpoint} failed: {e}"))?;
                    Ok((s, codec, endpoint))
                })
                .await
                .map_err(|e| format!("E2EE handshake task failed for {endpoint}: {e}"))?
            });
        }

        let mut errors: Vec<String> = Vec::new();
        loop {
            if cancel.load(Ordering::Relaxed) {
                winner.store(true, Ordering::SeqCst);
                set.abort_all();
                return Err("Transfer cancelled".to_string());
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                winner.store(true, Ordering::SeqCst);
                set.abort_all();
                return Err(join_race_errors(&errors));
            }
            match tokio::time::timeout(
                remaining.min(Duration::from_millis(100)),
                set.join_next(),
            )
            .await
            {
                Err(_) => continue,
                Ok(None) => return Err(join_race_errors(&errors)),
                Ok(Some(Ok(Ok(win)))) => {
                    winner.store(true, Ordering::SeqCst);
                    set.abort_all();
                    return Ok(win);
                }
                Ok(Some(Ok(Err(err)))) => {
                    if !errors.contains(&err) {
                        errors.push(err);
                    }
                }
                Ok(Some(Err(join_err))) => {
                    if !join_err.is_cancelled() {
                        return Err(format!("Connection race task failed: {join_err}"));
                    }
                }
            }
        }
    })
}

/// Parallel TCP connection race across all decoded endpoints (`TCP_NODELAY = true`, `timeout`).
/// First endpoint whose sender validates `session_id` + `client_instance_id` and replies with
/// `HelloHandshake` (`accepted == true`) wins; all losing sockets are immediately closed.
pub fn race_tcp_connect_and_handshake(
    endpoints: &[SocketAddrV4],
    session_id: u32,
    client_instance_id: &str,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<(TcpStream, SocketAddrV4), String> {
    if endpoints.is_empty() {
        return Err("No endpoints to connect".to_string());
    }
    async_rt::block_on(race_tcp_async(
        endpoints,
        session_id,
        client_instance_id,
        timeout,
        cancel,
    ))
}

async fn race_tcp_async(
    endpoints: &[SocketAddrV4],
    session_id: u32,
    client_instance_id: &str,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<(TcpStream, SocketAddrV4), String> {
    let winner = Arc::new(AtomicBool::new(false));
    let deadline = Instant::now() + timeout;
    let mut set = tokio::task::JoinSet::new();
    for endpoint in endpoints {
        let endpoint = *endpoint;
        let client_instance_id = client_instance_id.to_string();
        let attempt_winner = Arc::clone(&winner);
        set.spawn(async move {
            attempt_tcp_endpoint(endpoint, session_id, client_instance_id, attempt_winner, deadline)
                .await
        });
    }

    let mut errors: Vec<String> = Vec::new();
    loop {
        if cancel.load(Ordering::Relaxed) {
            winner.store(true, Ordering::SeqCst);
            set.abort_all();
            return Err("Transfer cancelled".to_string());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            winner.store(true, Ordering::SeqCst);
            // The per-endpoint connects time out at the same instant as the race deadline: let
            // them report why before aborting, so the user learns *which* address failed.
            let _ = tokio::time::timeout(Duration::from_millis(300), async {
                while let Some(joined) = set.join_next().await {
                    if let Ok(Err(error)) = joined {
                        if !errors.contains(&error) {
                            errors.push(error);
                        }
                    }
                }
            })
            .await;
            set.abort_all();
            return Err(join_race_errors(&errors));
        }
        match tokio::time::timeout(
            remaining.min(Duration::from_millis(100)),
            set.join_next(),
        )
        .await
        {
            Err(_) => continue,
            Ok(None) => return Err(join_race_errors(&errors)),
            Ok(Some(Ok(Ok(win)))) => {
                winner.store(true, Ordering::SeqCst);
                set.abort_all();
                return Ok(win);
            }
            Ok(Some(Ok(Err(error)))) => {
                if !errors.contains(&error) {
                    errors.push(error);
                }
            }
            Ok(Some(Err(join_error))) => {
                if !join_error.is_cancelled() {
                    return Err(format!("Connection race task failed: {join_error}"));
                }
            }
        }
    }
}

async fn attempt_tcp_endpoint(
    endpoint: SocketAddrV4,
    session_id: u32,
    client_instance_id: String,
    winner: Arc<AtomicBool>,
    deadline: Instant,
) -> Result<(TcpStream, SocketAddrV4), String> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() || winner.load(Ordering::Acquire) {
        return Err(format!("Timeout/aborted before connect to {endpoint}"));
    }
    let stream = match tokio::time::timeout(
        remaining,
        tokio::net::TcpStream::connect(SocketAddr::V4(endpoint)),
    )
    .await
    {
        Ok(Ok(stream)) => stream,
        Ok(Err(error)) => return Err(format!("TCP connect to {endpoint} failed: {error}")),
        Err(_) => return Err(format!("TCP connect to {endpoint} failed: timed out")),
    };
    let _ = stream.set_nodelay(true);
    let std_stream = match stream.into_std() {
        Ok(stream) => stream,
        Err(error) => return Err(format!("TCP connect to {endpoint} failed: {error}")),
    };
    let _ = std_stream.set_nonblocking(false);

    // The blocking handshake keeps the exact existing protocol; it is bounded by the same
    // per-attempt deadline used before, so an aborted loser closes on its own shortly after.
    tokio::task::spawn_blocking(move || {
        if winner.load(Ordering::Acquire) {
            return Err(format!("Lost race to {endpoint}"));
        }
        let mut stream = std_stream;
        let handshake_window = deadline
            .saturating_duration_since(Instant::now())
            .max(Duration::from_millis(200));
        let _ = stream.set_read_timeout(Some(handshake_window));
        let _ = stream.set_write_timeout(Some(handshake_window));

        let request = ShareHandshakePayload {
            session_id,
            client_instance_id,
            accepted: false,
            reason: String::new(),
        };
        if let Err(error) =
            write_control_frame(&mut stream, MsgType::HelloHandshake, 0, request.to_json().as_bytes())
        {
            return Err(format!("Handshake send to {endpoint} failed: {error}"));
        }
        match read_control_frame(&mut stream) {
            Ok((header, body)) if header.msg_type == MsgType::HelloHandshake => {
                match ShareHandshakePayload::from_json(&String::from_utf8_lossy(&body)) {
                    Ok(response) if response.accepted && response.session_id == session_id => {
                        configure_tcp_stream(&stream, 30);
                        Ok((stream, endpoint))
                    }
                    Ok(response) => Err(format!(
                        "Handshake rejected by {endpoint}: {}",
                        if response.reason.is_empty() {
                            "session locked or invalid"
                        } else {
                            &response.reason
                        }
                    )),
                    Err(error) => {
                        Err(format!("Invalid handshake response from {endpoint}: {error}"))
                    }
                }
            }
            Ok(_) => Err(format!("Unexpected frame from {endpoint} during handshake")),
            Err(error) => Err(format!("Handshake read from {endpoint} failed: {error}")),
        }
    })
    .await
    .map_err(|error| format!("Handshake task for {endpoint} failed: {error}"))?
}

/// Joins per-endpoint connection errors so the receiver can report which address failed and why.
fn join_race_errors(errors: &[String]) -> String {
    if errors.is_empty() {
        "All TCP endpoints timed out".to_string()
    } else {
        errors.join("; ")
    }
}

/// Parallel UDP handshake race: probes all decoded endpoints every `500ms` (up to `timeout`).
/// First endpoint replying with accepted `HelloHandshake` (`0x01`) wins and locks that `SocketAddrV4`.
pub fn race_udp_handshake(
    endpoints: &[SocketAddrV4],
    session_id: u32,
    client_instance_id: &str,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<(UdpSocket, SocketAddrV4), String> {
    if endpoints.is_empty() {
        return Err("No UDP endpoints to probe".to_string());
    }
    let (sock, _) = bind_ephemeral_udp()?;
    let _ = sock.set_read_timeout(Some(Duration::from_millis(120)));

    let req = ShareHandshakePayload {
        session_id,
        client_instance_id: client_instance_id.to_string(),
        accepted: false,
        reason: String::new(),
    };
    let datagram = encode_udp_control_datagram(MsgType::HelloHandshake, 0, req.to_json().as_bytes());
    let deadline = Instant::now() + timeout;
    let mut last_probe = Instant::now() - DEFAULT_UDP_PROBE_INTERVAL;
    let mut recv_buf = [0u8; 4096];

    while Instant::now() < deadline {
        if cancel.load(Ordering::Relaxed) {
            return Err("Transfer cancelled".to_string());
        }
        if last_probe.elapsed() >= DEFAULT_UDP_PROBE_INTERVAL {
            for &ep in endpoints {
                let _ = sock.send_to(&datagram, SocketAddr::V4(ep));
            }
            last_probe = Instant::now();
        }
        match sock.recv_from(&mut recv_buf) {
            Ok((n, SocketAddr::V4(peer_v4))) => {
                if let Ok((hdr, body)) = decode_udp_control_datagram(&recv_buf[..n]) {
                    if hdr.msg_type == MsgType::HelloHandshake {
                        if let Ok(resp) = ShareHandshakePayload::from_json(&String::from_utf8_lossy(&body)) {
                            if resp.session_id == session_id {
                                if resp.accepted {
                                    return Ok((sock, peer_v4));
                                } else {
                                    return Err(format!(
                                        "UDP handshake rejected: {}",
                                        if resp.reason.is_empty() { "session locked" } else { &resp.reason }
                                    ));
                                }
                            }
                        }
                    }
                }
            }
            Ok(_) => {}
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut => {}
            Err(_) => {}
        }
    }
    Err("UDP share code handshake timed out (10s)".to_string())
}

/// Lifecycle state of a Serverless Share Code sender session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShareSessionState {
    WaitingForPeer,
    LockedAndTransferring { client_id: String },
    GracePeriodReconnect { client_id: String, remaining_secs: u64 },
    Completed,
    Cancelled,
    Expired,
}

/// Handle to a running Serverless Share Code sender session.
pub struct ShareCodeSenderHandle {
    pub share_code: String,
    pub mode: ShareTransportMode,
    pub session_id: u32,
    pub port: u16,
    pub endpoints: Vec<SocketAddrV4>,
    pub state: Arc<Mutex<ShareSessionState>>,
    pub cancel: Arc<AtomicBool>,
    join: Option<std::thread::JoinHandle<Result<u64, String>>>,
}

impl ShareCodeSenderHandle {
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    pub fn current_state(&self) -> ShareSessionState {
        self.state
            .lock()
            .map(|s| s.clone())
            .unwrap_or(ShareSessionState::Cancelled)
    }

    pub fn join(mut self) -> Result<u64, String> {
        if let Some(h) = self.join.take() {
            h.join().map_err(|_| "Sender thread panicked".to_string())?
        } else {
            Ok(0)
        }
    }
}

/// Starts a single-use Serverless Share Code sender session bound to ephemeral port `:0`.
///
/// - `override_ips`: if `Some(ips)`, uses those IPv4s (e.g. `127.0.0.1` in automated tests);
///   otherwise scans active interfaces via [`scan_share_code_ipv4_endpoints`].
/// - `grace_period`: how long to keep the dynamic port & locked `ClientInstanceId` alive after an
///   unexpected mid-transfer disconnect (defaults to 45 seconds).
pub fn start_share_code_sender(
    mode: ShareTransportMode,
    paths: Vec<PathBuf>,
    public_ip_hook: Option<Ipv4Addr>,
    override_ips: Option<Vec<Ipv4Addr>>,
    grace_period: Duration,
    lan_cfg: LanTransferConfig,
) -> Result<ShareCodeSenderHandle, String> {
    let (file_pairs, total_bytes) = collect_manifest_files(&paths)?;
    if file_pairs.is_empty() {
        return Err("No files selected for share code transfer".to_string());
    }

    let session_id = generate_session_id();
    let candidate_ips = match override_ips {
        Some(ips) if !ips.is_empty() => ips.into_iter().take(3).collect(),
        _ => {
            let scanned = scan_share_code_ipv4_endpoints(public_ip_hook);
            if scanned.is_empty() {
                vec![Ipv4Addr::LOCALHOST]
            } else {
                scanned
            }
        }
    };

    let state = Arc::new(Mutex::new(ShareSessionState::WaitingForPeer));
    let cancel = Arc::new(AtomicBool::new(false));
    let state_bg = Arc::clone(&state);
    let cancel_bg = Arc::clone(&cancel);

    match mode {
        ShareTransportMode::Tcp | ShareTransportMode::CloudflareTcp => {
            let (listener, port) = bind_ephemeral_tcp()?;
            let _ = listener.set_nonblocking(true);
            let endpoints: Vec<SocketAddrV4> = candidate_ips
                .iter()
                .map(|&ip| SocketAddrV4::new(ip, port))
                .collect();
            let payload = ShareCodePayload {
                version: SHARE_CODE_VERSION,
                mode,
                session_id,
                endpoints: endpoints.clone(),
                tunnel_slug: None,
                session_secret: None,
            };
            let share_code = encode_share_code(&payload)?;
            let join = std::thread::spawn(move || {
                run_tcp_share_sender(
                    listener,
                    session_id,
                    file_pairs,
                    total_bytes,
                    grace_period,
                    state_bg,
                    cancel_bg,
                )
            });
            Ok(ShareCodeSenderHandle {
                share_code,
                mode,
                session_id,
                port,
                endpoints,
                state,
                cancel,
                join: Some(join),
            })
        }
        ShareTransportMode::Udp => {
            let (socket, port) = bind_ephemeral_udp()?;
            let endpoints: Vec<SocketAddrV4> = candidate_ips
                .iter()
                .map(|&ip| SocketAddrV4::new(ip, port))
                .collect();
            let payload = ShareCodePayload {
                version: SHARE_CODE_VERSION,
                mode,
                session_id,
                endpoints: endpoints.clone(),
                tunnel_slug: None,
                session_secret: None,
            };
            let share_code = encode_share_code(&payload)?;
            let join = std::thread::spawn(move || {
                run_udp_share_sender(
                    socket,
                    session_id,
                    file_pairs,
                    total_bytes,
                    grace_period,
                    lan_cfg,
                    state_bg,
                    cancel_bg,
                )
            });
            Ok(ShareCodeSenderHandle {
                share_code,
                mode,
                session_id,
                port,
                endpoints,
                state,
                cancel,
                join: Some(join),
            })
        }
    }
}

fn run_tcp_share_sender(
    listener: TcpListener,
    session_id: u32,
    file_pairs: Vec<(crate::net_transfer::protocol::ManifestFileEntry, PathBuf)>,
    total_bytes: u64,
    grace_period: Duration,
    state: Arc<Mutex<ShareSessionState>>,
    cancel: Arc<AtomicBool>,
) -> Result<u64, String> {
    let mut locked_client_id: Option<String> = None;
    let mut grace_deadline: Option<Instant> = None;

    let manifest = ManifestOffer {
        session_token: format!("{session_id:08x}"),
        sender_hostname: local_hostname(),
        sender_ip: String::new(),
        pin: String::new(),
        total_bytes,
        files: file_pairs.iter().map(|(e, _)| e.clone()).collect(),
        payload_is_dir: file_pairs
            .iter()
            .any(|(entry, _)| entry.relative_path.contains('/') || entry.relative_path.contains('\\')),
        transport_mode: "tcp".to_string(),
    };
    let manifest_bytes = manifest.to_json().into_bytes();

    loop {
        if cancel.load(Ordering::Relaxed) {
            if let Ok(mut s) = state.lock() {
                *s = ShareSessionState::Cancelled;
            }
            return Err("Share code session cancelled".to_string());
        }
        if let Some(dl) = grace_deadline {
            let rem = dl.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                if let Ok(mut s) = state.lock() {
                    *s = ShareSessionState::Expired;
                }
                return Err("Share code 45s reconnect grace period expired".to_string());
            }
            if let Some(cid) = &locked_client_id {
                if let Ok(mut s) = state.lock() {
                    *s = ShareSessionState::GracePeriodReconnect {
                        client_id: cid.clone(),
                        remaining_secs: rem.as_secs(),
                    };
                }
            }
        }

        let mut stream = match listener.accept() {
            Ok((s, _)) => s,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(25));
                continue;
            }
            Err(e) => return Err(format!("TCP accept failed: {e}")),
        };

        let _ = stream.set_nonblocking(false);
        let _ = stream.set_nodelay(true);
        // Sender must receive and verify SessionId within 3 seconds
        let _ = stream.set_read_timeout(Some(DEFAULT_SERVER_HANDSHAKE_TIMEOUT));
        let _ = stream.set_write_timeout(Some(DEFAULT_SERVER_HANDSHAKE_TIMEOUT));

        let req = match read_control_frame(&mut stream) {
            Ok((hdr, body)) if hdr.msg_type == MsgType::HelloHandshake => {
                match ShareHandshakePayload::from_json(&String::from_utf8_lossy(&body)) {
                    Ok(p) => p,
                    Err(_) => {
                        let _ = stream.shutdown(Shutdown::Both);
                        continue;
                    }
                }
            }
            _ => {
                let _ = stream.shutdown(Shutdown::Both);
                continue;
            }
        };

        if req.session_id != session_id || req.client_instance_id.is_empty() {
            let rej = ShareHandshakePayload {
                session_id,
                client_instance_id: req.client_instance_id,
                accepted: false,
                reason: "Invalid SessionId".to_string(),
            };
            let _ = write_control_frame(&mut stream, MsgType::HelloHandshake, 0, rej.to_json().as_bytes());
            let _ = stream.shutdown(Shutdown::Both);
            continue;
        }

        // Exclusive lock check: reject any other ClientInstanceId once locked
        if let Some(locked) = &locked_client_id {
            if locked != &req.client_instance_id {
                let rej = ShareHandshakePayload {
                    session_id,
                    client_instance_id: req.client_instance_id,
                    accepted: false,
                    reason: "Session already locked to another client".to_string(),
                };
                let _ = write_control_frame(&mut stream, MsgType::HelloHandshake, 0, rej.to_json().as_bytes());
                let _ = stream.shutdown(Shutdown::Both);
                continue;
            }
        } else {
            locked_client_id = Some(req.client_instance_id.clone());
        }

        let ack = ShareHandshakePayload {
            session_id,
            client_instance_id: req.client_instance_id.clone(),
            accepted: true,
            reason: String::new(),
        };
        if write_control_frame(&mut stream, MsgType::HelloHandshake, 0, ack.to_json().as_bytes()).is_err() {
            grace_deadline = Some(Instant::now() + grace_period);
            continue;
        }

        if let Ok(mut s) = state.lock() {
            *s = ShareSessionState::LockedAndTransferring {
                client_id: req.client_instance_id.clone(),
            };
        }
        configure_tcp_stream(&stream, 30);

        // Push ManifestOffer immediately after handshake
        if write_control_frame(&mut stream, MsgType::ManifestOffer, 0, &manifest_bytes).is_err() {
            grace_deadline = Some(Instant::now() + grace_period);
            continue;
        }

        // Read ManifestAccept with resume offsets (or ManifestReject)
        let accept = match read_control_frame(&mut stream) {
            Ok((hdr, body)) if hdr.msg_type == MsgType::ManifestAccept => {
                match ManifestAccept::from_json(&String::from_utf8_lossy(&body)) {
                    Ok(a) => a,
                    Err(_) => {
                        grace_deadline = Some(Instant::now() + grace_period);
                        continue;
                    }
                }
            }
            Ok((hdr, _)) if hdr.msg_type == MsgType::ManifestReject => {
                if let Ok(mut s) = state.lock() {
                    *s = ShareSessionState::Cancelled;
                }
                return Err("Receiver rejected transfer".to_string());
            }
            _ => {
                grace_deadline = Some(Instant::now() + grace_period);
                continue;
            }
        };

        let offset_map: HashMap<u32, u64> = accept
            .resume_offsets
            .into_iter()
            .map(|r| (r.file_id, r.offset))
            .collect();

        let mut all_ok = true;
        let mut transfer_bytes = 0u64;
        for (entry, src_path) in &file_pairs {
            if cancel.load(Ordering::Relaxed) {
                if let Ok(mut s) = state.lock() {
                    *s = ShareSessionState::Cancelled;
                }
                return Err("Share code session cancelled".to_string());
            }
            let resume_off = offset_map.get(&entry.file_id).copied().unwrap_or(0).min(entry.size);
            if resume_off == entry.size && entry.size > 0 {
                transfer_bytes += entry.size;
                continue;
            }
            match send_file_over_tcp_frame(
                &mut stream,
                entry.file_id,
                src_path,
                entry.size,
                resume_off,
                &cancel,
                &mut |_| {},
            ) {
                Ok(n) => transfer_bytes += n,
                Err(_) => {
                    all_ok = false;
                    break;
                }
            }
        }

        if all_ok {
            if let Ok(mut s) = state.lock() {
                *s = ShareSessionState::Completed;
            }
            let _ = stream.shutdown(Shutdown::Both);
            // Listener drops immediately here -> dynamic port unbound, Share Code invalidated
            return Ok(transfer_bytes);
        } else {
            // Unexpected disconnect: keep dynamic port & locked ClientInstanceId for grace_period (45s)
            let _ = stream.shutdown(Shutdown::Both);
            grace_deadline = Some(Instant::now() + grace_period);
        }
    }
}

fn send_file_over_tcp_frame(
    stream: &mut TcpStream,
    file_id: u32,
    src_path: &Path,
    file_size: u64,
    resume_offset: u64,
    cancel: &AtomicBool,
    on_chunk: &mut dyn FnMut(u64),
) -> Result<u64, String> {
    let mut file = crate::net_transfer::engine::open_shared_read_resilient(src_path)?;
    let mut hasher = CngSha256::new()?;
    let mut buf = [0u8; 65_536];

    // Hash prefix 0..resume_offset so FileVerifyEnd always contains full 0..file_size SHA-256
    let mut hashed = 0u64;
    while hashed < resume_offset {
        let to_read = ((resume_offset - hashed) as usize).min(buf.len());
        let n = file
            .read(&mut buf[..to_read])
            .map_err(|e| format!("Failed hashing prefix: {e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n])?;
        hashed += n as u64;
    }

    // 1. FileSeekStart (0x05)
    write_control_frame(stream, MsgType::FileSeekStart, file_id, &resume_offset.to_le_bytes())?;

    // 2. FileDataChunk (0x06) zero-allocation streaming
    let remaining = file_size.saturating_sub(resume_offset);
    let data_hdr = PacketHeader::new(MsgType::FileDataChunk, file_id, remaining);
    data_hdr.write_to(stream)?;

    let mut sent = 0u64;
    while sent < remaining {
        if cancel.load(Ordering::Relaxed) {
            return Err("Cancelled".to_string());
        }
        let to_read = ((remaining - sent) as usize).min(buf.len());
        let n = file
            .read(&mut buf[..to_read])
            .map_err(|e| format!("Failed reading file chunk: {e}"))?;
        if n == 0 {
            return Err("Unexpected EOF on source file".to_string());
        }
        hasher.update(&buf[..n])?;
        stream
            .write_all(&buf[..n])
            .map_err(|e| format!("TCP write failed: {e}"))?;
        sent += n as u64;
        on_chunk(n as u64);
    }
    stream.flush().ok();

    // 3. FileVerifyEnd (0x07)
    let digest = hasher.finalize()?;
    write_control_frame(stream, MsgType::FileVerifyEnd, file_id, &digest)?;

    // 4. FileVerifyAck (0x08)
    let (ack_hdr, ack_body) = read_control_frame(stream)?;
    if ack_hdr.msg_type != MsgType::FileVerifyAck || ack_body.first().copied() != Some(1) {
        return Err(format!("File {file_id} verification failed on receiver"));
    }
    Ok(file_size)
}

fn run_udp_share_sender(
    socket: UdpSocket,
    session_id: u32,
    file_pairs: Vec<(crate::net_transfer::protocol::ManifestFileEntry, PathBuf)>,
    total_bytes: u64,
    grace_period: Duration,
    lan_cfg: LanTransferConfig,
    state: Arc<Mutex<ShareSessionState>>,
    cancel: Arc<AtomicBool>,
) -> Result<u64, String> {
    let _ = socket.set_read_timeout(Some(Duration::from_millis(100)));
    let mut locked_client_id: Option<String> = None;
    let mut grace_deadline: Option<Instant> = None;

    let manifest = ManifestOffer {
        session_token: format!("{session_id:08x}"),
        sender_hostname: local_hostname(),
        sender_ip: String::new(),
        pin: String::new(),
        total_bytes,
        files: file_pairs.iter().map(|(e, _)| e.clone()).collect(),
        payload_is_dir: file_pairs
            .iter()
            .any(|(entry, _)| entry.relative_path.contains('/') || entry.relative_path.contains('\\')),
        transport_mode: "udp".to_string(),
    };
    let manifest_dgram = encode_udp_control_datagram(
        MsgType::ManifestOffer,
        0,
        manifest.to_json().as_bytes(),
    );
    let mut recv_buf = [0u8; 65_535];

    loop {
        if cancel.load(Ordering::Relaxed) {
            if let Ok(mut s) = state.lock() {
                *s = ShareSessionState::Cancelled;
            }
            return Err("UDP share code session cancelled".to_string());
        }
        if let Some(dl) = grace_deadline {
            let rem = dl.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                if let Ok(mut s) = state.lock() {
                    *s = ShareSessionState::Expired;
                }
                return Err("UDP share code 45s reconnect grace period expired".to_string());
            }
            if let Some(cid) = &locked_client_id {
                if let Ok(mut s) = state.lock() {
                    *s = ShareSessionState::GracePeriodReconnect {
                        client_id: cid.clone(),
                        remaining_secs: rem.as_secs(),
                    };
                }
            }
        }

        let (n, peer) = match socket.recv_from(&mut recv_buf) {
            Ok(v) => v,
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                continue;
            }
            Err(e) => return Err(format!("UDP recv_from error: {e}")),
        };

        let (hdr, body) = match decode_udp_control_datagram(&recv_buf[..n]) {
            Ok(v) => v,
            Err(_) => continue,
        };
        if hdr.msg_type != MsgType::HelloHandshake {
            continue;
        }
        let req = match ShareHandshakePayload::from_json(&String::from_utf8_lossy(&body)) {
            Ok(p) => p,
            Err(_) => continue,
        };
        if req.session_id != session_id || req.client_instance_id.is_empty() {
            let rej = ShareHandshakePayload {
                session_id,
                client_instance_id: req.client_instance_id,
                accepted: false,
                reason: "Invalid SessionId".to_string(),
            };
            let d = encode_udp_control_datagram(MsgType::HelloHandshake, 0, rej.to_json().as_bytes());
            let _ = socket.send_to(&d, peer);
            continue;
        }
        if let Some(locked) = &locked_client_id {
            if locked != &req.client_instance_id {
                let rej = ShareHandshakePayload {
                    session_id,
                    client_instance_id: req.client_instance_id,
                    accepted: false,
                    reason: "Session already locked to another client".to_string(),
                };
                let d = encode_udp_control_datagram(MsgType::HelloHandshake, 0, rej.to_json().as_bytes());
                let _ = socket.send_to(&d, peer);
                continue;
            }
        } else {
            locked_client_id = Some(req.client_instance_id.clone());
        }

        let ack = ShareHandshakePayload {
            session_id,
            client_instance_id: req.client_instance_id.clone(),
            accepted: true,
            reason: String::new(),
        };
        let ack_dgram = encode_udp_control_datagram(MsgType::HelloHandshake, 0, ack.to_json().as_bytes());
        let _ = socket.send_to(&ack_dgram, peer);
        let _ = socket.send_to(&manifest_dgram, peer);

        if let Ok(mut s) = state.lock() {
            *s = ShareSessionState::LockedAndTransferring {
                client_id: req.client_instance_id.clone(),
            };
        }

        // Wait up to 5s for ManifestAccept, re-sending ManifestOffer every 400ms
        let accept_dl = Instant::now() + Duration::from_secs(5);
        let mut last_resend = Instant::now();
        let mut accept_opt = None;
        while Instant::now() < accept_dl {
            if last_resend.elapsed() >= Duration::from_millis(400) {
                let _ = socket.send_to(&manifest_dgram, peer);
                last_resend = Instant::now();
            }
            if let Ok((rn, rpeer)) = socket.recv_from(&mut recv_buf) {
                if rpeer == peer {
                    if let Ok((rhdr, rbody)) = decode_udp_control_datagram(&recv_buf[..rn]) {
                        if rhdr.msg_type == MsgType::ManifestAccept {
                            if let Ok(acc) = ManifestAccept::from_json(&String::from_utf8_lossy(&rbody)) {
                                accept_opt = Some(acc);
                                break;
                            }
                        } else if rhdr.msg_type == MsgType::ManifestReject {
                            if let Ok(mut s) = state.lock() {
                                *s = ShareSessionState::Cancelled;
                            }
                            return Err("Receiver rejected UDP transfer".to_string());
                        }
                    }
                }
            }
        }

        let Some(accept) = accept_opt else {
            grace_deadline = Some(Instant::now() + grace_period);
            continue;
        };

        let offset_map: HashMap<u32, u64> = accept
            .resume_offsets
            .into_iter()
            .map(|r| (r.file_id, r.offset))
            .collect();

        let mut all_ok = true;
        let mut transferred = 0u64;
        for (entry, src_path) in &file_pairs {
            let resume_off = offset_map.get(&entry.file_id).copied().unwrap_or(0).min(entry.size);
            if resume_off == entry.size && entry.size > 0 {
                transferred += entry.size;
                continue;
            }
            let Ok(mut file) = open_shared_read(src_path) else {
                all_ok = false;
                break;
            };
            if resume_off > 0 && file.seek(SeekFrom::Start(resume_off)).is_err() {
                all_ok = false;
                break;
            }
            let Ok(mut hasher) = CngSha256::new() else {
                all_ok = false;
                break;
            };
            let rem_size = entry.size.saturating_sub(resume_off);
            match send_reader_over_rudp(&socket, peer, entry.file_id, &mut file, rem_size, &mut hasher, &lan_cfg, &cancel, |_| {}) {
                Ok(_) => transferred += entry.size,
                Err(_) => {
                    all_ok = false;
                    break;
                }
            }
        }

        if all_ok {
            if let Ok(mut s) = state.lock() {
                *s = ShareSessionState::Completed;
            }
            return Ok(transferred);
        } else {
            grace_deadline = Some(Instant::now() + grace_period);
        }
    }
}

/// Receives files using a `COPY-...` Share Code with parallel endpoint race, strict path
/// traversal containment, `.scpart` resume offsets, and automatic exponential-backoff reconnect (`1s -> 2s -> 4s`).
pub fn receive_via_share_code(
    share_code: &str,
    dest_dir: &Path,
    client_instance_id: Option<String>,
    lan_cfg: LanTransferConfig,
    cancel: Arc<AtomicBool>,
) -> Result<u64, String> {
    receive_via_share_code_inner(
        share_code,
        dest_dir,
        client_instance_id,
        lan_cfg,
        cancel,
        4,
        &|_| {},
    )
}

/// Same as [`receive_via_share_code`], but reports [`ShareCodeEvent`]s and allows choosing how many
/// connection attempts are made (`1` = a single attempt, no internal retry).
pub fn receive_via_share_code_with_status(
    share_code: &str,
    dest_dir: &Path,
    client_instance_id: Option<String>,
    lan_cfg: LanTransferConfig,
    cancel: Arc<AtomicBool>,
    max_attempts: usize,
    on_status: &(dyn Fn(ShareCodeEvent) + Send + Sync),
) -> Result<u64, String> {
    receive_via_share_code_inner(
        share_code,
        dest_dir,
        client_instance_id,
        lan_cfg,
        cancel,
        max_attempts.max(1),
        on_status,
    )
}

fn receive_via_share_code_inner(
    share_code: &str,
    dest_dir: &Path,
    client_instance_id: Option<String>,
    lan_cfg: LanTransferConfig,
    cancel: Arc<AtomicBool>,
    max_attempts: usize,
    on_status: &(dyn Fn(ShareCodeEvent) + Send + Sync),
) -> Result<u64, String> {
    let payload = match decode_share_code(share_code) {
        Ok(p) => p,
        Err(e) => {
            on_status(ShareCodeEvent::Failed {
                kind: ShareFailureKind::InvalidCode,
                detail: e.clone(),
            });
            return Err(e);
        }
    };
    if payload.endpoints.is_empty() && payload.tunnel_slug.is_none() {
        on_status(ShareCodeEvent::Failed {
            kind: ShareFailureKind::NoEndpoints,
            detail: "Share code contains no endpoint".to_string(),
        });
        return Err("Share code contains no endpoint".to_string());
    }
    std::fs::create_dir_all(dest_dir)
        .map_err(|e| format!("Failed to create destination folder: {e}"))?;

    let client_id = client_instance_id.unwrap_or_else(generate_client_instance_id);
    let backoff_schedule = [Duration::from_secs(1), Duration::from_secs(2), Duration::from_secs(4)];
    let mut attempt = 0usize;

    loop {
        if cancel.load(Ordering::Relaxed) {
            on_status(ShareCodeEvent::Stopped);
            return Err("Transfer cancelled".to_string());
        }
        let attempt_no = (attempt + 1) as u32;
        on_status(ShareCodeEvent::Connecting {
            attempt: attempt_no,
            endpoints: payload.endpoints.len(),
        });

        let res = match payload.mode {
            ShareTransportMode::Tcp => receive_tcp_attempt(
                &payload,
                dest_dir,
                &client_id,
                &cancel,
                lan_cfg.parallel_streams.clamp(1, 8) as usize,
                attempt_no,
                None,
                on_status,
            ),
            ShareTransportMode::CloudflareTcp => {
                if crate::net_transfer::tunnel::find_cloudflared_binary().is_none() {
                    let detail = "cloudflared.exe not found on this PC (required for Cloudflare Tunnel share codes)".to_owned();
                    on_status(ShareCodeEvent::Failed {
                        kind: ShareFailureKind::CloudflaredMissing,
                        detail: detail.clone(),
                    });
                    return Err(detail);
                }
                if let Some(ref slug) = payload.tunnel_slug {
                    match crate::net_transfer::tunnel::start_cloudflare_receiver_bridge(slug) {
                        Ok((_bridge_guard, local_ep)) => {
                            let mut bridged = payload.clone();
                            bridged.mode = ShareTransportMode::Tcp;
                            bridged.endpoints.insert(0, local_ep);
                            receive_tcp_attempt(
                                &bridged,
                                dest_dir,
                                &client_id,
                                &cancel,
                                lan_cfg.parallel_streams.clamp(1, 8) as usize,
                                attempt_no,
                                None,
                                on_status,
                            )
                        }
                        Err(err) => Err(err),
                    }
                } else {
                    Err("Cloudflare share code missing tunnel hostname".to_owned())
                }
            }
            ShareTransportMode::Udp => receive_udp_attempt(
                &payload,
                dest_dir,
                &client_id,
                &lan_cfg,
                &cancel,
                attempt_no,
                on_status,
            ),
        };

        match res {
            Ok(total) => {
                on_status(ShareCodeEvent::BatchDone { bytes: total });
                return Ok(total);
            }
            Err(e) => {
                let kind = classify_failure(&e);
                if failure_is_terminal(kind, &e) {
                    on_status(ShareCodeEvent::Failed {
                        kind,
                        detail: e.clone(),
                    });
                    return Err(e);
                }
                if attempt + 1 >= max_attempts {
                    on_status(ShareCodeEvent::Failed {
                        kind,
                        detail: e.clone(),
                    });
                    return Err(e);
                }
                on_status(ShareCodeEvent::Retry {
                    attempt: attempt_no,
                    kind,
                    endpoints: describe_endpoints(&payload.endpoints),
                    detail: e.clone(),
                });
                std::thread::sleep(backoff_schedule[attempt.min(backoff_schedule.len() - 1)]);
                attempt += 1;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn receive_tcp_attempt(
    payload: &ShareCodePayload,
    dest_dir: &Path,
    client_id: &str,
    cancel: &Arc<AtomicBool>,
    parallel_streams: usize,
    _attempt: u32,
    outbound_clipboard_rx: Option<&mpsc::Receiver<crate::net_transfer::clipboard_portal::ClipboardPayload>>,
    on_status: &(dyn Fn(ShareCodeEvent) + Send + Sync),
) -> Result<u64, String> {
    // Automatic v3 E2EE + Multi-Stream Dual-Lane + SmallFileBatch + ntdll + DuplicateOf upgrade.
    if let Some(secret) = payload.session_secret {
        let (mut stream, mut codec, winner) = race_tcp_connect_and_handshake_v3(
            &payload.endpoints,
            payload.session_id,
            &secret,
            DEFAULT_HANDSHAKE_RACE_TIMEOUT,
            cancel,
        )?;
        return crate::net_transfer::v3_session::receive_v3_encrypted_stream(
            &mut stream,
            &mut codec,
            winner,
            payload.session_id,
            secret,
            parallel_streams,
            dest_dir,
            cancel,
            DEFAULT_PERSISTENT_IDLE_HOLD,
            outbound_clipboard_rx,
            on_status,
        );
    }

    let (mut stream, _winner) = race_tcp_connect_and_handshake(
        &payload.endpoints,
        payload.session_id,
        client_id,
        DEFAULT_HANDSHAKE_RACE_TIMEOUT,
        cancel,
    )?;

    let offer = wait_for_manifest_offer(&mut stream, cancel, on_status, DEFAULT_PERSISTENT_IDLE_HOLD)?;
    let file_count = offer.files.len();

    // Strict path traversal & canonical containment validation BEFORE creating any file/dir
    let mut resolved_targets = Vec::with_capacity(offer.files.len());
    let mut resume_offsets = Vec::with_capacity(offer.files.len());
    for f in &offer.files {
        let target = resolve_safe_destination_path(dest_dir, &f.relative_path)?;
        let part_path = PathBuf::from(format!("{}.scpart", target.display()));
        // Fast single-syscall GetFileAttributesExW incremental skip check (no CreateFileW open).
        let offset = if check_file_unchanged_fast(&target, f.size, f.last_write_time_100ns) {
            f.size
        } else if part_path.exists() {
            std::fs::metadata(&part_path).map(|m| m.len().min(f.size)).unwrap_or(0)
        } else {
            0
        };
        resume_offsets.push(ResumeOffset {
            file_id: f.file_id,
            offset,
        });
        resolved_targets.push((f.clone(), target, part_path, offset));
    }

    let accept = ManifestAccept {
        session_token: offer.session_token.clone(),
        worker_streams: 1,
        resume_offsets,
    };
    write_control_frame(&mut stream, MsgType::ManifestAccept, 0, accept.to_json().as_bytes())?;

    let mut total_received = 0u64;
    for (index, (entry, target, part_path, existing_offset)) in
        resolved_targets.into_iter().enumerate()
    {
        if existing_offset == entry.size && entry.size > 0 {
            total_received += entry.size;
            continue;
        }
        on_status(ShareCodeEvent::ReceivingFile {
            name: entry.relative_path.clone(),
            index: index + 1,
            total: file_count.max(index + 1),
        });
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Failed creating parent dir: {e}"))?;
        }

        let (seek_hdr, seek_body) = read_control_frame(&mut stream)?;
        if seek_hdr.msg_type != MsgType::FileSeekStart || seek_body.len() != 8 {
            return Err("Expected FileSeekStart frame".to_string());
        }
        let seek_off = u64::from_le_bytes(seek_body.try_into().unwrap_or([0; 8]));

        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(&part_path)
            .map_err(|e| format!("Failed opening .scpart: {e}"))?;
        if seek_off == 0 && entry.size > 0 {
            let _ = preallocate_file_win32(&file, entry.size);
        }

        let mut hasher = CngSha256::new()?;
        if seek_off > 0 {
            let mut pbuf = [0u8; 262_144];
            let mut hashed = 0u64;
            while hashed < seek_off {
                let to_read = ((seek_off - hashed) as usize).min(pbuf.len());
                let n = file
                    .read(&mut pbuf[..to_read])
                    .map_err(|e| format!("Failed hashing .scpart prefix: {e}"))?;
                if n == 0 {
                    break;
                }
                hasher.update(&pbuf[..n])?;
                hashed += n as u64;
            }
            file.seek(SeekFrom::Start(seek_off))
                .map_err(|e| format!("Failed seeking .scpart: {e}"))?;
        }

        let data_hdr = PacketHeader::read_from(&mut stream)?;
        if data_hdr.msg_type != MsgType::FileDataChunk || data_hdr.file_id != entry.file_id {
            return Err("Expected FileDataChunk frame".to_string());
        }
        let mut writer = BufWriter::with_capacity(262_144, file);
        let mut rbuf = [0u8; 262_144];
        let mut rem = data_hdr.payload_len;
        let file_started = Instant::now();
        let mut last_emit = Instant::now() - Duration::from_millis(200);
        let mut file_done = seek_off;
        let batch_total = offer.total_bytes.max(entry.size);
        while rem > 0 {
            if cancel.load(Ordering::Relaxed) {
                return Err("Cancelled".to_string());
            }
            let to_read = (rem as usize).min(rbuf.len());
            let n = stream
                .read(&mut rbuf[..to_read])
                .map_err(|e| format!("TCP read failed: {e}"))?;
            if n == 0 {
                return Err("Unexpected EOF while receiving file data".to_string());
            }
            hasher.update(&rbuf[..n])?;
            writer
                .write_all(&rbuf[..n])
                .map_err(|e| format!("Write failed: {e}"))?;
            rem -= n as u64;
            file_done += n as u64;
            if last_emit.elapsed() >= Duration::from_millis(100) || rem == 0 {
                let done_all = (total_received + file_done).min(batch_total);
                let elapsed = file_started.elapsed().as_secs_f64().max(0.05);
                let bps = ((file_done.saturating_sub(seek_off)) as f64 / elapsed) as u64;
                let left = batch_total.saturating_sub(done_all);
                let eta = if bps > 0 { left / bps } else { 0 };
                on_status(ShareCodeEvent::TransferProgress {
                    sending: false,
                    current_file: entry.relative_path.clone(),
                    bytes_transferred: done_all,
                    total_bytes: batch_total,
                    bytes_per_sec: bps,
                    eta_seconds: eta,
                });
                last_emit = Instant::now();
            }
        }
        writer.flush().map_err(|e| format!("Flush failed: {e}"))?;
        drop(writer);

        let (ver_hdr, ver_body) = read_control_frame(&mut stream)?;
        if ver_hdr.msg_type != MsgType::FileVerifyEnd || ver_body.len() != 32 {
            return Err("Expected 32-byte FileVerifyEnd".to_string());
        }
        let actual_digest = hasher.finalize()?;
        if actual_digest.as_slice() != ver_body.as_slice() {
            let _ = write_control_frame(&mut stream, MsgType::FileVerifyAck, entry.file_id, &[0]);
            return Err(format!("SHA-256 mismatch on {}", entry.relative_path));
        }

        finalize_scpart_file_with_backoff(&part_path, &target, entry.last_write_time_100ns)?;
        write_control_frame(&mut stream, MsgType::FileVerifyAck, entry.file_id, &[1])?;
        on_status(ShareCodeEvent::FileDone {
            name: entry.relative_path.clone(),
            verified: true,
        });
        total_received += entry.size;
    }

    Ok(total_received)
}

/// Waits for the sender's first *non-empty* `ManifestOffer`.
///
/// The persistent sender sends an empty offer every [`PERSISTENT_BEACON_INTERVAL`] while it has no
/// files queued, so a connected friend can wait instead of timing out. `peek` is used with short
/// read timeouts so the wait stays cancellable and can emit periodic "still waiting" events.
fn wait_for_manifest_offer(
    stream: &mut TcpStream,
    cancel: &AtomicBool,
    on_status: &(dyn Fn(ShareCodeEvent) + Send + Sync),
    max_wait: Duration,
) -> Result<ManifestOffer, String> {
    let deadline = Instant::now() + max_wait;
    let mut announced = false;
    let mut last_tick = Instant::now();
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("Transfer cancelled".to_string());
        }
        if Instant::now() >= deadline {
            return Err("Timed out waiting for the sender's file list".to_string());
        }
        let _ = stream.set_read_timeout(Some(Duration::from_millis(400)));
        let mut probe = [0u8; 1];
        match stream.peek(&mut probe) {
            Ok(0) => return Err("Sender closed the connection".to_string()),
            Ok(_) => {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
                let (hdr, body) = read_control_frame(stream)?;
                match hdr.msg_type {
                    MsgType::ManifestOffer => {
                        let offer = ManifestOffer::from_json(&String::from_utf8_lossy(&body))?;
                        if offer.files.is_empty() {
                            if !announced {
                                on_status(ShareCodeEvent::ConnectedWaitingForFiles {
                                    peer_name: offer.sender_hostname.clone(),
                                    active_mode: if offer.transport_mode.is_empty() {
                                        "tcp".to_string()
                                    } else {
                                        offer.transport_mode.clone()
                                    },
                                    relay_mode: String::new(),
                                });
                                announced = true;
                                last_tick = Instant::now();
                            } else if last_tick.elapsed() >= PERSISTENT_BEACON_INTERVAL {
                                on_status(ShareCodeEvent::WaitingForFiles);
                                last_tick = Instant::now();
                            }
                            continue;
                        }
                        return Ok(offer);
                    }
                    MsgType::ManifestReject => {
                        return Err("Share session was rejected by the sender".to_string());
                    }
                    MsgType::SessionPing => {
                        let pong = PacketHeader::new(MsgType::SessionPong, 0, 0);
                        let _ = pong.write_to(stream);
                        let _ = stream.flush();
                        continue;
                    }
                    MsgType::SessionClose => {
                        return Err("The sender closed the session".to_string());
                    }
                    _ => continue,
                }
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                if !announced {
                    on_status(ShareCodeEvent::ConnectedWaitingForFiles {
                        peer_name: String::new(),
                        active_mode: "tcp".to_string(),
                        relay_mode: String::new(),
                    });
                    announced = true;
                    last_tick = Instant::now();
                } else if last_tick.elapsed() >= PERSISTENT_BEACON_INTERVAL {
                    on_status(ShareCodeEvent::WaitingForFiles);
                    last_tick = Instant::now();
                }
            }
            Err(e) => {
                return Err(format!("Connection lost while waiting for the file list: {e}"));
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn receive_udp_attempt(
    payload: &ShareCodePayload,
    dest_dir: &Path,
    client_id: &str,
    lan_cfg: &LanTransferConfig,
    cancel: &AtomicBool,
    _attempt: u32,
    on_status: &(dyn Fn(ShareCodeEvent) + Send + Sync),
) -> Result<u64, String> {
    let (sock, peer_v4) = race_udp_handshake(
        &payload.endpoints,
        payload.session_id,
        client_id,
        DEFAULT_HANDSHAKE_RACE_TIMEOUT,
        cancel,
    )?;
    let peer = SocketAddr::V4(peer_v4);
    let _ = sock.set_read_timeout(Some(Duration::from_secs(5)));

    let mut recv_buf = [0u8; 65_535];
    let offer_deadline = Instant::now() + DEFAULT_PERSISTENT_IDLE_HOLD;
    let offer = loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("Transfer cancelled".to_string());
        }
        if Instant::now() >= offer_deadline {
            return Err("Timed out waiting for the sender's file list".to_string());
        }
        let (n, from) = match sock.recv_from(&mut recv_buf) {
            Ok(v) => v,
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                on_status(ShareCodeEvent::ConnectedWaitingForFiles {
                    peer_name: String::new(),
                    active_mode: "udp".to_string(),
                    relay_mode: String::new(),
                });
                continue;
            }
            Err(e) => {
                return Err(format!("UDP waiting for ManifestOffer failed: {e}"));
            }
        };
        if from != peer {
            continue;
        }
        if let Ok((hdr, body)) = decode_udp_control_datagram(&recv_buf[..n]) {
            if hdr.msg_type == MsgType::ManifestOffer {
                let offer = ManifestOffer::from_json(&String::from_utf8_lossy(&body))?;
                if offer.files.is_empty() {
                    on_status(ShareCodeEvent::ConnectedWaitingForFiles {
                        peer_name: offer.sender_hostname.clone(),
                        active_mode: if offer.transport_mode.is_empty() {
                            "udp".to_string()
                        } else {
                            offer.transport_mode.clone()
                        },
                        relay_mode: String::new(),
                    });
                    continue;
                }
                break offer;
            }
        }
    };

    let mut resolved_targets = Vec::with_capacity(offer.files.len());
    let mut resume_offsets = Vec::with_capacity(offer.files.len());
    for f in &offer.files {
        let target = resolve_safe_destination_path(dest_dir, &f.relative_path)?;
        let part_path = PathBuf::from(format!("{}.scpart", target.display()));
        // Fast single-syscall GetFileAttributesExW incremental skip check (no CreateFileW open).
        let offset = if check_file_unchanged_fast(&target, f.size, f.last_write_time_100ns) {
            f.size
        } else if part_path.exists() {
            std::fs::metadata(&part_path).map(|m| m.len().min(f.size)).unwrap_or(0)
        } else {
            0
        };
        resume_offsets.push(ResumeOffset {
            file_id: f.file_id,
            offset,
        });
        resolved_targets.push((f.clone(), target, part_path, offset));
    }

    let accept = ManifestAccept {
        session_token: offer.session_token.clone(),
        worker_streams: 1,
        resume_offsets,
    };
    let acc_dgram = encode_udp_control_datagram(MsgType::ManifestAccept, 0, accept.to_json().as_bytes());
    let _ = sock.send_to(&acc_dgram, peer);

    let mut total_received = 0u64;
    let file_count = resolved_targets.len();
    for (index, (entry, target, part_path, existing_offset)) in
        resolved_targets.into_iter().enumerate()
    {
        if existing_offset == entry.size && entry.size > 0 {
            total_received += entry.size;
            continue;
        }
        on_status(ShareCodeEvent::ReceivingFile {
            name: entry.relative_path.clone(),
            index: index + 1,
            total: file_count.max(index + 1),
        });
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Failed creating parent dir: {e}"))?;
        }
        let mut file = OpenOptions::new()
            .create(true)
            .write(true)
            .open(&part_path)
            .map_err(|e| format!("Failed opening UDP .scpart: {e}"))?;
        if existing_offset > 0 {
            file.seek(SeekFrom::Start(existing_offset))
                .map_err(|e| format!("Failed seeking UDP .scpart: {e}"))?;
        }
        let mut hasher = CngSha256::new()?;
        let _ = receive_writer_over_rudp(&sock, entry.file_id, &mut file, Some(&mut hasher), lan_cfg, cancel, None, |_| {})?;
        drop(file);
        finalize_scpart_file_with_backoff(&part_path, &target, entry.last_write_time_100ns)?;
        on_status(ShareCodeEvent::FileDone {
            name: entry.relative_path.clone(),
            verified: true,
        });
        total_received += entry.size;
    }

    Ok(total_received)
}

/// Options for a persistent Share Code sender session.
#[derive(Debug, Clone)]
pub struct PersistentSenderOptions {
    /// Transport to advertise and serve (the WAN UI path always uses TCP).
    pub mode: ShareTransportMode,
    /// IPv4 addresses to encode in the code when NAT is disabled (tests) or to override the LAN
    /// scan. Empty in production: the NAT pipeline discovers LAN/VPN addresses itself.
    pub advertise_ips: Vec<Ipv4Addr>,
    /// Bind inside `53318..=53350` when no fixed port is given.
    pub use_firewall_port_range: bool,
    /// Run the automatic NAT pipeline (PCP/NAT-PMP → UPnP → STUN → optional tunnel).
    pub enable_nat: bool,
    /// Bind exactly this port (the persisted fixed share-code port). `None` keeps the legacy
    /// automatic choice used by tests and older callers.
    pub fixed_port: Option<u16>,
}

fn bind_fixed_tcp(port: u16) -> Result<(TcpListener, u16), String> {
    TcpListener::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port))
        .map(|listener| (listener, port))
        .map_err(|e| {
            format!(
                "無法綁定分享碼固定埠 {port}：{e}（請關閉佔用此埠的程式，或在 設定 › LAN 變更「分享碼固定埠」）"
            )
        })
}

fn bind_fixed_udp(port: u16) -> Result<(UdpSocket, u16), String> {
    UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port))
        .map(|socket| (socket, port))
        .map_err(|e| {
            format!(
                "無法綁定分享碼固定埠 {port}（UDP）：{e}（請關閉佔用此埠的程式，或在 設定 › LAN 變更「分享碼固定埠」）"
            )
        })
}

/// Metadata returned when opening a persistent Share Code session.
pub struct WanShareSenderHandle {
    /// Re-encoded whenever the background relay announces a new public endpoint.
    share_code: Arc<Mutex<String>>,
    pub mode: ShareTransportMode,
    pub session_id: u32,
    /// Local listener port (the internal port of the mapping).
    pub port: u16,
    /// External port the router assigned for the WAN endpoint (defaults to `port`).
    pub wan_port: Option<u16>,
    /// Public WAN IPv4 when discovered (also embedded in the code when reachable).
    pub wan_ip: Option<Ipv4Addr>,
    /// Local IPv4 the router forwards to (mapping target / port-forward hint).
    pub lan_ip: Option<Ipv4Addr>,
    /// NAT diagnosis for this session (method, verification, CGNAT).
    pub nat: NatReport,
    pub endpoints: Vec<SocketAddrV4>,
    pub cancel: Arc<AtomicBool>,
    pub batch_tx: mpsc::Sender<Vec<PathBuf>>,
    pub state: Arc<Mutex<ShareSessionState>>,
    /// Signals the active peer connection to close (Disconnect & reset).
    peer_reset: Arc<AtomicBool>,
    /// Owns the router mapping, its keep-alive task and the optional tunnel subprocess. Dropping
    /// the handle closes them (NatSession's own Drop); the field is intentionally never read.
    #[allow(dead_code)]
    nat_session: Option<NatSession>,
    /// Managed optional `cloudflared.exe` process when `lan_relay_mode == "cloudflare"`.
    /// Dropping or calling `stop()` terminates it cleanly via its Job Object.
    cloudflare_proc: Arc<Mutex<Option<crate::net_transfer::tunnel::CloudflaredProcess>>>,
    /// When `true`, the streaming walker skips `node_modules`, `target`, `.vs`, `.git`, etc.
    skip_build_caches: Arc<AtomicBool>,
    /// Cloudflare **HTTP** Quick Tunnel slug dedicated to the browser download QR.
    browser_slug: Arc<Mutex<Option<String>>>,
    /// Owns the browser HTTP Quick Tunnel subprocess (killed on drop/stop).
    browser_proc: Arc<Mutex<Option<crate::net_transfer::tunnel::CloudflaredProcess>>>,
    /// Public relay endpoint assigned by the background Bore tunnel (`bore.pub:<port>`).
    relay_endpoint: Arc<Mutex<Option<SocketAddrV4>>>,
    /// Whether this session uses `v3` E2EE (CNG AES-256-GCM + mutual HMAC-SHA256).
    e2ee_enabled: bool,
    /// Maximum files dispatched per streaming wave (default `2000` for 100 GB instant start).
    wave_max_files: Arc<AtomicUsize>,
    /// Outbound Cross-Network Clipboard Portal channel (UTF-8 text / lossless PNG).
    clipboard_tx: mpsc::Sender<crate::net_transfer::clipboard_portal::ClipboardPayload>,
    /// Folder where files pushed by the connected peer (Peer → Host, full-duplex) are stored.
    receive_dir: Arc<Mutex<PathBuf>>,
    /// Live deduplicated list of all paths shared in this session for immediate HTTP fallback refresh.
    shared_paths: Arc<Mutex<Vec<PathBuf>>>,
    /// Live registry of browser visitors & P2P peers connected to this Share session.
    visitors: Arc<crate::net_transfer::http_fallback::ShareVisitorRegistry>,
}

/// Default folder for files a full-duplex peer pushes back to the host.
fn default_share_receive_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .map(|p| PathBuf::from(p).join("Downloads").join("SuperCopy"))
        .unwrap_or_else(|| std::env::temp_dir().join("SuperCopy"))
}

/// How a browser that scans the share QR reaches the same-port HTTP fallback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserUrlKind {
    /// Dedicated Cloudflare HTTP Quick Tunnel (`https://<slug>.trycloudflare.com/`).
    Tunnel,
    /// Background Bore relay endpoint (raw TCP; plain HTTP/1.1 reaches the fallback page).
    Relay,
    /// WAN address whose router mapping was verified.
    VerifiedWan,
    /// LAN / VPN / CGNAT address: only reachable from the same network.
    Private,
}

impl WanShareSenderHandle {
    /// Current session code (updated when the relay becomes ready).
    pub fn share_code(&self) -> String {
        self.share_code
            .lock()
            .map(|code| code.clone())
            .unwrap_or_default()
    }

    /// Toggles whether the sender skips build-cache folders (`node_modules`, `target`, `.vs`).
    pub fn set_skip_build_caches(&self, skip: bool) {
        self.skip_build_caches.store(skip, Ordering::SeqCst);
    }

    /// Overrides the streaming wave file count (default `2000`; useful for testing multi-wave streaming).
    pub fn set_streaming_wave_max_files(&self, max_files: usize) {
        self.wave_max_files.store(max_files.max(1), Ordering::SeqCst);
    }

    /// Returns `true` when this session enforces `v3` E2EE mutual auth + AES-256-GCM.
    pub fn is_e2ee(&self) -> bool {
        self.e2ee_enabled
    }

    /// Sets the folder used for files the peer sends back over the full-duplex stream.
    pub fn set_receive_dir(&self, dir: PathBuf) {
        if let Ok(mut slot) = self.receive_dir.lock() {
            *slot = dir;
        }
    }

    /// Folder used for files the peer sends back over the full-duplex stream.
    pub fn receive_dir(&self) -> PathBuf {
        self.receive_dir
            .lock()
            .map(|d| d.clone())
            .unwrap_or_else(|_| default_share_receive_dir())
    }

    /// Snapshot of connected browsers & P2P peers for the Desktop `ShareCodeShow` modal.
    pub fn connected_visitors(&self) -> Vec<crate::net_transfer::http_fallback::ShareVisitorInfo> {
        self.visitors.snapshot()
    }

    /// Kicks an active browser download or disconnects a P2P peer by IP.
    pub fn kick_visitor(&self, ip: &str) {
        self.visitors.kick(ip);
        self.peer_reset.store(true, Ordering::SeqCst);
    }

    /// Blocks or unblocks a visitor IP from this Share session.
    pub fn set_visitor_blocked(&self, ip: &str, blocked: bool) {
        self.visitors.set_blocked(ip, blocked);
        if blocked {
            self.peer_reset.store(true, Ordering::SeqCst);
        }
    }

    /// Chooses a **browser-reachable** URL for the same-port HTTP download fallback.
    ///
    /// A raw `http://<wan_ip>:<port>/` guess is never advertised: it is unreachable behind
    /// CGNAT / unverified UPnP maps and is exactly the URL that made scanned QR codes useless.
    /// Priority:
    /// 1. dedicated Cloudflare HTTP Quick Tunnel (HTTPS, works from any network);
    /// 2. background Bore relay endpoint (plain HTTP over raw TCP);
    /// 3. WAN address **only when the router mapping was verified**;
    /// 4. LAN / VPN / private address, labelled "same network only" by the UI.
    pub fn browser_share_url(&self) -> Option<(String, BrowserUrlKind)> {
        let browser_slug = self.browser_slug.lock().ok().and_then(|guard| guard.clone());
        let relay = self.relay_endpoint.lock().ok().and_then(|guard| *guard);
        choose_browser_url(
            browser_slug.as_deref(),
            relay,
            self.wan_ip,
            self.wan_port.unwrap_or(self.port),
            self.nat.mapped,
            self.nat.mapping_verified,
            self.lan_ip,
            self.port,
            &self.endpoints,
        )
    }

    /// Returns a browser-accessible URL for QR scanning (see [`Self::browser_share_url`]).
    pub fn browser_download_url(&self) -> Option<String> {
        self.browser_share_url().map(|(url, _)| url)
    }

    /// Public relay endpoint assigned by the Bore tunnel, if one became ready.
    pub fn relay_endpoint(&self) -> Option<SocketAddrV4> {
        self.relay_endpoint.lock().ok().and_then(|guard| *guard)
    }

    /// LAN/VPN address of this sender with the listening port, when one was detected.
    pub fn lan_endpoint(&self) -> Option<SocketAddrV4> {
        self.lan_ip.map(|ip| SocketAddrV4::new(ip, self.port))
    }

    /// Pushes a clipboard item (UTF-8 text or lossless PNG) to the connected `v3` peer.
    pub fn send_clipboard(
        &self,
        payload: crate::net_transfer::clipboard_portal::ClipboardPayload,
    ) -> Result<(), String> {
        if !self.e2ee_enabled {
            return Err("Clipboard portal requires an encrypted v3 session".to_string());
        }
        self.clipboard_tx
            .send(payload)
            .map_err(|_| "Share session has closed".to_string())
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    pub fn enqueue_batch(&self, paths: Vec<PathBuf>) -> Result<(), String> {
        if let Ok(mut shared) = self.shared_paths.lock() {
            for p in &paths {
                if !shared.contains(p) {
                    shared.push(p.clone());
                }
            }
        }
        self.batch_tx
            .send(paths)
            .map_err(|_| "Share session has closed".to_string())
    }

    /// Snapshot of all paths currently shared in this session (also served by HTTP fallback).
    pub fn shared_paths_snapshot(&self) -> Vec<PathBuf> {
        self.shared_paths
            .lock()
            .map(|p| p.clone())
            .unwrap_or_default()
    }

    /// Replaces the live browser-downloadable path list (synced whenever the user stages/removes
    /// files in the P2P queue so phone browsers scanning the QR code immediately see them).
    pub fn set_shared_paths(&self, paths: Vec<PathBuf>) {
        if let Ok(mut shared) = self.shared_paths.lock() {
            *shared = paths;
        }
    }

    pub fn current_state(&self) -> ShareSessionState {
        self.state
            .lock()
            .map(|s| s.clone())
            .unwrap_or(ShareSessionState::Cancelled)
    }

    /// Cancels the session; the router port mapping is removed when the handle is dropped.
    pub fn stop(self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    /// Closes the currently served peer connection but keeps the share code/session alive so the
    /// same code can be reused immediately (Tunnel "Disconnect & reset").
    pub fn disconnect_peer(&self) {
        self.peer_reset.store(true, Ordering::SeqCst);
    }

    /// `true` when the session port is inside the Windows Firewall-authorized range.
    pub fn port_in_firewall_range(&self) -> bool {
        (crate::net_transfer::discovery::DEFAULT_LAN_PORT
            ..=crate::net_transfer::discovery::MAX_LAN_PORT)
            .contains(&self.port)
    }
}

impl Drop for WanShareSenderHandle {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
        if let Ok(mut guard) = self.cloudflare_proc.lock() {
            *guard = None;
        }
        // Kill the browser HTTP Quick Tunnel too (Job Object bound, but drop deterministically).
        if let Ok(mut guard) = self.browser_proc.lock() {
            *guard = None;
        }
        // `nat_session` (if any) runs its own best-effort cleanup when dropped.
    }
}

/// Starts a persistent share-code sender with explicit options (legacy v1 wire compatibility).
pub fn start_persistent_share_sender(
    options: PersistentSenderOptions,
    initial_paths: Vec<PathBuf>,
    lan_cfg: LanTransferConfig,
    on_status: impl Fn(ShareCodeEvent) + Send + Sync + 'static,
) -> Result<WanShareSenderHandle, String> {
    start_persistent_share_sender_inner(
        options,
        None,
        initial_paths,
        lan_cfg,
        false,
        Arc::new(on_status),
    )
}

/// Starts a persistent share-code sender with `v3` E2EE + SmallFileBatch + `ntdll` compression
/// + `DuplicateOf` + first/last 4 MiB media preview streaming enabled.
pub fn start_persistent_share_sender_v3(
    options: PersistentSenderOptions,
    initial_paths: Vec<PathBuf>,
    lan_cfg: LanTransferConfig,
    on_status: impl Fn(ShareCodeEvent) + Send + Sync + 'static,
) -> Result<WanShareSenderHandle, String> {
    start_persistent_share_sender_inner(
        options,
        None,
        initial_paths,
        lan_cfg,
        true,
        Arc::new(on_status),
    )
}

fn start_persistent_share_sender_inner(
    options: PersistentSenderOptions,
    bore_server: Option<String>,
    initial_paths: Vec<PathBuf>,
    lan_cfg: LanTransferConfig,
    enable_v3_e2ee: bool,
    on_status: Arc<dyn Fn(ShareCodeEvent) + Send + Sync>,
) -> Result<WanShareSenderHandle, String> {
    let session_id = generate_session_id();
    let session_secret = if enable_v3_e2ee {
        Some(generate_session_secret()?)
    } else {
        None
    };
    let skip_build_caches = Arc::new(AtomicBool::new(false));
    // Browser QR support: a dedicated HTTP Quick Tunnel slug plus the Bore relay endpoint.
    let browser_slug_shared: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let browser_proc: Arc<Mutex<Option<crate::net_transfer::tunnel::CloudflaredProcess>>> =
        Arc::new(Mutex::new(None));
    let relay_endpoint_shared: Arc<Mutex<Option<SocketAddrV4>>> = Arc::new(Mutex::new(None));
    let wave_max_files = Arc::new(AtomicUsize::new(
        crate::net_transfer::v3_session::DEFAULT_STREAMING_WAVE_MAX_FILES,
    ));
    let (batch_tx, batch_rx) = mpsc::channel::<Vec<PathBuf>>();
    let (clipboard_tx, clipboard_rx) =
        mpsc::channel::<crate::net_transfer::clipboard_portal::ClipboardPayload>();
    let shared_paths = Arc::new(Mutex::new(initial_paths.clone()));
    if !initial_paths.is_empty() {
        let _ = batch_tx.send(initial_paths);
    }
    let cancel = Arc::new(AtomicBool::new(false));
    let state = Arc::new(Mutex::new(ShareSessionState::WaitingForPeer));
    let receive_dir = Arc::new(Mutex::new(default_share_receive_dir()));
    let local_transport_mode = lan_cfg.transport_mode.clone();

    // The NAT pipeline discovers LAN/VPN candidates itself. `advertise_ips` is a test/CLI
    // override; when NAT is disabled it becomes the complete candidate list (loopback tests).
    let nat_options = if options.enable_nat {
        let mut nat = NatOptions::from_env(options.advertise_ips.clone());
        nat.bore_server = bore_server;
        nat
    } else {
        NatOptions {
            enable: false,
            advertise_ips: options.advertise_ips.clone(),
            ..Default::default()
        }
    };

    match options.mode {
        ShareTransportMode::Tcp | ShareTransportMode::CloudflareTcp => {
            let (listener, port) = match options.fixed_port {
                Some(port) => bind_fixed_tcp(port)?,
                None if options.use_firewall_port_range => {
                    crate::net_transfer::discovery::bind_dynamic_tcp_listener()?
                }
                None => bind_ephemeral_tcp()?,
            };
            let mut nat_session = NatSession::open(port, false, &nat_options);
            let outcome = nat_session.outcome().clone();
            let endpoints = outcome.candidates.clone();
            if endpoints.is_empty() {
                return Err(
                    "無法取得任何可連線端點（沒有區網/VPN 位址，也無法開埠）；請確認網路或使用 VPN。"
                        .to_string(),
                );
            }
            for warning in &outcome.warnings {
                crate::platform::console::log_event("P2P-NAT", warning);
            }
            let nat = outcome.report;
            let inbound = outcome.inbound;
            let in_firewall_range = (crate::net_transfer::discovery::DEFAULT_LAN_PORT
                ..=crate::net_transfer::discovery::MAX_LAN_PORT)
                .contains(&port);
            let payload = ShareCodePayload {
                version: if session_secret.is_some() {
                    SHARE_CODE_VERSION_V3
                } else {
                    SHARE_CODE_VERSION
                },
                mode: ShareTransportMode::Tcp,
                session_id,
                endpoints: endpoints.clone(),
                tunnel_slug: None,
                session_secret,
            };
            let share_code = encode_share_code(&payload)?;
            on_status(ShareCodeEvent::SenderMapping {
                mapped: nat.mapped,
                verified: nat.mapping_verified,
                method: nat.method,
                port,
                external_port: nat.external_port,
                wan_ip: inbound.map(|endpoint| *endpoint.ip()),
                lan_ip: nat.lan_ip,
                in_firewall_range,
            });
            if nat.cgnat {
                on_status(ShareCodeEvent::SenderCgnat);
            }

            // The initial code above is already complete for LAN/Tailscale/UPnP/STUN. The relay
            // fallback starts in the background; when it announces a public endpoint or Cloudflare
            // Quick Tunnel slug, the updater re-encodes the code and the UI swaps it in.
            let share_code_shared = Arc::new(Mutex::new(share_code));
            let cloudflare_proc: Arc<Mutex<Option<crate::net_transfer::tunnel::CloudflaredProcess>>> =
                Arc::new(Mutex::new(None));
            let cf_ready = Arc::new(AtomicBool::new(false));
            let bore_label = nat_options
                .bore_server
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(crate::net_transfer::tunnel::DEFAULT_BORE_SERVER)
                .to_string();
            if options.mode == ShareTransportMode::CloudflareTcp {
                let cf_proc_bg = Arc::clone(&cloudflare_proc);
                let cf_ready_bg = Arc::clone(&cf_ready);
                let cancel_cf = Arc::clone(&cancel);
                let code_cf = Arc::clone(&share_code_shared);
                let status_cf = Arc::clone(&on_status);
                let eps_cf = endpoints.clone();
                let bore_cancel_cf = nat_session.tunnel_token();
                let bore_label_cf = bore_label.clone();
                if crate::net_transfer::tunnel::find_cloudflared_binary().is_none() {
                    crate::platform::console::log_event(
                        "P2P-CF",
                        &format!("cloudflared not installed; using Bore relay fallback ({bore_label_cf})"),
                    );
                    on_status(ShareCodeEvent::RelayStatus {
                        requested_mode: "cloudflare".to_string(),
                        active_mode: format!("Bore ({bore_label_cf})"),
                        fallback_reason: Some("cloudflared_missing".to_string()),
                    });
                } else {
                    std::thread::spawn(move || {
                        match crate::net_transfer::tunnel::start_cloudflare_sender(port) {
                            Ok((proc, slug)) => {
                                if cancel_cf.load(Ordering::SeqCst) {
                                    drop(proc);
                                    return;
                                }
                                if let Ok(mut slot) = cf_proc_bg.lock() {
                                    *slot = Some(proc);
                                }
                                cf_ready_bg.store(true, Ordering::SeqCst);
                                if let Some(tok) = bore_cancel_cf {
                                    tok.cancel();
                                }
                                let cf_payload = ShareCodePayload {
                                    version: if session_secret.is_some() {
                                        SHARE_CODE_VERSION_V3
                                    } else {
                                        SHARE_CODE_VERSION_V2
                                    },
                                    mode: ShareTransportMode::CloudflareTcp,
                                    session_id,
                                    endpoints: eps_cf,
                                    tunnel_slug: Some(slug.clone()),
                                    session_secret,
                                };
                                if let Ok(code) = encode_share_code(&cf_payload) {
                                    if let Ok(mut slot) = code_cf.lock() {
                                        *slot = code.clone();
                                    }
                                    crate::platform::console::log_event(
                                        "P2P-CF",
                                        &format!("Cloudflare Quick Tunnel ready: {slug}.trycloudflare.com"),
                                    );
                                    status_cf(ShareCodeEvent::RelayStatus {
                                        requested_mode: "cloudflare".to_string(),
                                        active_mode: "Cloudflare Tunnel".to_string(),
                                        fallback_reason: None,
                                    });
                                    status_cf(ShareCodeEvent::SenderTunnelReady {
                                        endpoint: SocketAddrV4::new(Ipv4Addr::LOCALHOST, port),
                                        share_code: code,
                                    });
                                }
                            }
                            Err(err) => {
                                crate::platform::console::log_event(
                                    "P2P-CF",
                                    &format!("Cloudflare Tunnel unavailable ({err}); using Bore relay fallback"),
                                );
                                status_cf(ShareCodeEvent::RelayStatus {
                                    requested_mode: "cloudflare".to_string(),
                                    active_mode: format!("Bore ({bore_label_cf})"),
                                    fallback_reason: Some(err),
                                });
                            }
                        }
                    });
                }
            } else {
                on_status(ShareCodeEvent::RelayStatus {
                    requested_mode: "bore".to_string(),
                    active_mode: format!("Bore ({bore_label})"),
                    fallback_reason: None,
                });
            }
            // Dedicated HTTP Quick Tunnel for the browser QR. The share-code tunnel above is a raw
            // TCP service (used by the app through `cloudflared access tcp`), which a phone browser
            // cannot use; this one points at the same-port HTTP fallback. Failure is non-fatal.
            if crate::net_transfer::tunnel::find_cloudflared_binary().is_some() {
                let browser_proc_bg = Arc::clone(&browser_proc);
                let browser_slug_bg = Arc::clone(&browser_slug_shared);
                let cancel_browser = Arc::clone(&cancel);
                let status_browser = Arc::clone(&on_status);
                std::thread::spawn(move || {
                    match crate::net_transfer::tunnel::start_cloudflare_http_sender(port) {
                        Ok((proc, slug)) => {
                            if cancel_browser.load(Ordering::SeqCst) {
                                drop(proc);
                                return;
                            }
                            // Wait briefly for Cloudflare's public DNS record (`<slug>.trycloudflare.com`)
                            // to propagate before exposing the QR/link so browsers do not cache NXDOMAIN.
                            let dns_target = format!("{slug}.trycloudflare.com:443");
                            let dns_deadline = Instant::now() + Duration::from_secs(12);
                            while Instant::now() < dns_deadline {
                                if cancel_browser.load(Ordering::SeqCst) {
                                    drop(proc);
                                    return;
                                }
                                if std::net::ToSocketAddrs::to_socket_addrs(&dns_target.as_str())
                                    .is_ok_and(|mut it| it.next().is_some())
                                {
                                    break;
                                }
                                std::thread::sleep(Duration::from_millis(400));
                            }
                            if cancel_browser.load(Ordering::SeqCst) {
                                drop(proc);
                                return;
                            }
                            if let Ok(mut slot) = browser_proc_bg.lock() {
                                *slot = Some(proc);
                            }
                            if let Ok(mut slot) = browser_slug_bg.lock() {
                                *slot = Some(slug.clone());
                            }
                            crate::platform::console::log_event(
                                "P2P-CF",
                                &format!("browser HTTP tunnel ready: {slug}.trycloudflare.com"),
                            );
                            // Let the open dialog upgrade its QR to the browser-safe HTTPS URL.
                            status_browser(ShareCodeEvent::BrowserUrlReady);
                        }
                        Err(err) => crate::platform::console::log_event(
                            "P2P-CF",
                            &format!("browser HTTP tunnel unavailable ({err}); QR uses relay/verified URL"),
                        ),
                    }
                });
            }
            if let Some(tunnel_rx) = nat_session.take_tunnel_rx() {
                spawn_tunnel_code_updater(
                    tunnel_rx,
                    endpoints.clone(),
                    ShareTransportMode::Tcp,
                    session_id,
                    session_secret,
                    Arc::clone(&share_code_shared),
                    Arc::clone(&cf_ready),
                    Arc::clone(&relay_endpoint_shared),
                    Arc::clone(&on_status),
                );
            }
            let tunnel_token = nat_session.tunnel_token();
            let claimed = Arc::new(Mutex::new(None::<String>));
            let active = Arc::new(AtomicBool::new(false));
            let peer_reset = Arc::new(AtomicBool::new(false));
            let state_bg = Arc::clone(&state);
            let cancel_bg = Arc::clone(&cancel);
            let on_status_bg = Arc::clone(&on_status);
            let peer_reset_bg = Arc::clone(&peer_reset);
            let cf_proc_worker = Arc::clone(&cloudflare_proc);
            let skip_cache_worker = Arc::clone(&skip_build_caches);
            let wave_max_worker = Arc::clone(&wave_max_files);
            let receive_dir_worker = Arc::clone(&receive_dir);
            let shared_paths_worker = Arc::clone(&shared_paths);
            let visitors = Arc::new(crate::net_transfer::http_fallback::ShareVisitorRegistry::default());
            let visitors_worker = Arc::clone(&visitors);
            let mode_worker = local_transport_mode.clone();
            let sha256_worker = lan_cfg.sha256_verify;
            std::thread::spawn(move || {
                run_persistent_tcp_worker(
                    listener,
                    session_id,
                    session_secret,
                    batch_rx,
                    clipboard_rx,
                    state_bg,
                    cancel_bg,
                    claimed,
                    active,
                    peer_reset_bg,
                    skip_cache_worker,
                    wave_max_worker,
                    tunnel_token,
                    cf_proc_worker,
                    on_status_bg,
                    receive_dir_worker,
                    mode_worker,
                    sha256_worker,
                    shared_paths_worker,
                    visitors_worker,
                );
            });
            Ok(WanShareSenderHandle {
                share_code: share_code_shared,
                mode: options.mode,
                session_id,
                port,
                wan_port: inbound.map(|endpoint| endpoint.port()),
                wan_ip: inbound.map(|endpoint| *endpoint.ip()),
                lan_ip: nat.lan_ip,
                nat,
                endpoints,
                cancel,
                batch_tx,
                state,
                peer_reset,
                nat_session: Some(nat_session),
                cloudflare_proc,
                skip_build_caches,
                browser_slug: browser_slug_shared,
                browser_proc,
                relay_endpoint: relay_endpoint_shared,
                e2ee_enabled: session_secret.is_some(),
                wave_max_files,
                clipboard_tx,
                receive_dir: Arc::clone(&receive_dir),
                shared_paths,
                visitors,
            })
        }
        ShareTransportMode::Udp => {
            let (socket, port) = match options.fixed_port {
                Some(port) => bind_fixed_udp(port)?,
                None if options.use_firewall_port_range => {
                    crate::net_transfer::discovery::bind_dynamic_udp_listener_range(
                        crate::net_transfer::discovery::DEFAULT_LAN_PORT,
                        crate::net_transfer::discovery::MAX_LAN_PORT,
                    )?
                }
                None => bind_ephemeral_udp()?,
            };
            let nat_session = NatSession::open(port, true, &nat_options);
            // UDP never advertises the TCP relay: the receiving side dials TCP only for it.
            let outcome = nat_session.outcome().clone();
            let endpoints = outcome.candidates.clone();
            if endpoints.is_empty() {
                return Err(
                    "無法取得任何可連線端點（沒有區網/VPN 位址，也無法開埠）；請確認網路或使用 VPN。"
                        .to_string(),
                );
            }
            for warning in &outcome.warnings {
                crate::platform::console::log_event("P2P-NAT", warning);
            }
            let nat = outcome.report;
            let inbound = outcome.inbound;
            let in_firewall_range = (crate::net_transfer::discovery::DEFAULT_LAN_PORT
                ..=crate::net_transfer::discovery::MAX_LAN_PORT)
                .contains(&port);
            let payload = ShareCodePayload {
                version: SHARE_CODE_VERSION,
                mode: ShareTransportMode::Udp,
                session_id,
                endpoints: endpoints.clone(),
                tunnel_slug: None,
                session_secret: None,
            };
            let share_code = Arc::new(Mutex::new(encode_share_code(&payload)?));
            on_status(ShareCodeEvent::SenderMapping {
                mapped: nat.mapped,
                verified: nat.mapping_verified,
                method: nat.method,
                port,
                external_port: nat.external_port,
                wan_ip: inbound.map(|endpoint| *endpoint.ip()),
                lan_ip: nat.lan_ip,
                in_firewall_range,
            });
            if nat.cgnat {
                on_status(ShareCodeEvent::SenderCgnat);
            }
            let state_bg = Arc::clone(&state);
            let cancel_bg = Arc::clone(&cancel);
            std::thread::spawn(move || {
                run_persistent_udp_worker(
                    socket,
                    session_id,
                    batch_rx,
                    lan_cfg,
                    state_bg,
                    cancel_bg,
                    Arc::clone(&on_status),
                );
            });
            Ok(WanShareSenderHandle {
                share_code,
                mode: ShareTransportMode::Udp,
                session_id,
                port,
                wan_port: inbound.map(|endpoint| endpoint.port()),
                wan_ip: inbound.map(|endpoint| *endpoint.ip()),
                lan_ip: nat.lan_ip,
                nat,
                endpoints,
                cancel,
                batch_tx,
                state,
                peer_reset: Arc::new(AtomicBool::new(false)),
                nat_session: Some(nat_session),
                cloudflare_proc: Arc::new(Mutex::new(None)),
                skip_build_caches,
                browser_slug: browser_slug_shared,
                browser_proc,
                relay_endpoint: relay_endpoint_shared,
                e2ee_enabled: false,
                wave_max_files,
                clipboard_tx,
                receive_dir: Arc::clone(&receive_dir),
                shared_paths: Arc::new(Mutex::new(Vec::new())),
                visitors: Arc::new(crate::net_transfer::http_fallback::ShareVisitorRegistry::default()),
            })
        }
    }
}

/// WAN entry point: binds the configured fixed share-code port and opens a persistent session.
///
/// 1. Binds exactly `share_code_port` (no silent fallback: the router forward must stay valid),
/// 2. Runs the 3-tier exposure pipeline (PCP/NAT-PMP → UPnP → STUN → optional raw-TCP tunnel),
/// 3. Encodes the candidates with the existing `ShareCodePayload` (unchanged wire format),
/// 4. Keeps the session open until `cancel`/`stop`, refreshing the mapping before it expires and
///    accepting a friend at any time — even before any file is queued.
pub fn start_wan_persistent_share_sender(
    mode: ShareTransportMode,
    initial_paths: Vec<PathBuf>,
    lan_cfg: LanTransferConfig,
    share_code_port: u16,
    on_status: impl Fn(ShareCodeEvent) + Send + Sync + 'static,
) -> Result<WanShareSenderHandle, String> {
    start_wan_persistent_share_sender_with_relay(
        mode,
        None,
        initial_paths,
        lan_cfg,
        share_code_port,
        on_status,
    )
}

/// WAN entry point honoring Settings' `lan_relay_mode` (`CloudflareTcp` vs `Tcp`/Bore) and
/// `lan_relay_server` (custom Bore relay host).
pub fn start_wan_persistent_share_sender_with_relay(
    mode: ShareTransportMode,
    bore_server: Option<String>,
    initial_paths: Vec<PathBuf>,
    lan_cfg: LanTransferConfig,
    share_code_port: u16,
    on_status: impl Fn(ShareCodeEvent) + Send + Sync + 'static,
) -> Result<WanShareSenderHandle, String> {
    let options = PersistentSenderOptions {
        mode,
        advertise_ips: Vec::new(),
        use_firewall_port_range: true,
        enable_nat: true,
        fixed_port: Some(share_code_port),
    };
    start_persistent_share_sender_inner(
        options,
        bore_server,
        initial_paths,
        lan_cfg,
        true,
        Arc::new(on_status),
    )
}

/// Merges a newly assigned relay endpoint into the code endpoints (relay first), keeping at most 3.
fn merge_tunnel_endpoint(
    endpoints: &[SocketAddrV4],
    tunnel: SocketAddrV4,
) -> Vec<SocketAddrV4> {
    let mut out = Vec::with_capacity(3);
    out.push(tunnel);
    for endpoint in endpoints {
        if out.len() >= 3 {
            break;
        }
        if !out.contains(endpoint) {
            out.push(*endpoint);
        }
    }
    out
}

/// Re-encodes the session code in the background when the relay announces its public endpoint.
///
/// The initial code is returned before this thread starts, so the user can share it immediately;
/// when the relay is ready the code (and the open dialog) updates to include `bore.pub:<port>`.
#[allow(clippy::too_many_arguments)]
fn spawn_tunnel_code_updater(
    tunnel_rx: std::sync::mpsc::Receiver<SocketAddrV4>,
    initial_endpoints: Vec<SocketAddrV4>,
    mode: ShareTransportMode,
    session_id: u32,
    session_secret: Option<[u8; SESSION_SECRET_LEN]>,
    share_code: Arc<Mutex<String>>,
    superseded_by_cloudflare: Arc<AtomicBool>,
    relay_endpoint: Arc<Mutex<Option<SocketAddrV4>>>,
    on_status: Arc<dyn Fn(ShareCodeEvent) + Send + Sync>,
) {
    std::thread::spawn(move || {
        let mut endpoints = initial_endpoints;
        while let Ok(endpoint) = tunnel_rx.recv() {
            // Record the relay endpoint even when Cloudflare already serves the app peers: the
            // browser QR can still use this plain-HTTP relay path.
            if let Ok(mut slot) = relay_endpoint.lock() {
                *slot = Some(endpoint);
            }
            if superseded_by_cloudflare.load(Ordering::SeqCst) {
                continue;
            }
            endpoints = merge_tunnel_endpoint(&endpoints, endpoint);
            let payload = ShareCodePayload {
                version: if session_secret.is_some() {
                    SHARE_CODE_VERSION_V3
                } else {
                    SHARE_CODE_VERSION
                },
                mode,
                session_id,
                endpoints: endpoints.clone(),
                tunnel_slug: None,
                session_secret,
            };
            let Ok(code) = encode_share_code(&payload) else {
                continue;
            };
            if let Ok(mut slot) = share_code.lock() {
                *slot = code.clone();
            }
            on_status(ShareCodeEvent::SenderTunnelReady {
                endpoint,
                share_code: code,
            });
        }
    });
}

struct ActiveSessionGuard(Arc<AtomicBool>);

impl Drop for ActiveSessionGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// Releases the per-session peer claim when this connection ends, so a receiver that reconnects
/// (or a new receiver entering the same code) can use the code again. Concurrent duplicates are
/// still rejected by the `active` guard while the first connection is being served.
struct ClaimReleaseGuard {
    claimed: Arc<Mutex<Option<String>>>,
    client: String,
}

impl Drop for ClaimReleaseGuard {
    fn drop(&mut self) {
        if let Ok(mut slot) = self.claimed.lock() {
            if slot.as_deref() == Some(self.client.as_str()) {
                *slot = None;
            }
        }
    }
}

/// RAII guard that releases `active` and clears the active `v3` session channels when the
/// background `sc-v3-session` thread finishes.
struct V3SessionCleanupGuard {
    active: Arc<AtomicBool>,
    data_tx: Arc<Mutex<Option<mpsc::Sender<crate::net_transfer::v3_session::AcceptedDataStream>>>>,
    clip_tx: Arc<
        Mutex<Option<mpsc::Sender<crate::net_transfer::clipboard_portal::ClipboardPayload>>>,
    >,
    batch_tx: Arc<Mutex<Option<mpsc::Sender<Vec<PathBuf>>>>>,
    duplex_live: Arc<AtomicBool>,
}

impl Drop for V3SessionCleanupGuard {
    fn drop(&mut self) {
        self.duplex_live.store(false, Ordering::SeqCst);
        if let Ok(mut slot) = self.batch_tx.lock() {
            *slot = None;
        }
        if let Ok(mut slot) = self.data_tx.lock() {
            *slot = None;
        }
        if let Ok(mut slot) = self.clip_tx.lock() {
            *slot = None;
        }
        self.active.store(false, Ordering::SeqCst);
    }
}

#[allow(clippy::too_many_arguments)]
fn run_persistent_tcp_worker(
    listener: TcpListener,
    session_id: u32,
    session_secret: Option<[u8; SESSION_SECRET_LEN]>,
    batch_rx: mpsc::Receiver<Vec<PathBuf>>,
    clipboard_rx: mpsc::Receiver<crate::net_transfer::clipboard_portal::ClipboardPayload>,
    state: Arc<Mutex<ShareSessionState>>,
    cancel: Arc<AtomicBool>,
    claimed: Arc<Mutex<Option<String>>>,
    active: Arc<AtomicBool>,
    peer_reset: Arc<AtomicBool>,
    skip_build_caches: Arc<AtomicBool>,
    wave_max_files: Arc<AtomicUsize>,
    tunnel_cancel: Option<CancellationToken>,
    cloudflare_proc: Arc<Mutex<Option<crate::net_transfer::tunnel::CloudflaredProcess>>>,
    on_status: Arc<dyn Fn(ShareCodeEvent) + Send + Sync>,
    receive_dir: Arc<Mutex<PathBuf>>,
    local_mode: String,
    sha256_verify: bool,
    shared_paths: Arc<Mutex<Vec<PathBuf>>>,
    visitors: Arc<crate::net_transfer::http_fallback::ShareVisitorRegistry>,
) {
    let _ = listener.set_nonblocking(true);
    // Shared queue for the next batch. The UI appends through `batch_rx`; the accept loop moves
    // them here, and only the session that actually starts a batch empties this queue. Anything
    // queued while a batch is streaming therefore stays queued for the next session instead of
    // being lost with the finishing session's private channel.
    let pending_paths: Arc<Mutex<Vec<PathBuf>>> = Arc::new(Mutex::new(Vec::new()));
    let mut waiting_announced = false;
    // Stage-1 (180s unconnected) & Stage-2 (600s connected idle) two-stage auto-close watchdog.
    let watchdog = Arc::new(AutoCloseWatchdog::default());
    let mut last_countdown_emit = Instant::now() - Duration::from_secs(10);
    // Pre-auth brute-force protection: ban scanning IPs after 3 failed handshakes (loopback,
    // private, link-local and CGNAT/Tailscale peers exempt so a legit retrying friend is never
    // locked out).
    let ip_bans = Arc::new(IpBanTracker::for_share_listener(MAX_AUTH_FAILURES_PER_IP));

    // Channels bridging the non-blocking accept loop with an active spawned `v3` E2EE session
    // so secondary `SCW2` parallel data sockets are accepted concurrently without blocking!
    let active_v3_data_tx: Arc<
        Mutex<Option<mpsc::Sender<crate::net_transfer::v3_session::AcceptedDataStream>>>,
    > = Arc::new(Mutex::new(None));
    let active_v3_clip_tx: Arc<
        Mutex<Option<mpsc::Sender<crate::net_transfer::clipboard_portal::ClipboardPayload>>>,
    > = Arc::new(Mutex::new(None));
    // Single full-duplex stream: outbound batches go straight into the live duplex session.
    let active_v3_batch_tx: Arc<Mutex<Option<mpsc::Sender<Vec<PathBuf>>>>> =
        Arc::new(Mutex::new(None));
    let duplex_live = Arc::new(AtomicBool::new(false));
    // Always negotiate Single Full-Duplex on encrypted WAN Share Code v3 sessions when both peers
    // support it (transparently falls back to legacy 1-way only for older SuperCopy builds).
    let local_duplex = true;
    // Cap concurrent HTTP fallback worker threads to prevent unbounded thread spawning.
    let active_http_workers = Arc::new(AtomicUsize::new(0));
    const MAX_HTTP_FALLBACK_WORKERS: usize = 32;

    loop {
        let wd_status = watchdog.evaluate();
        if cancel.load(Ordering::Relaxed) || wd_status == AutoCloseStatus::ExpiredUnconnected {
            if let Some(tok) = tunnel_cancel.as_ref() {
                tok.cancel();
            }
            if let Ok(mut guard) = cloudflare_proc.lock() {
                *guard = None;
            }
            set_session_state(&state, ShareSessionState::Cancelled);
            on_status(ShareCodeEvent::Stopped);
            return;
        }
        if let AutoCloseStatus::Active {
            connected: false,
            remaining_secs,
        } = wd_status
        {
            // 1 Hz so the modal countdown ticks 03:00, 02:59, 02:58… (it used to jump every 5 s).
            if last_countdown_emit.elapsed() >= Duration::from_secs(1) {
                on_status(ShareCodeEvent::AutoCloseCountdown { remaining_secs });
                last_countdown_emit = Instant::now();
            }
        }
        while let Ok(paths) = batch_rx.try_recv() {
            if !paths.is_empty() {
                if let Ok(mut queue) = pending_paths.lock() {
                    queue.extend(paths.clone());
                }
                if let Ok(mut all) = shared_paths.lock() {
                    for p in paths {
                        if !all.contains(&p) {
                            all.push(p);
                        }
                    }
                }
            }
        }
        if duplex_live.load(Ordering::Acquire) {
            let tx_opt = active_v3_batch_tx.lock().ok().and_then(|s| s.clone());
            if let Some(tx) = tx_opt {
                let drained = pending_paths
                    .lock()
                    .map(|mut q| std::mem::take(&mut *q))
                    .unwrap_or_default();
                if !drained.is_empty() {
                    if let Err(back) = tx.send(drained) {
                        if let Ok(mut q) = pending_paths.lock() {
                            q.extend(back.0);
                        }
                    }
                }
            }
        }
        while let Ok(clip) = clipboard_rx.try_recv() {
            if let Ok(slot) = active_v3_clip_tx.lock() {
                if let Some(tx) = slot.as_ref() {
                    let _ = tx.send(clip);
                }
            }
        }
        if !waiting_announced && !active.load(Ordering::Acquire) {
            on_status(ShareCodeEvent::SenderWaitingForPeer);
            waiting_announced = true;
        }
        match listener.accept() {
            Ok((mut stream, peer)) => {
                // Silent drop for banned or host-blocked non-loopback IPs. Loopback sockets
                // (Cloudflare Quick Tunnel / Bore relay) pass through so `http_fallback` can
                // extract `CF-Connecting-IP` and return a clean 403 Forbidden HTML page.
                let peer_ip_str = peer.ip().to_string();
                if ip_bans.is_banned(peer.ip())
                    || (!peer.ip().is_loopback() && visitors.is_blocked(&peer_ip_str))
                {
                    drop(stream);
                    continue;
                }
                let _ = stream.set_nonblocking(false);

                // Non-blocking multi-stream v3 E2EE dispatch: keeps accept loop alive for SCW2!
                if let Some(secret) = session_secret {
                    let _ = stream.set_nodelay(true);
                    let _ = stream.set_read_timeout(Some(DEFAULT_SERVER_HANDSHAKE_TIMEOUT));
                    let _ = stream.set_write_timeout(Some(DEFAULT_SERVER_HANDSHAKE_TIMEOUT));
                    let mut prefix = [0u8; 4];
                    // Retry briefly if a proxy (e.g. cloudflared) delivers the first TCP segment
                    // with fewer than 4 bytes so HTTP/1.1 browser requests never get dropped.
                    let mut n = 0usize;
                    let peek_deadline = Instant::now() + Duration::from_millis(600);
                    while Instant::now() < peek_deadline {
                        match stream.peek(&mut prefix) {
                            Ok(got) if got >= 4 => {
                                n = 4;
                                break;
                            }
                            Ok(0) => break,
                            Ok(got) => {
                                n = got;
                                std::thread::sleep(Duration::from_millis(5));
                            }
                            Err(e)
                                if e.kind() == std::io::ErrorKind::WouldBlock
                                    || e.kind() == std::io::ErrorKind::Interrupted =>
                            {
                                std::thread::sleep(Duration::from_millis(5));
                            }
                            Err(_) => break,
                        }
                    }
                    if n == 4
                        && crate::net_transfer::http_fallback::is_http_request_prefix(&prefix)
                    {
                        // Browser index/downloads list every path shared in this session, not just
                        // the batch currently waiting for an app peer (which a browser never claims).
                        let shared_snapshot =
                            shared_paths.lock().map(|paths| paths.clone()).unwrap_or_default();
                        let shared_files = collect_manifest_files(&shared_snapshot)
                            .ok()
                            .map(|(pairs, _)| pairs)
                            .unwrap_or_default();
                        let visitors_bg = Arc::clone(&visitors);
                        let ip_bg = peer_ip_str.clone();
                        let cancel_http = Arc::clone(&cancel);
                        let workers_bg = Arc::clone(&active_http_workers);
                        if workers_bg.fetch_add(1, Ordering::SeqCst) >= MAX_HTTP_FALLBACK_WORKERS {
                            workers_bg.fetch_sub(1, Ordering::SeqCst);
                            drop(stream);
                            continue;
                        }
                        let _ = std::thread::spawn(move || {
                            let _ = crate::net_transfer::http_fallback::serve_http_fallback_request_full(
                                &mut stream,
                                &shared_files,
                                Some(&ip_bg),
                                Some(&visitors_bg),
                                Some(&cancel_http),
                            );
                            let _ = stream.shutdown(Shutdown::Both);
                            workers_bg.fetch_sub(1, Ordering::SeqCst);
                        });
                        continue;
                    }
                    if n == 4 && &prefix == crate::net_transfer::v3_session::DATA_STREAM_MAGIC {
                        visitors.record(
                            &peer_ip_str,
                            "",
                            crate::net_transfer::http_fallback::ShareVisitorState::P2pPeer,
                        );
                        let tx_opt = active_v3_data_tx.lock().ok().and_then(|s| s.clone());
                        if let Some(data_tx) = tx_opt {
                            let bans_bg = Arc::clone(&ip_bans);
                            let peer_ip = peer.ip();
                            let _ = std::thread::Builder::new()
                                .name("sc-v3-data-auth".into())
                                .spawn(move || {
                                    match crate::net_transfer::v3_session::accept_v3_data_stream_codec(
                                        &mut stream,
                                        session_id,
                                        &secret,
                                    ) {
                                        Ok((sid, codec)) => {
                                            bans_bg.record_success(peer_ip);
                                            let _ = data_tx.send((sid, stream, codec));
                                        }
                                        Err(_) => {
                                            bans_bg.record_failure(peer_ip);
                                        }
                                    }
                                });
                        } else {
                            drop(stream);
                        }
                        continue;
                    }
                    if n == 4 && &prefix == crate::net_transfer::wan_crypto::HANDSHAKE_MAGIC {
                        if active
                            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                            .is_err()
                        {
                            drop(stream);
                            continue;
                        }
                        // Clear any stale peer_reset requested while no peer was connected.
                        peer_reset.store(false, Ordering::SeqCst);
                        let mut codec = match crate::net_transfer::v3_session::accept_v3_host_codec(
                            &mut stream,
                            session_id,
                            &secret,
                        ) {
                            Ok(c) => {
                                ip_bans.record_success(peer.ip());
                                c
                            }
                            Err(_) => {
                                active.store(false, Ordering::SeqCst);
                                ip_bans.record_failure(peer.ip());
                                continue;
                            }
                        };
                        waiting_announced = false;
                        // Direct peer teardown of Bore / Cloudflare relay
                        let direct = !peer.ip().is_loopback();
                        if direct {
                            if let Some(token) = tunnel_cancel.as_ref() {
                                token.cancel();
                            }
                            if let Ok(mut cf_slot) = cloudflare_proc.lock() {
                                if cf_slot.take().is_some() {
                                    crate::platform::console::log_event(
                                        "P2P-CF",
                                        "direct v3 peer connected; cloudflared Job Object terminated",
                                    );
                                }
                            }
                        }
                        let (data_tx, data_rx) = mpsc::channel();
                        let (sclip_tx, sclip_rx) = mpsc::channel();
                        if let Ok(mut slot) = active_v3_data_tx.lock() {
                            *slot = Some(data_tx);
                        }
                        if let Ok(mut slot) = active_v3_clip_tx.lock() {
                            *slot = Some(sclip_tx);
                        }
                        let (dbatch_tx, dbatch_rx) = mpsc::channel::<Vec<PathBuf>>();
                        if local_duplex {
                            if let Ok(mut slot) = active_v3_batch_tx.lock() {
                                *slot = Some(dbatch_tx.clone());
                            }
                        }
                        let cleanup = V3SessionCleanupGuard {
                            active: Arc::clone(&active),
                            data_tx: Arc::clone(&active_v3_data_tx),
                            clip_tx: Arc::clone(&active_v3_clip_tx),
                            batch_tx: Arc::clone(&active_v3_batch_tx),
                            duplex_live: Arc::clone(&duplex_live),
                        };
                        let live_s = Arc::clone(&duplex_live);
                        let recv_dir = receive_dir
                            .lock()
                            .map(|d| d.clone())
                            .unwrap_or_else(|_| default_share_receive_dir());
                        let _ = std::fs::create_dir_all(&recv_dir);
                        let mode_s = local_mode.clone();
                        let state_s = Arc::clone(&state);
                        let cancel_s = Arc::clone(&cancel);
                        let reset_s = Arc::clone(&peer_reset);
                        let skip_s = Arc::clone(&skip_build_caches);
                        let wd_s = Arc::clone(&watchdog);
                        let status_s = Arc::clone(&on_status);
                        let pending_s = Arc::clone(&pending_paths);
                        let wave_limit = wave_max_files.load(Ordering::Relaxed);
                        let _ = std::thread::Builder::new()
                            .name("sc-v3-session".into())
                            .spawn(move || {
                                let _guard = cleanup;
                                if local_duplex {
                                    crate::net_transfer::v3_session::serve_v3_encrypted_peer_duplex(
                                        stream,
                                        codec,
                                        session_id,
                                        &pending_s,
                                        &data_rx,
                                        sclip_rx,
                                        true,
                                        sha256_verify,
                                        &mode_s,
                                        recv_dir,
                                        dbatch_rx,
                                        &dbatch_tx,
                                        &live_s,
                                        &state_s,
                                        &cancel_s,
                                        &reset_s,
                                        &skip_s,
                                        wd_s,
                                        wave_limit,
                                        status_s,
                                    );
                                } else {
                                    drop(dbatch_rx);
                                    crate::net_transfer::v3_session::serve_v3_encrypted_peer(
                                        &mut stream,
                                        &mut codec,
                                        session_id,
                                        &pending_s,
                                        &data_rx,
                                        Some(&sclip_rx),
                                        &state_s,
                                        &cancel_s,
                                        &reset_s,
                                        &skip_s,
                                        &wd_s,
                                        wave_limit,
                                        status_s.as_ref(),
                                    );
                                }
                            });
                        continue;
                    }
                    // Anything else (including plaintext v1 frames) -> silent drop + IP strike.
                    ip_bans.record_failure(peer.ip());
                    drop(stream);
                    continue;
                }

                waiting_announced = false;
                serve_persistent_tcp_peer(
                    &mut stream,
                    peer.ip(),
                    session_id,
                    &pending_paths,
                    &batch_rx,
                    &state,
                    &cancel,
                    on_status.as_ref(),
                    &claimed,
                    &active,
                    &peer_reset,
                    tunnel_cancel.as_ref(),
                    &cloudflare_proc,
                    &watchdog,
                    &ip_bans,
                    &visitors,
                );
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::ConnectionReset
                    || e.kind() == std::io::ErrorKind::ConnectionAborted
                    || e.kind() == std::io::ErrorKind::Interrupted =>
            {
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(e) => {
                set_session_state(&state, ShareSessionState::Cancelled);
                on_status(ShareCodeEvent::Failed {
                    kind: classify_failure(&e.to_string()),
                    detail: format!("Share listener error: {e}"),
                });
                return;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn serve_persistent_tcp_peer(
    stream: &mut TcpStream,
    peer_ip: std::net::IpAddr,
    session_id: u32,
    pending_paths: &Arc<Mutex<Vec<PathBuf>>>,
    batch_rx: &mpsc::Receiver<Vec<PathBuf>>,
    state: &Arc<Mutex<ShareSessionState>>,
    cancel: &Arc<AtomicBool>,
    on_status: &(dyn Fn(ShareCodeEvent) + Send + Sync),
    claimed: &Arc<Mutex<Option<String>>>,
    active: &Arc<AtomicBool>,
    peer_reset: &Arc<AtomicBool>,
    tunnel_cancel: Option<&CancellationToken>,
    cloudflare_proc: &Arc<Mutex<Option<crate::net_transfer::tunnel::CloudflaredProcess>>>,
    watchdog: &AutoCloseWatchdog,
    ip_bans: &IpBanTracker,
    visitors: &crate::net_transfer::http_fallback::ShareVisitorRegistry,
) {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(DEFAULT_SERVER_HANDSHAKE_TIMEOUT));
    let _ = stream.set_write_timeout(Some(DEFAULT_SERVER_HANDSHAKE_TIMEOUT));

    // Same-port HTTP browser fallback: peek the first 4 bytes so iPhone/iPad/Mac browsers
    // connecting via Cloudflare Tunnel or LAN receive a direct HTML download page without
    // triggering an IP auth failure strike.
    let mut peek_prefix = [0u8; 4];
    let peeked = stream.peek(&mut peek_prefix).unwrap_or(0);
    if peeked == 4 && crate::net_transfer::http_fallback::is_http_request_prefix(&peek_prefix) {
        let shared_snapshot = pending_paths
            .lock()
            .map(|paths| paths.clone())
            .unwrap_or_default();
        let shared_files = collect_manifest_files(&shared_snapshot)
            .ok()
            .map(|(pairs, _)| pairs)
            .unwrap_or_default();
        let peer_ip_s = peer_ip.to_string();
        let _ = crate::net_transfer::http_fallback::serve_http_fallback_request_with_registry(
            stream,
            &shared_files,
            Some(&peer_ip_s),
            Some(visitors),
        );
        let _ = stream.shutdown(Shutdown::Both);
        return;
    }

    let Ok((hdr, body)) = read_control_frame(stream) else {
        ip_bans.record_failure(peer_ip);
        return;
    };
    if hdr.msg_type != MsgType::HelloHandshake {
        ip_bans.record_failure(peer_ip);
        return;
    }
    let Ok(req) = ShareHandshakePayload::from_json(&String::from_utf8_lossy(&body)) else {
        ip_bans.record_failure(peer_ip);
        return;
    };
    if req.session_id != session_id || req.client_instance_id.is_empty() {
        ip_bans.record_failure(peer_ip);
        return;
    }
    ip_bans.record_success(peer_ip);
    visitors.record(
        &peer_ip.to_string(),
        "",
        crate::net_transfer::http_fallback::ShareVisitorState::P2pPeer,
    );
    let mut reject = |reason: &str| {
        let rejected = ShareHandshakePayload {
            session_id,
            client_instance_id: req.client_instance_id.clone(),
            accepted: false,
            reason: reason.to_string(),
        };
        let _ = write_control_frame(
            stream,
            MsgType::HelloHandshake,
            0,
            rejected.to_json().as_bytes(),
        );
    };

    // First-wins session lock: the first peer that passes the handshake owns this session for the
    // rest of its lifetime, and only one connection from that peer may be active at a time. A
    // receiver racing several endpoints therefore gets exactly one `accepted` reply; duplicates
    // are rejected immediately instead of being served in parallel.
    {
        let mut claimed_slot = match claimed.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        match claimed_slot.as_deref() {
            Some(locked) if locked != req.client_instance_id.as_str() => {
                drop(claimed_slot);
                reject("Session already claimed by another peer");
                return;
            }
            None => *claimed_slot = Some(req.client_instance_id.clone()),
            Some(_) => {}
        }
    }
    if active
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        reject("Session busy: another connection is active");
        return;
    }
    let _active_guard = ActiveSessionGuard(Arc::clone(active));
    let _claim_release = ClaimReleaseGuard {
        claimed: Arc::clone(claimed),
        client: req.client_instance_id.clone(),
    };

    let ack = ShareHandshakePayload {
        session_id,
        client_instance_id: req.client_instance_id.clone(),
        accepted: true,
        reason: String::new(),
    };
    if write_control_frame(stream, MsgType::HelloHandshake, 0, ack.to_json().as_bytes()).is_err() {
        return;
    }
    configure_tcp_stream(stream, 30);

    // A non-loopback peer reached us directly (LAN, Tailscale, or a manual forward), so any
    // background relay (Bore or Cloudflare Quick Tunnel) is no longer needed: tear it down now.
    let direct = stream
        .peer_addr()
        .map(|peer| !peer.ip().is_loopback())
        .unwrap_or(true);
    if direct {
        if let Some(token) = tunnel_cancel {
            token.cancel();
        }
        if let Ok(mut cf_slot) = cloudflare_proc.lock() {
            if cf_slot.take().is_some() {
                crate::platform::console::log_event(
                    "P2P-CF",
                    "direct peer connected; cloudflared Job Object terminated",
                );
            }
        }
        if tunnel_cancel.is_some() {
            crate::platform::console::log_event(
                "P2P-TUNNEL",
                "direct peer connected; background relay cancelled",
            );
        }
    }
    watchdog.mark_connected();
    on_status(ShareCodeEvent::SenderPeerConnected {
        peer_name: String::new(),
        peer_mode: "tcp".to_string(),
    });
    // Report a vanished peer once, so the sender UI leaves the connected/live state.
    let peer_end = PeerDisconnectGuard::new(on_status, cancel, peer_reset);

    let mut pending: Option<Vec<PathBuf>> = take_shared_pending(pending_paths);
    let empty_offer = empty_manifest_offer_bytes(session_id);
    let mut last_beacon = Instant::now() - PERSISTENT_BEACON_INTERVAL;
    loop {
        // The legacy session runs on the accept-loop thread (no separate session thread), so it
        // must drain the batch channel itself; otherwise files queued after the peer connected
        // sat unread until the session ended.
        while let Ok(paths) = batch_rx.try_recv() {
            if !paths.is_empty() {
                if let Ok(mut queue) = pending_paths.lock() {
                    queue.extend(paths);
                }
            }
        }
        if cancel.load(Ordering::Relaxed) || peer_reset.swap(false, Ordering::SeqCst) {
            peer_end.mark_local_stop();
            let _ = stream.set_write_timeout(Some(Duration::from_millis(250)));
            let _ = write_control_frame(stream, MsgType::SessionClose, 0, &[]);
            let _ = stream.shutdown(Shutdown::Both);
            return;
        }
        if pending.is_none() {
            pending = take_shared_pending(pending_paths);
        }
        if pending.is_none() {
            if watchdog.evaluate() == AutoCloseStatus::ExpiredConnectedIdle {
                peer_end.mark_local_stop();
                let _ = write_control_frame(stream, MsgType::SessionClose, 0, &[]);
                let _ = stream.shutdown(Shutdown::Both);
                cancel.store(true, Ordering::SeqCst);
                return;
            }
            if pending.is_none() {
                if last_beacon.elapsed() >= PERSISTENT_BEACON_INTERVAL {
                    if write_control_frame(stream, MsgType::ManifestOffer, 0, &empty_offer).is_err()
                    {
                        let _ = stream.shutdown(Shutdown::Both);
                        return;
                    }
                    // Application-level heartbeat: the receiver answers with SessionPong.
                    let _ = write_control_frame(stream, MsgType::SessionPing, 0, &[]);
                    on_status(ShareCodeEvent::SenderWaitingForFiles);
                    last_beacon = Instant::now();
                }
                // Detect a peer that vanished while we were waiting for a batch.
                let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
                let mut probe = [0u8; 1];
                match stream.peek(&mut probe) {
                    Ok(0) => {
                        let _ = stream.shutdown(Shutdown::Both);
                        return;
                    }
                    Ok(_) => {
                        // Consume a heartbeat/close frame instead of treating every byte as a
                        // vanished peer (the receiver sends SessionPong).
                        match read_control_frame(stream) {
                            Ok((hdr, _)) if hdr.msg_type == MsgType::SessionPong => {}
                            Ok((hdr, _)) if hdr.msg_type == MsgType::SessionClose => {
                                let _ = stream.shutdown(Shutdown::Both);
                                return;
                            }
                            Ok(_) => {}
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
        // Put a failed batch back at the front of the queue so a reconnect retries it instead of
        // silently dropping files the user already queued.
        let requeue_batch = |batch: &[PathBuf]| {
            if let Ok(mut queue) = pending_paths.lock() {
                let mut all = batch.to_vec();
                all.extend(std::mem::take(&mut *queue));
                *queue = all;
            }
        };
        let (file_pairs, total_bytes) = match collect_manifest_files(&paths) {
            Ok(v) => v,
            Err(e) => {
                on_status(ShareCodeEvent::SenderBatchFailed { detail: e });
                continue;
            }
        };
        let manifest = ManifestOffer {
            session_token: format!("{session_id:08x}"),
            sender_hostname: local_hostname(),
            sender_ip: String::new(),
            pin: String::new(),
            total_bytes,
            files: file_pairs.iter().map(|(e, _)| e.clone()).collect(),
            payload_is_dir: paths.iter().any(|path| path.is_dir()),
            transport_mode: "tcp".to_string(),
        };
        set_session_state(
            state,
            ShareSessionState::LockedAndTransferring {
                client_id: req.client_instance_id.clone(),
            },
        );
        if write_control_frame(stream, MsgType::ManifestOffer, 0, manifest.to_json().as_bytes())
            .is_err()
        {
            requeue_batch(&paths);
            let _ = stream.shutdown(Shutdown::Both);
            return;
        }
        let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
        let Ok((ahdr, abody)) = read_control_frame(stream) else {
            requeue_batch(&paths);
            let _ = stream.shutdown(Shutdown::Both);
            return;
        };
        if ahdr.msg_type != MsgType::ManifestAccept {
            requeue_batch(&paths);
            let _ = stream.shutdown(Shutdown::Both);
            return;
        }
        let Ok(accept) = ManifestAccept::from_json(&String::from_utf8_lossy(&abody)) else {
            let _ = stream.shutdown(Shutdown::Both);
            return;
        };
        let offset_map: HashMap<u32, u64> = accept
            .resume_offsets
            .into_iter()
            .map(|r| (r.file_id, r.offset))
            .collect();
        let mut bytes = 0u64;
        let mut streamed_now = 0u64;
        let batch_started = Instant::now();
        let mut last_emit = Instant::now() - Duration::from_millis(200);
        let batch_total = total_bytes.max(1);
        let mut failure: Option<String> = None;
        watchdog.set_transfer_active(true);
        for (entry, src_path) in &file_pairs {
            let off = offset_map
                .get(&entry.file_id)
                .copied()
                .unwrap_or(0)
                .min(entry.size);
            streamed_now += off;
            if off == entry.size && entry.size > 0 {
                bytes += entry.size;
                continue;
            }
            let current_name = entry.relative_path.clone();
            on_status(ShareCodeEvent::TransferProgress {
                sending: true,
                current_file: current_name.clone(),
                bytes_transferred: streamed_now.min(batch_total),
                total_bytes: batch_total,
                bytes_per_sec: 0,
                eta_seconds: 0,
            });
            let mut on_chunk = |delta: u64| {
                watchdog.record_activity();
                streamed_now += delta;
                if last_emit.elapsed() >= Duration::from_millis(100)
                    || streamed_now >= batch_total
                {
                    let elapsed = batch_started.elapsed().as_secs_f64().max(0.05);
                    let bps = (streamed_now as f64 / elapsed) as u64;
                    let left = batch_total.saturating_sub(streamed_now);
                    let eta = if bps > 0 { left / bps } else { 0 };
                    on_status(ShareCodeEvent::TransferProgress {
                        sending: true,
                        current_file: current_name.clone(),
                        bytes_transferred: streamed_now.min(batch_total),
                        total_bytes: batch_total,
                        bytes_per_sec: bps,
                        eta_seconds: eta,
                    });
                    last_emit = Instant::now();
                }
            };
            match send_file_over_tcp_frame(
                stream,
                entry.file_id,
                src_path,
                entry.size,
                off,
                cancel,
                &mut on_chunk,
            ) {
                Ok(_) => bytes += entry.size,
                Err(e) => {
                    failure = Some(e);
                    break;
                }
            }
        }
        watchdog.set_transfer_active(false);
        let _ = stream.shutdown(Shutdown::Both);
        if failure.is_some() && !cancel.load(Ordering::SeqCst) {
            requeue_batch(&paths);
        }
        match failure {
            None => {
                // One batch per connection is by design; closing afterwards is not a disconnect.
                peer_end.mark_batch_finished();
                on_status(ShareCodeEvent::SenderBatchDone { bytes })
            }
            // Keep the guard armed for failures so a peer that vanished mid-batch is reported as
            // disconnected after the failure event.
            Some(detail) => on_status(ShareCodeEvent::SenderBatchFailed { detail }),
        }
        set_session_state(state, ShareSessionState::WaitingForPeer);
        // One batch per connection: the receiver reconnects for the next batch.
        return;
    }
}

fn run_persistent_udp_worker(
    socket: UdpSocket,
    session_id: u32,
    batch_rx: mpsc::Receiver<Vec<PathBuf>>,
    lan_cfg: LanTransferConfig,
    state: Arc<Mutex<ShareSessionState>>,
    cancel: Arc<AtomicBool>,
    on_status: Arc<dyn Fn(ShareCodeEvent) + Send + Sync>,
) {
    let _ = socket.set_read_timeout(Some(Duration::from_millis(150)));
    let mut recv_buf = [0u8; 65_535];
    let mut pending: Option<Vec<PathBuf>> = None;
    let mut waiting_announced = false;
    let mut last_beacon = Instant::now() - PERSISTENT_BEACON_INTERVAL;
    loop {
        if cancel.load(Ordering::Relaxed) {
            set_session_state(&state, ShareSessionState::Cancelled);
            on_status(ShareCodeEvent::Stopped);
            return;
        }
        while let Ok(paths) = batch_rx.try_recv() {
            if !paths.is_empty() {
                pending.get_or_insert_with(Vec::new).extend(paths);
            }
        }
        if !waiting_announced {
            on_status(ShareCodeEvent::SenderWaitingForPeer);
            waiting_announced = true;
        }
        match socket.peek_from(&mut recv_buf) {
            Ok(_) => {}
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut
                    || e.kind() == std::io::ErrorKind::ConnectionReset
                    || e.kind() == std::io::ErrorKind::Interrupted
                    || e.raw_os_error() == Some(10054)
                    || e.raw_os_error() == Some(10040) =>
            {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
            Err(e) => {
                set_session_state(&state, ShareSessionState::Cancelled);
                on_status(ShareCodeEvent::Failed {
                    kind: classify_failure(&e.to_string()),
                    detail: format!("UDP share socket error: {e}"),
                });
                return;
            }
        }

        if let Some(paths) = pending.take() {
            let (file_pairs, total_bytes) = match collect_manifest_files(&paths) {
                Ok(v) => v,
                Err(e) => {
                    on_status(ShareCodeEvent::Failed {
                        kind: ShareFailureKind::Other,
                        detail: e,
                    });
                    continue;
                }
            };
            let Ok(sock_clone) = socket.try_clone() else {
                return;
            };
            on_status(ShareCodeEvent::SenderPeerConnected {
                peer_name: String::new(),
                peer_mode: "udp".to_string(),
            });
            let result = run_udp_share_sender(
                sock_clone,
                session_id,
                file_pairs,
                total_bytes,
                DEFAULT_GRACE_PERIOD,
                lan_cfg.clone(),
                Arc::clone(&state),
                Arc::clone(&cancel),
            );
            match result {
                Ok(bytes) => on_status(ShareCodeEvent::SenderBatchDone { bytes }),
                Err(e) => on_status(ShareCodeEvent::SenderBatchFailed { detail: e }),
            }
            set_session_state(&state, ShareSessionState::WaitingForPeer);
            waiting_announced = false;
            continue;
        }

        // No files queued yet: acknowledge the handshake and beacon "waiting" so the friend keeps
        // the session open instead of timing out.
        let Ok((n, peer)) = socket.recv_from(&mut recv_buf) else {
            continue;
        };
        let Ok((hdr, body)) = decode_udp_control_datagram(&recv_buf[..n]) else {
            continue;
        };
        if hdr.msg_type != MsgType::HelloHandshake {
            continue;
        }
        let Ok(req) = ShareHandshakePayload::from_json(&String::from_utf8_lossy(&body)) else {
            continue;
        };
        if req.session_id != session_id || req.client_instance_id.is_empty() {
            continue;
        }
        let ack = ShareHandshakePayload {
            session_id,
            client_instance_id: req.client_instance_id.clone(),
            accepted: true,
            reason: String::new(),
        };
        let ack_dgram =
            encode_udp_control_datagram(MsgType::HelloHandshake, 0, ack.to_json().as_bytes());
        let _ = socket.send_to(&ack_dgram, peer);
        if last_beacon.elapsed() >= PERSISTENT_BEACON_INTERVAL {
            let empty = empty_manifest_offer_bytes(session_id);
            let dgram = encode_udp_control_datagram(MsgType::ManifestOffer, 0, &empty);
            let _ = socket.send_to(&dgram, peer);
            on_status(ShareCodeEvent::SenderWaitingForFiles);
            last_beacon = Instant::now();
        }
    }
}

/// Persistent receiver loop: enters a `COPY-...` Share Code once and keeps receiving batches
/// from the paired sender until `cancel` is triggered (or the app closes).
///
/// Every attempt and failure is reported through `on_status`, so the UI can show why a connection
/// is not working instead of pretending the session is live.
pub fn receive_via_share_code_persistent(
    share_code: &str,
    dest_dir: &Path,
    lan_cfg: LanTransferConfig,
    cancel: Arc<AtomicBool>,
    on_status: impl Fn(ShareCodeEvent) + Send + Sync + 'static,
) -> Result<(), String> {
    receive_via_share_code_persistent_with_clipboard(
        share_code,
        dest_dir,
        lan_cfg,
        cancel,
        None,
        on_status,
    )
}

/// Same as [`receive_via_share_code_persistent`], with an optional outbound Cross-Network
/// Clipboard Portal channel so the receiver can also push text & lossless PNG screenshots back
/// to the host bidirectionally over the encrypted `v3` channel.
pub fn receive_via_share_code_persistent_with_clipboard(
    share_code: &str,
    dest_dir: &Path,
    lan_cfg: LanTransferConfig,
    cancel: Arc<AtomicBool>,
    outbound_clipboard_rx: Option<
        mpsc::Receiver<crate::net_transfer::clipboard_portal::ClipboardPayload>,
    >,
    on_status: impl Fn(ShareCodeEvent) + Send + Sync + 'static,
) -> Result<(), String> {
    receive_via_share_code_persistent_full(
        share_code,
        dest_dir,
        lan_cfg,
        cancel,
        outbound_clipboard_rx,
        None,
        on_status,
    )
}

/// Moves items from a long-lived shared receiver into a per-connection channel until the
/// connection ends (`stop`), so reconnect attempts keep reusing the caller's single channel.
fn spawn_channel_forwarder<T: Send + 'static>(
    shared: Arc<Mutex<mpsc::Receiver<T>>>,
    stop: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
) -> mpsc::Receiver<T> {
    let (tx, rx) = mpsc::channel();
    let _ = std::thread::Builder::new()
        .name("sc-duplex-fwd".into())
        .spawn(move || {
            while !stop.load(Ordering::Relaxed) && !cancel.load(Ordering::Relaxed) {
                let item = match shared.lock() {
                    Ok(guard) => guard.recv_timeout(Duration::from_millis(100)),
                    Err(_) => break,
                };
                match item {
                    Ok(value) => {
                        if tx.send(value).is_err() {
                            break;
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        });
    rx
}

/// One `v3` connection attempt that runs the **single full-duplex stream** when the host agrees
/// (`"duplex":1`), falling back to the legacy receiver inside `receive_v3_encrypted_stream_duplex`.
#[allow(clippy::too_many_arguments)]
fn receive_tcp_attempt_duplex(
    payload: &ShareCodePayload,
    dest_dir: &Path,
    cancel: &Arc<AtomicBool>,
    parallel_streams: usize,
    sha256_verify: bool,
    local_mode: &str,
    shared_batch: Option<&Arc<Mutex<mpsc::Receiver<Vec<PathBuf>>>>>,
    shared_clip: Option<
        &Arc<Mutex<mpsc::Receiver<crate::net_transfer::clipboard_portal::ClipboardPayload>>>,
    >,
    on_status: &Arc<dyn Fn(ShareCodeEvent) + Send + Sync>,
) -> Result<u64, String> {
    let secret = payload
        .session_secret
        .ok_or_else(|| "Full-duplex stream requires an encrypted v3 share code".to_string())?;
    let (stream, codec, winner) = race_tcp_connect_and_handshake_v3(
        &payload.endpoints,
        payload.session_id,
        &secret,
        DEFAULT_HANDSHAKE_RACE_TIMEOUT,
        cancel,
    )?;
    let stop = Arc::new(AtomicBool::new(false));
    let batch_rx = shared_batch
        .map(|shared| spawn_channel_forwarder(Arc::clone(shared), Arc::clone(&stop), Arc::clone(cancel)));
    let clip_rx = shared_clip
        .map(|shared| spawn_channel_forwarder(Arc::clone(shared), Arc::clone(&stop), Arc::clone(cancel)));
    let result = crate::net_transfer::v3_session::receive_v3_encrypted_stream_duplex(
        stream,
        codec,
        winner,
        payload.session_id,
        secret,
        parallel_streams,
        dest_dir,
        true,
        sha256_verify,
        local_mode,
        cancel,
        DEFAULT_PERSISTENT_IDLE_HOLD,
        batch_rx,
        clip_rx,
        Arc::clone(on_status),
    );
    stop.store(true, Ordering::SeqCst);
    result
}

/// Full persistent receiver: like [`receive_via_share_code_persistent_with_clipboard`], plus an
/// optional outbound batch channel so the receiving PC can **send files back** to the host over
/// the same single full-duplex encrypted stream (`lan_cfg.transport_mode == "duplex"`).
pub fn receive_via_share_code_persistent_full(
    share_code: &str,
    dest_dir: &Path,
    lan_cfg: LanTransferConfig,
    cancel: Arc<AtomicBool>,
    outbound_clipboard_rx: Option<
        mpsc::Receiver<crate::net_transfer::clipboard_portal::ClipboardPayload>,
    >,
    outbound_batch_rx: Option<mpsc::Receiver<Vec<PathBuf>>>,
    on_status: impl Fn(ShareCodeEvent) + Send + Sync + 'static,
) -> Result<(), String> {
    let on_status: Arc<dyn Fn(ShareCodeEvent) + Send + Sync> = Arc::new(on_status);
    let payload = match decode_share_code(share_code) {
        Ok(payload) => payload,
        Err(e) => {
            on_status(ShareCodeEvent::Failed {
                kind: ShareFailureKind::InvalidCode,
                detail: e.clone(),
            });
            return Err(e);
        }
    };
    // Always negotiate full-duplex on encrypted v3 WAN Share Code sessions regardless of the
    // local LAN TCP/UDP dropdown; drop `outbound_batch_rx` immediately on non-v3/UDP codes so the
    // UI never silently queues files into an unread channel.
    let duplex_local = payload.session_secret.is_some()
        && !matches!(payload.mode, ShareTransportMode::Udp);
    let shared_batch = if duplex_local {
        outbound_batch_rx.map(|rx| Arc::new(Mutex::new(rx)))
    } else {
        drop(outbound_batch_rx);
        None
    };
    let shared_clip = outbound_clipboard_rx.map(|rx| Arc::new(Mutex::new(rx)));
    if payload.endpoints.is_empty() && payload.tunnel_slug.is_none() {
        let message = "Share code contains no endpoint".to_string();
        on_status(ShareCodeEvent::Failed {
            kind: ShareFailureKind::NoEndpoints,
            detail: message.clone(),
        });
        return Err(message);
    }
    std::fs::create_dir_all(dest_dir)
        .map_err(|e| format!("Failed to create destination folder: {e}"))?;

    let client_id = generate_client_instance_id();
    let streams = lan_cfg.parallel_streams.clamp(1, 8) as usize;
    let tcp_attempt = |p: &ShareCodePayload, attempt: u32| -> Result<u64, String> {
        if duplex_local && p.session_secret.is_some() {
            receive_tcp_attempt_duplex(
                p,
                dest_dir,
                &cancel,
                streams,
                lan_cfg.sha256_verify,
                &lan_cfg.transport_mode,
                shared_batch.as_ref(),
                shared_clip.as_ref(),
                &on_status,
            )
        } else {
            let clip_guard = shared_clip.as_ref().and_then(|m| m.lock().ok());
            receive_tcp_attempt(
                p,
                dest_dir,
                &client_id,
                &cancel,
                streams,
                attempt,
                clip_guard.as_deref(),
                on_status.as_ref(),
            )
        }
    };
    let mut attempt: u32 = 0;
    let mut consecutive_refused: u32 = 0;
    let mut consecutive_failures: u32 = 0;
    while !cancel.load(Ordering::Relaxed) {
        attempt = attempt.saturating_add(1);
        on_status(ShareCodeEvent::Connecting {
            attempt,
            endpoints: payload.endpoints.len(),
        });
        let result = match payload.mode {
            ShareTransportMode::Tcp => tcp_attempt(&payload, attempt),
            ShareTransportMode::CloudflareTcp => {
                if crate::net_transfer::tunnel::find_cloudflared_binary().is_none() {
                    let detail = "cloudflared.exe not found on this PC (required for Cloudflare Tunnel share codes)".to_owned();
                    on_status(ShareCodeEvent::Failed {
                        kind: ShareFailureKind::CloudflaredMissing,
                        detail: detail.clone(),
                    });
                    return Err(detail);
                }
                if let Some(ref slug) = payload.tunnel_slug {
                    match crate::net_transfer::tunnel::start_cloudflare_receiver_bridge(slug) {
                        Ok((_bridge_guard, local_ep)) => {
                            let mut bridged = payload.clone();
                            bridged.mode = ShareTransportMode::Tcp;
                            bridged.endpoints.insert(0, local_ep);
                            tcp_attempt(&bridged, attempt)
                        }
                        Err(err) => Err(err),
                    }
                } else {
                    Err("Cloudflare share code missing tunnel hostname".to_owned())
                }
            }
            ShareTransportMode::Udp => receive_udp_attempt(
                &payload,
                dest_dir,
                &client_id,
                &lan_cfg,
                &cancel,
                attempt,
                on_status.as_ref(),
            ),
        };
        match result {
            Ok(bytes) => {
                consecutive_refused = 0;
                consecutive_failures = 0;
                // A duplex session reports its own per-batch completions; only legacy waves
                // emit the aggregate here.
                if !duplex_local || bytes > 0 {
                    on_status(ShareCodeEvent::BatchDone { bytes });
                }
                // Give the sender a moment, then reconnect for the next batch.
                for _ in 0..5 {
                    if cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
            Err(e) => {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                let kind = classify_failure(&e);
                if failure_is_terminal(kind, &e) {
                    on_status(ShareCodeEvent::Failed {
                        kind,
                        detail: e.clone(),
                    });
                    return Err(e);
                }
                consecutive_failures = consecutive_failures.saturating_add(1);
                if kind == ShareFailureKind::Refused {
                    consecutive_refused = consecutive_refused.saturating_add(1);
                } else {
                    consecutive_refused = 0;
                }
                if should_stop_after_consecutive_failure(
                    kind,
                    consecutive_refused,
                    consecutive_failures,
                ) {
                    let detail = format!("Source PC disconnected ({e})");
                    on_status(ShareCodeEvent::Failed {
                        kind,
                        detail: detail.clone(),
                    });
                    return Err(detail);
                }
                on_status(ShareCodeEvent::Retry {
                    attempt,
                    kind,
                    endpoints: describe_endpoints(&payload.endpoints),
                    detail: e,
                });
                for _ in 0..20 {
                    if cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
    }
    on_status(ShareCodeEvent::Stopped);
    Ok(())
}

#[cfg(test)]
mod tunnel_code_tests {
    use super::*;

    #[test]
    fn relay_endpoint_leads_the_code_and_keeps_three_endpoints() {
        let lan = SocketAddrV4::new(Ipv4Addr::new(192, 168, 5, 3), 53319);
        let stun = SocketAddrV4::new(Ipv4Addr::new(203, 0, 113, 5), 53319);
        let relay = SocketAddrV4::new(Ipv4Addr::new(45, 76, 1, 2), 44321);
        let merged = merge_tunnel_endpoint(&[lan, stun], relay);
        assert_eq!(merged, vec![relay, lan, stun]);

        // A repeated announcement must not duplicate the relay endpoint.
        assert_eq!(merge_tunnel_endpoint(&merged, relay), merged);

        // The payload supports three endpoints; the relay stays first and the tail is dropped.
        let fourth = SocketAddrV4::new(Ipv4Addr::new(198, 51, 100, 7), 53319);
        let merged = merge_tunnel_endpoint(&[relay, lan, stun, fourth], relay);
        assert_eq!(merged.len(), 3);
        assert_eq!(merged[0], relay);
    }

    #[test]
    fn clean_close_is_immediately_terminal_and_unclean_disconnects_are_bounded() {
        assert!(failure_is_terminal(
            ShareFailureKind::Other,
            "Sender closed the session"
        ));
        assert!(failure_is_terminal(
            ShareFailureKind::Other,
            "The sender closed the session"
        ));
        assert!(failure_is_terminal(
            ShareFailureKind::Other,
            "Sender closed the connection"
        ));
        assert!(!failure_is_terminal(
            ShareFailureKind::Timeout,
            "connect timed out"
        ));

        assert!(!should_stop_after_consecutive_failure(
            ShareFailureKind::Refused,
            2,
            2
        ));
        assert!(should_stop_after_consecutive_failure(
            ShareFailureKind::Refused,
            3,
            3
        ));
        assert!(!should_stop_after_consecutive_failure(
            ShareFailureKind::Timeout,
            0,
            4
        ));
        assert!(should_stop_after_consecutive_failure(
            ShareFailureKind::Timeout,
            0,
            5
        ));
    }
    #[test]
    fn browser_url_prefers_tunnel_then_relay_then_verified_wan_then_private() {
        use std::net::{Ipv4Addr, SocketAddrV4};
        let wan = Ipv4Addr::new(198, 51, 100, 7);
        let relay = SocketAddrV4::new(Ipv4Addr::new(203, 0, 113, 50), 41234);
        let lan = Ipv4Addr::new(192, 168, 5, 10);
        let endpoints = [SocketAddrV4::new(lan, 53315)];

        // 1. Dedicated Cloudflare HTTP tunnel wins.
        let (url, kind) = choose_browser_url(
            Some("brave-river-42"),
            Some(relay),
            Some(wan),
            40000,
            true,
            true,
            Some(lan),
            53315,
            &endpoints,
        )
        .expect("tunnel URL");
        assert_eq!(url, "https://brave-river-42.trycloudflare.com/");
        assert_eq!(kind, BrowserUrlKind::Tunnel);

        // 2. Bore relay next (plain HTTP over raw TCP works in a browser).
        let (url, kind) = choose_browser_url(
            None,
            Some(relay),
            Some(wan),
            40000,
            true,
            true,
            Some(lan),
            53315,
            &endpoints,
        )
        .expect("relay URL");
        assert_eq!(url, format!("http://203.0.113.50:41234/"));
        assert_eq!(kind, BrowserUrlKind::Relay);

        // 3. An UNVERIFIED WAN mapping must NOT be advertised as the QR URL.
        let (url, kind) = choose_browser_url(
            None,
            None,
            Some(wan),
            40000,
            true,
            false,
            Some(lan),
            53315,
            &endpoints,
        )
        .expect("private fallback");
        assert_eq!(url, "http://192.168.5.10:53315/");
        assert_eq!(kind, BrowserUrlKind::Private);

        // 4. Only a verified mapping yields the WAN URL.
        let (url, kind) = choose_browser_url(
            None,
            None,
            Some(wan),
            40000,
            true,
            true,
            Some(lan),
            53315,
            &endpoints,
        )
        .expect("verified WAN URL");
        assert_eq!(url, "http://198.51.100.7:40000/");
        assert_eq!(kind, BrowserUrlKind::VerifiedWan);

        // 5. Tailscale/CGNAT endpoints count as private (same-network caption).
        let ts = [SocketAddrV4::new(Ipv4Addr::new(100, 73, 53, 46), 53315)];
        let (url, kind) = choose_browser_url(None, None, None, 53315, false, false, None, 53315, &ts)
            .expect("tailnet URL");
        assert_eq!(url, "http://100.73.53.46:53315/");
        assert_eq!(kind, BrowserUrlKind::Private);

        // 6. Nothing reachable -> no QR at all (honest UI).
        assert!(choose_browser_url(None, None, None, 53315, false, false, None, 53315, &[]).is_none());
    }

    #[test]
    fn wan_share_code_v3_duplex_send_back_reuses_single_stream() {
        let base = std::env::temp_dir().join(format!(
            "supercopy_wan_duplex_sendback_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let host_src_dir = base.join("host_src");
        let host_recv_dir = base.join("host_recv");
        let peer_src_dir = base.join("peer_src");
        let peer_recv_dir = base.join("peer_recv");
        for d in [&host_src_dir, &host_recv_dir, &peer_src_dir, &peer_recv_dir] {
            std::fs::create_dir_all(d).expect("create temp dirs");
        }

        let file_a = host_src_dir.join("from_host.bin");
        let payload_a: Vec<u8> = (0..16_384).map(|i| ((i * 31) & 0xFF) as u8).collect();
        std::fs::write(&file_a, &payload_a).expect("write file_a");

        let file_b = peer_src_dir.join("sent_back_from_peer.bin");
        let payload_b: Vec<u8> = (0..24_576).map(|i| ((i * 17 + 9) & 0xFF) as u8).collect();
        std::fs::write(&file_b, &payload_b).expect("write file_b");

        let host_duplex_seen = Arc::new(AtomicBool::new(false));
        let host_recv_done = Arc::new(AtomicBool::new(false));
        let host_duplex_bg = Arc::clone(&host_duplex_seen);
        let host_recv_bg = Arc::clone(&host_recv_done);

        // Deliberately configure host with "tcp" to prove WAN v3 ALWAYS negotiates full-duplex!
        let mut host_cfg = LanTransferConfig::from_settings(&crate::platform::settings::Settings::defaults());
        host_cfg.transport_mode = "tcp".to_string();

        let host = start_persistent_share_sender_inner(
            PersistentSenderOptions {
                mode: ShareTransportMode::Tcp,
                advertise_ips: vec![Ipv4Addr::LOCALHOST],
                use_firewall_port_range: false,
                enable_nat: false,
                fixed_port: None,
            },
            None,
            vec![file_a.clone()],
            host_cfg,
            true,
            Arc::new(move |ev| match ev {
                ShareCodeEvent::SenderPeerConnected { peer_mode, .. } => {
                    if peer_mode == "duplex" {
                        host_duplex_bg.store(true, Ordering::SeqCst);
                    }
                }
                ShareCodeEvent::BatchDone { bytes } if bytes > 0 => {
                    host_recv_bg.store(true, Ordering::SeqCst);
                }
                _ => {}
            }),
        )
        .expect("start host share sender");
        host.set_receive_dir(host_recv_dir.clone());
        let code = host.share_code();

        let peer_duplex_seen = Arc::new(AtomicBool::new(false));
        let peer_recv_done = Arc::new(AtomicBool::new(false));
        let peer_sendback_done = Arc::new(AtomicBool::new(false));
        let peer_duplex_bg = Arc::clone(&peer_duplex_seen);
        let peer_recv_bg = Arc::clone(&peer_recv_done);
        let peer_sb_bg = Arc::clone(&peer_sendback_done);

        let (peer_out_tx, peer_out_rx) = mpsc::channel::<Vec<PathBuf>>();
        let peer_cancel = Arc::new(AtomicBool::new(false));
        let peer_cancel_bg = Arc::clone(&peer_cancel);
        let peer_recv_dir_bg = peer_recv_dir.clone();
        // Deliberately configure peer with legacy "auto" to prove WAN v3 ALWAYS negotiates duplex!
        let mut peer_cfg = LanTransferConfig::from_settings(&crate::platform::settings::Settings::defaults());
        peer_cfg.transport_mode = "auto".to_string();

        let peer_thread = std::thread::spawn(move || {
            let _ = receive_via_share_code_persistent_full(
                &code,
                &peer_recv_dir_bg,
                peer_cfg,
                peer_cancel_bg,
                None,
                Some(peer_out_rx),
                move |ev| match ev {
                    ShareCodeEvent::ConnectedWaitingForFiles { active_mode, .. } => {
                        if active_mode == "duplex" {
                            peer_duplex_bg.store(true, Ordering::SeqCst);
                        }
                    }
                    ShareCodeEvent::BatchDone { bytes } if bytes > 0 => {
                        peer_recv_bg.store(true, Ordering::SeqCst);
                    }
                    ShareCodeEvent::SenderBatchDone { bytes } if bytes > 0 => {
                        peer_sb_bg.store(true, Ordering::SeqCst);
                    }
                    _ => {}
                },
            );
        });

        // 1. Wait for Host -> Peer delivery over the negotiated duplex stream
        let deadline = Instant::now() + Duration::from_secs(12);
        while !peer_recv_done.load(Ordering::Acquire) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(peer_duplex_seen.load(Ordering::Acquire), "Peer did not negotiate WAN v3 duplex");
        assert!(host_duplex_seen.load(Ordering::Acquire), "Host did not negotiate WAN v3 duplex");
        assert!(peer_recv_done.load(Ordering::Acquire), "Peer did not receive Host batch");
        assert_eq!(
            std::fs::read(peer_recv_dir.join("from_host.bin")).expect("read received file_a"),
            payload_a
        );

        // 2. Peer sends File B BACK to Host on the EXACT SAME live socket (no new share code!)
        peer_out_tx.send(vec![file_b.clone()]).expect("enqueue send-back batch");
        let sb_deadline = Instant::now() + Duration::from_secs(12);
        while (!host_recv_done.load(Ordering::Acquire) || !peer_sendback_done.load(Ordering::Acquire))
            && Instant::now() < sb_deadline
        {
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(peer_sendback_done.load(Ordering::Acquire), "Peer send-back did not finish");
        assert!(host_recv_done.load(Ordering::Acquire), "Host did not receive send-back file");
        assert_eq!(
            std::fs::read(host_recv_dir.join("sent_back_from_peer.bin"))
                .expect("read host received send-back file_b"),
            payload_b
        );

        peer_cancel.store(true, Ordering::SeqCst);
        host.stop();
        let _ = peer_thread.join();
        let _ = std::fs::remove_dir_all(&base);
    }
}
