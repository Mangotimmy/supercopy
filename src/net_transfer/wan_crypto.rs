//! Zero-Dependency WAN Transfer Cryptography, Mutual Auth, Anti-DoS Framing & Auto-Close
//! (`src/net_transfer/wan_crypto.rs`).
//!
//! Built strictly on Rust `std` and Windows native CNG (`bcrypt.dll`) via
//! `crate::core::remote::ssh::cng` (hardware-accelerated AES-NI / VAES / SHA-NI, Windows 7 SP1+
//! compatible, zero external crates).
//!
//! Provides:
//! 1. 128-bit cryptographic session secret generation (`BCryptGenRandom`) and domain-separated
//!    HMAC-SHA256 key derivation (`auth_key`, `enc_key`) with volatile zeroing on `Drop`.
//! 2. Replay-proof mutual challenge-response handshake (`SUPERCOPY-AUTH-V1` / `SUPERCOPY-ACK-V1`)
//!    with constant-time MAC comparison, 3-second deadline, silent drop, and 3-strike per-IP ban.
//! 3. Post-handshake AES-256-GCM authenticated framing with `[direction || monotonic u64 counter]`
//!    96-bit nonces, strict replay rejection, and pre-allocation Anti-DoS frame bounds.
//! 4. Two-stage session auto-close watchdog (`180s` unconnected, `600s` connected idle with
//!    per-chunk atomic activity reset).

use crate::core::remote::ssh::cng::{
    constant_time_compare, hmac_sha256, random_bytes, secure_zero, AesGcm,
};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Length of the cryptographic session secret encoded into v3 share codes (128 bits).
pub const SESSION_SECRET_LEN: usize = 16;

/// Handshake wire magic sent by the host as the first 4 bytes of the challenge.
pub const HANDSHAKE_MAGIC: &[u8; 4] = b"SCW1";

/// Strict deadline for completing the pre-auth mutual handshake.
pub const HANDSHAKE_DEADLINE: Duration = Duration::from_secs(3);

/// Maximum bytes accepted in any handshake message.
pub const MAX_HANDSHAKE_PACKET_LEN: usize = 128;

/// Anti-DoS cap for control/metadata frames (`64 KiB`).
pub const MAX_CONTROL_FRAME_LEN: usize = 64 * 1024;

/// Anti-DoS cap for file paths / filenames (`4,096 bytes`).
pub const MAX_FILE_PATH_LEN: usize = 4_096;

/// Anti-DoS cap for a single data or small-file-batch frame (`4 MiB`).
pub const MAX_DATA_CHUNK_LEN: usize = 4 * 1024 * 1024;

/// Failed pre-auth attempts from one IP before banning for the session lifetime.
pub const MAX_AUTH_FAILURES_PER_IP: u32 = 3;

/// Stage-1 auto-close timeout when no authenticated peer connects (`180s` / 3 minutes).
pub const UNCONNECTED_AUTO_CLOSE_SECS: u64 = 180;

/// Stage-2 auto-close timeout when connected with zero transfer activity (`600s` / 10 minutes).
pub const CONNECTED_IDLE_AUTO_CLOSE_SECS: u64 = 600;

/// Wire header length for an encrypted frame:
/// `[frame_kind: u8][counter: u64 LE][payload_len: u32 LE]` = 13 bytes.
pub const ENCRYPTED_FRAME_HEADER_LEN: usize = 13;

/// GCM authentication tag size in bytes (128 bits).
pub const GCM_TAG_LEN: usize = 16;

const LABEL_KEY_AUTH: &[u8] = b"SUPERCOPY-KEY-AUTH-V1";
const LABEL_KEY_ENC: &[u8] = b"SUPERCOPY-KEY-ENC-V1";
const LABEL_HANDSHAKE_AUTH: &[u8] = b"SUPERCOPY-AUTH-V1";
const LABEL_HANDSHAKE_ACK: &[u8] = b"SUPERCOPY-ACK-V1";

/// Generates a cryptographically secure 128-bit session secret via `BCryptGenRandom`.
pub fn generate_session_secret() -> Result<[u8; SESSION_SECRET_LEN], String> {
    let mut secret = [0u8; SESSION_SECRET_LEN];
    random_bytes(&mut secret)?;
    Ok(secret)
}

/// Constant-time byte slice equality check (guards against timing side-channels).
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    constant_time_compare(a, b)
}

/// Domain-separated 256-bit keys derived from a share-code secret.
/// Both keys are wiped via volatile writes when dropped.
pub struct SessionKeys {
    pub auth_key: [u8; 32],
    pub enc_key: [u8; 32],
}

impl Drop for SessionKeys {
    fn drop(&mut self) {
        secure_zero(&mut self.auth_key);
        secure_zero(&mut self.enc_key);
    }
}

/// Derives distinct 256-bit `auth_key` and `enc_key` from `secret` and `session_id`
/// using Windows CNG HMAC-SHA256.
pub fn derive_session_keys(
    secret: &[u8; SESSION_SECRET_LEN],
    session_id: u32,
) -> Result<SessionKeys, String> {
    let sid_be = session_id.to_be_bytes();
    let mut auth_vec = hmac_sha256(secret, &[LABEL_KEY_AUTH, &sid_be])?;
    let mut enc_vec = hmac_sha256(secret, &[LABEL_KEY_ENC, &sid_be])?;
    if auth_vec.len() != 32 || enc_vec.len() != 32 {
        secure_zero(&mut auth_vec);
        secure_zero(&mut enc_vec);
        return Err("Unexpected HMAC-SHA256 key derivation length".to_string());
    }
    let mut auth_key = [0u8; 32];
    let mut enc_key = [0u8; 32];
    auth_key.copy_from_slice(&auth_vec);
    enc_key.copy_from_slice(&enc_vec);
    secure_zero(&mut auth_vec);
    secure_zero(&mut enc_vec);
    Ok(SessionKeys { auth_key, enc_key })
}

/// Computes the peer authentication tag for `mutual_handshake_*`.
fn compute_peer_auth_tag(
    auth_key: &[u8; 32],
    nonce_host: &[u8; 16],
    nonce_peer: &[u8; 16],
) -> Result<[u8; 32], String> {
    let mac = hmac_sha256(auth_key, &[LABEL_HANDSHAKE_AUTH, nonce_host, nonce_peer])?;
    if mac.len() != 32 {
        return Err("Unexpected HMAC-SHA256 tag length".to_string());
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&mac);
    Ok(out)
}

/// Computes the host acknowledgement tag for `mutual_handshake_*`.
fn compute_host_ack_tag(
    auth_key: &[u8; 32],
    nonce_peer: &[u8; 16],
    nonce_host: &[u8; 16],
) -> Result<[u8; 32], String> {
    let mac = hmac_sha256(auth_key, &[LABEL_HANDSHAKE_ACK, nonce_peer, nonce_host])?;
    if mac.len() != 32 {
        return Err("Unexpected HMAC-SHA256 ack length".to_string());
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&mac);
    Ok(out)
}

/// Host-side mutual challenge-response handshake.
///
/// Protocol:
/// 1. Host sends `HANDSHAKE_MAGIC (4B) || nonce_host (16B)` (20 bytes).
/// 2. Peer replies `nonce_peer (16B) || HMAC-SHA256(auth_key, "SUPERCOPY-AUTH-V1" || nonce_host || nonce_peer)` (48 bytes).
/// 3. Host verifies with constant-time compare; on ANY mismatch or I/O error returns `Err`
///    WITHOUT writing any error bytes (silent drop).
/// 4. Host sends `HMAC-SHA256(auth_key, "SUPERCOPY-ACK-V1" || nonce_peer || nonce_host)` (32 bytes).
pub fn mutual_handshake_host<S: Read + Write>(
    stream: &mut S,
    auth_key: &[u8; 32],
) -> Result<([u8; 16], [u8; 16]), String> {
    let mut nonce_host = [0u8; 16];
    random_bytes(&mut nonce_host)?;
    mutual_handshake_host_with_nonce(stream, auth_key, nonce_host)
}

/// Deterministic-nonce variant of [`mutual_handshake_host`] for replay/protocol tests.
pub fn mutual_handshake_host_with_nonce<S: Read + Write>(
    stream: &mut S,
    auth_key: &[u8; 32],
    nonce_host: [u8; 16],
) -> Result<([u8; 16], [u8; 16]), String> {
    let mut challenge = [0u8; 20];
    challenge[0..4].copy_from_slice(HANDSHAKE_MAGIC);
    challenge[4..20].copy_from_slice(&nonce_host);
    stream
        .write_all(&challenge)
        .map_err(|e| format!("Handshake challenge send failed: {e}"))?;
    let _ = stream.flush();

    let mut resp = [0u8; 48];
    stream
        .read_exact(&mut resp)
        .map_err(|e| format!("Handshake peer response failed: {e}"))?;

    let mut nonce_peer = [0u8; 16];
    nonce_peer.copy_from_slice(&resp[0..16]);
    let peer_mac = &resp[16..48];

    let expected_mac = compute_peer_auth_tag(auth_key, &nonce_host, &nonce_peer)?;
    if !constant_time_eq(peer_mac, &expected_mac) {
        // Silent drop: send zero error bytes.
        return Err("Mutual handshake rejected (invalid auth tag)".to_string());
    }

    let ack = compute_host_ack_tag(auth_key, &nonce_peer, &nonce_host)?;
    stream
        .write_all(&ack)
        .map_err(|e| format!("Handshake ack send failed: {e}"))?;
    let _ = stream.flush();

    Ok((nonce_host, nonce_peer))
}

/// Peer-side mutual challenge-response handshake.
pub fn mutual_handshake_peer<S: Read + Write>(
    stream: &mut S,
    auth_key: &[u8; 32],
) -> Result<([u8; 16], [u8; 16]), String> {
    let mut nonce_peer = [0u8; 16];
    random_bytes(&mut nonce_peer)?;
    mutual_handshake_peer_with_nonce(stream, auth_key, nonce_peer)
}

/// Deterministic-nonce variant of [`mutual_handshake_peer`] for unit testing.
pub fn mutual_handshake_peer_with_nonce<S: Read + Write>(
    stream: &mut S,
    auth_key: &[u8; 32],
    nonce_peer: [u8; 16],
) -> Result<([u8; 16], [u8; 16]), String> {
    let mut challenge = [0u8; 20];
    stream
        .read_exact(&mut challenge)
        .map_err(|e| format!("Handshake challenge read failed: {e}"))?;
    if &challenge[0..4] != HANDSHAKE_MAGIC {
        return Err("Invalid handshake magic".to_string());
    }
    let mut nonce_host = [0u8; 16];
    nonce_host.copy_from_slice(&challenge[4..20]);

    let peer_mac = compute_peer_auth_tag(auth_key, &nonce_host, &nonce_peer)?;
    let mut resp = [0u8; 48];
    resp[0..16].copy_from_slice(&nonce_peer);
    resp[16..48].copy_from_slice(&peer_mac);
    stream
        .write_all(&resp)
        .map_err(|e| format!("Handshake response send failed: {e}"))?;
    let _ = stream.flush();

    let mut host_ack = [0u8; 32];
    stream
        .read_exact(&mut host_ack)
        .map_err(|e| format!("Handshake host ack read failed: {e}"))?;
    let expected_ack = compute_host_ack_tag(auth_key, &nonce_peer, &nonce_host)?;
    if !constant_time_eq(&host_ack, &expected_ack) {
        return Err("Host authentication failed (invalid ack tag)".to_string());
    }

    Ok((nonce_host, nonce_peer))
}

/// Thread-safe per-IP rate limiter / ban tracker for pre-auth brute-force defense.
///
/// After `max_failures` (default `3`) failed authentication attempts from an IP, that IP
/// is banned for the remainder of the session. Loopback addresses (`127.0.0.1` / `::1`)
/// are exempt when `exempt_loopback` is true so local relay bridges (`cloudflared` / `bore`)
/// do not lock out legitimate peers behind localhost forwarding unless explicitly enforced.
/// [`Self::for_share_listener`] additionally exempts private, link-local and RFC 6598
/// (`100.64.0.0/10`, CGNAT/Tailscale) peers: a friend's app reconnecting after each batch must
/// never be silently banned by the anti-internet-scan counter.
pub struct IpBanTracker {
    max_failures: u32,
    exempt_loopback: bool,
    exempt_private: bool,
    failures: Mutex<HashMap<IpAddr, u32>>,
}

impl Default for IpBanTracker {
    fn default() -> Self {
        Self::new(MAX_AUTH_FAILURES_PER_IP, false)
    }
}

/// `true` for the RFC 6598 shared address space (`100.64.0.0/10`).
fn is_shared_v4(ip: std::net::Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 100 && (64..=127).contains(&o[1])
}

impl IpBanTracker {
    pub fn new(max_failures: u32, exempt_loopback: bool) -> Self {
        Self {
            max_failures: max_failures.max(1),
            exempt_loopback,
            exempt_private: false,
            failures: Mutex::new(HashMap::new()),
        }
    }

    /// Tracker for the share-code listener: loopback relays and private/link-local/CGNAT peers are
    /// never locked out (they are friends on a LAN/VPN, not internet scanners).
    pub fn for_share_listener(max_failures: u32) -> Self {
        Self {
            max_failures: max_failures.max(1),
            exempt_loopback: true,
            exempt_private: true,
            failures: Mutex::new(HashMap::new()),
        }
    }

    fn is_exempt(&self, ip: IpAddr) -> bool {
        if self.exempt_loopback && ip.is_loopback() {
            return true;
        }
        if self.exempt_private {
            return match ip {
                IpAddr::V4(v4) => {
                    v4.is_private() || v4.is_link_local() || is_shared_v4(v4) || v4.is_loopback()
                }
                IpAddr::V6(v6) => {
                    let first = v6.octets()[0];
                    v6.is_loopback()
                        || v6.is_unicast_link_local()
                        || (first & 0xFE) == 0xFC // fc00::/7 unique-local
                }
            };
        }
        false
    }

    /// Returns `true` if `ip` has reached or exceeded the failure threshold and must be dropped.
    pub fn is_banned(&self, ip: IpAddr) -> bool {
        if self.is_exempt(ip) {
            return false;
        }
        let guard = self.failures.lock().unwrap_or_else(|p| p.into_inner());
        guard.get(&ip).copied().unwrap_or(0) >= self.max_failures
    }

    /// Records one authentication failure for `ip` and returns `true` if `ip` is now banned.
    pub fn record_failure(&self, ip: IpAddr) -> bool {
        if self.is_exempt(ip) {
            return false;
        }
        let mut guard = self.failures.lock().unwrap_or_else(|p| p.into_inner());
        let count = guard.entry(ip).or_insert(0);
        *count = count.saturating_add(1);
        *count >= self.max_failures
    }

    /// Clears failure count on successful authentication.
    pub fn record_success(&self, ip: IpAddr) {
        let mut guard = self.failures.lock().unwrap_or_else(|p| p.into_inner());
        guard.remove(&ip);
    }

    /// Returns the recorded failure count for `ip`.
    pub fn failure_count(&self, ip: IpAddr) -> u32 {
        let guard = self.failures.lock().unwrap_or_else(|p| p.into_inner());
        guard.get(&ip).copied().unwrap_or(0)
    }
}

/// Direction prefix embedded in the 96-bit AES-GCM IV so host and peer never share a nonce.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum FrameDirection {
    HostToPeer = 0x0000_0001,
    PeerToHost = 0x0000_0002,
}

impl FrameDirection {
    pub fn opposite(self) -> Self {
        match self {
            Self::HostToPeer => Self::PeerToHost,
            Self::PeerToHost => Self::HostToPeer,
        }
    }
}

/// Validated frame category enforcing per-category Anti-DoS payload size limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum EncryptedFrameKind {
    Control = 0x01,
    DataChunk = 0x02,
    SmallFileBatch = 0x03,
    BatchAck = 0x04,
    /// `0x05` — Full-duplex multiplexed frame carrying bidirectional control, data chunks,
    /// small-file batches, and verification ACKs on a single TCP socket.
    DuplexMux = 0x05,
}

impl EncryptedFrameKind {
    pub fn from_u8(v: u8) -> Result<Self, String> {
        match v {
            0x01 => Ok(Self::Control),
            0x02 => Ok(Self::DataChunk),
            0x03 => Ok(Self::SmallFileBatch),
            0x04 => Ok(Self::BatchAck),
            0x05 => Ok(Self::DuplexMux),
            other => Err(format!("Unknown encrypted frame kind: 0x{other:02X}")),
        }
    }

    /// Maximum legal plaintext/ciphertext payload bytes for this frame category.
    pub fn max_payload_len(self) -> usize {
        match self {
            Self::Control | Self::BatchAck => MAX_CONTROL_FRAME_LEN,
            Self::DataChunk | Self::SmallFileBatch | Self::DuplexMux => MAX_DATA_CHUNK_LEN,
        }
    }
}

/// Builds the 96-bit (12-byte) AES-GCM nonce:
/// `[4-byte direction_prefix BE || 8-byte monotonic u64 frame_counter BE]`.
#[inline]
pub fn build_gcm_nonce(direction: FrameDirection, counter: u64) -> [u8; 12] {
    let mut nonce = [0u8; 12];
    nonce[0..4].copy_from_slice(&(direction as u32).to_be_bytes());
    nonce[4..12].copy_from_slice(&counter.to_be_bytes());
    nonce
}

/// Validates an incoming frame's declared `(kind, payload_len)` **before** allocating memory.
pub fn validate_frame_bounds(kind: EncryptedFrameKind, payload_len: u32) -> Result<usize, String> {
    let len = payload_len as usize;
    let cap = kind.max_payload_len();
    if len > cap {
        return Err(format!(
            "Frame {:?} length {} exceeds Anti-DoS cap {}",
            kind, len, cap
        ));
    }
    Ok(len)
}

/// Validates that a relative path or filename complies with `MAX_FILE_PATH_LEN`.
pub fn validate_path_length(path: &str) -> Result<(), String> {
    if path.is_empty() || path.len() > MAX_FILE_PATH_LEN {
        return Err(format!(
            "Path length {} out of bounds (1..={})",
            path.len(),
            MAX_FILE_PATH_LEN
        ));
    }
    Ok(())
}

/// Independent write half of an AES-256-GCM session codec for full-duplex concurrent Tx/Rx threads.
pub struct EncryptedFrameWriter {
    cipher: AesGcm,
    send_dir: FrameDirection,
    send_counter: u64,
}

impl EncryptedFrameWriter {
    /// Creates a new outbound AES-256-GCM writer starting at `send_counter`.
    pub fn new(enc_key: &[u8; 32], send_dir: FrameDirection, initial_counter: u64) -> Result<Self, String> {
        let cipher = AesGcm::new(enc_key)?;
        Ok(Self {
            cipher,
            send_dir,
            send_counter: initial_counter,
        })
    }

    /// Encrypts and writes one authenticated frame to `writer`.
    pub fn write_frame<W: Write>(
        &mut self,
        writer: &mut W,
        kind: EncryptedFrameKind,
        plaintext: &[u8],
    ) -> Result<u64, String> {
        let len_u32 = u32::try_from(plaintext.len())
            .map_err(|_| "Frame plaintext exceeds u32 length".to_string())?;
        validate_frame_bounds(kind, len_u32)?;

        self.send_counter = self
            .send_counter
            .checked_add(1)
            .ok_or_else(|| "AES-GCM frame counter exhausted; rekey required".to_string())?;
        let counter = self.send_counter;

        let mut header = [0u8; ENCRYPTED_FRAME_HEADER_LEN];
        header[0] = kind as u8;
        header[1..9].copy_from_slice(&counter.to_le_bytes());
        header[9..13].copy_from_slice(&len_u32.to_le_bytes());

        let nonce = build_gcm_nonce(self.send_dir, counter);
        let (ciphertext, tag) = self.cipher.encrypt(&nonce, &header, plaintext)?;

        writer
            .write_all(&header)
            .map_err(|e| format!("Write encrypted frame header failed: {e}"))?;
        if !ciphertext.is_empty() {
            writer
                .write_all(&ciphertext)
                .map_err(|e| format!("Write encrypted frame body failed: {e}"))?;
        }
        writer
            .write_all(&tag)
            .map_err(|e| format!("Write encrypted frame tag failed: {e}"))?;
        Ok(counter)
    }

    /// Returns the last sent monotonic frame counter.
    pub fn send_counter(&self) -> u64 {
        self.send_counter
    }
}

/// Independent read half of an AES-256-GCM session codec for full-duplex concurrent Tx/Rx threads.
pub struct EncryptedFrameReader {
    cipher: AesGcm,
    recv_dir: FrameDirection,
    last_recv_counter: u64,
    rx_buf: Vec<u8>,
}

impl EncryptedFrameReader {
    /// Creates a new inbound AES-256-GCM reader starting after `last_recv_counter`.
    pub fn new(enc_key: &[u8; 32], recv_dir: FrameDirection, last_recv_counter: u64) -> Result<Self, String> {
        let cipher = AesGcm::new(enc_key)?;
        Ok(Self {
            cipher,
            recv_dir,
            last_recv_counter,
            rx_buf: Vec::new(),
        })
    }

    /// Reads, bounds-checks, replay-checks, authenticates, and decrypts one frame from `reader`.
    pub fn read_frame<R: Read>(
        &mut self,
        reader: &mut R,
    ) -> Result<(EncryptedFrameKind, Vec<u8>), String> {
        let mut header = [0u8; ENCRYPTED_FRAME_HEADER_LEN];
        reader
            .read_exact(&mut header)
            .map_err(|e| format!("Read encrypted frame header failed: {e}"))?;

        let kind = EncryptedFrameKind::from_u8(header[0])?;
        let counter = u64::from_le_bytes([
            header[1], header[2], header[3], header[4], header[5], header[6], header[7], header[8],
        ]);
        let payload_len = u32::from_le_bytes([header[9], header[10], header[11], header[12]]);

        // Anti-DoS bounds check BEFORE any buffer resize/allocation.
        let len = validate_frame_bounds(kind, payload_len)?;

        // Strict monotonic replay protection.
        if counter <= self.last_recv_counter {
            return Err(format!(
                "Replayed or out-of-order frame counter: got {}, last {}",
                counter, self.last_recv_counter
            ));
        }

        self.rx_buf.resize(len, 0);
        if len > 0 {
            reader
                .read_exact(&mut self.rx_buf)
                .map_err(|e| format!("Read encrypted frame body failed: {e}"))?;
        }
        let mut tag = [0u8; GCM_TAG_LEN];
        reader
            .read_exact(&mut tag)
            .map_err(|e| format!("Read encrypted frame tag failed: {e}"))?;

        let nonce = build_gcm_nonce(self.recv_dir, counter);
        let plaintext = self.cipher.decrypt(&nonce, &header, &self.rx_buf, &tag)?;
        self.last_recv_counter = counter;
        Ok((kind, plaintext))
    }

    /// Returns the last monotonically verified incoming frame counter.
    pub fn last_recv_counter(&self) -> u64 {
        self.last_recv_counter
    }
}

/// Bidirectional AES-256-GCM framed transport state with strict monotonic replay protection
/// and reusable I/O buffers. Can be split into independent Rx/Tx halves via [`Self::into_split`]
/// while preserving active counters (for example right after an initial `HELLO` exchange).
pub struct EncryptedFrameCodec {
    enc_key: [u8; 32],
    writer: EncryptedFrameWriter,
    reader: EncryptedFrameReader,
}

impl Drop for EncryptedFrameCodec {
    fn drop(&mut self) {
        secure_zero(&mut self.enc_key);
    }
}

impl EncryptedFrameCodec {
    /// Creates a new codec for either the host (`send_dir = HostToPeer`) or peer
    /// (`send_dir = PeerToHost`) using the derived 256-bit `enc_key`.
    pub fn new(enc_key: &[u8; 32], send_dir: FrameDirection) -> Result<Self, String> {
        let writer = EncryptedFrameWriter::new(enc_key, send_dir, 0)?;
        let reader = EncryptedFrameReader::new(enc_key, send_dir.opposite(), 0)?;
        Ok(Self {
            enc_key: *enc_key,
            writer,
            reader,
        })
    }

    /// Creates a split pair of `(EncryptedFrameWriter, EncryptedFrameReader)` directly.
    pub fn new_split(
        enc_key: &[u8; 32],
        send_dir: FrameDirection,
    ) -> Result<(EncryptedFrameWriter, EncryptedFrameReader), String> {
        Ok((
            EncryptedFrameWriter::new(enc_key, send_dir, 0)?,
            EncryptedFrameReader::new(enc_key, send_dir.opposite(), 0)?,
        ))
    }

    /// Splits this codec into independent write and read halves while preserving the exact
    /// monotonic send/receive counters accumulated so far (e.g. after `HELLO` exchange).
    pub fn into_split(mut self) -> Result<(EncryptedFrameWriter, EncryptedFrameReader), String> {
        let writer = EncryptedFrameWriter::new(
            &self.enc_key,
            self.writer.send_dir,
            self.writer.send_counter,
        )?;
        let reader = EncryptedFrameReader::new(
            &self.enc_key,
            self.reader.recv_dir,
            self.reader.last_recv_counter,
        )?;
        secure_zero(&mut self.enc_key);
        Ok((writer, reader))
    }

    /// Encrypts and writes one authenticated frame to `writer`.
    pub fn write_frame<W: Write>(
        &mut self,
        writer: &mut W,
        kind: EncryptedFrameKind,
        plaintext: &[u8],
    ) -> Result<u64, String> {
        self.writer.write_frame(writer, kind, plaintext)
    }

    /// Reads, bounds-checks, replay-checks, authenticates, and decrypts one frame from `reader`.
    pub fn read_frame<R: Read>(
        &mut self,
        reader: &mut R,
    ) -> Result<(EncryptedFrameKind, Vec<u8>), String> {
        self.reader.read_frame(reader)
    }

    /// Returns the last monotonically verified incoming frame counter.
    pub fn last_recv_counter(&self) -> u64 {
        self.reader.last_recv_counter()
    }
}

/// Outcome returned by [`AutoCloseWatchdog::evaluate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoCloseStatus {
    /// Session remains active; `remaining_secs` until the current stage expires.
    Active { connected: bool, remaining_secs: u64 },
    /// Stage 1 expired: no authenticated peer connected within `unconnected_timeout`.
    ExpiredUnconnected,
    /// Stage 2 expired: peer connected but zero transfer activity within `connected_idle_timeout`.
    ExpiredConnectedIdle,
}

/// Lock-free two-stage auto-close watchdog for WAN share sessions.
///
/// - **Stage 1 (Unconnected)**: Expires after `180s` (default) if no authenticated peer connects.
/// - **Stage 2 (Connected Idle)**: Once connected, resets an atomic activity timestamp on every
///   transferred frame/chunk; while a transfer is actively running, expiration is paused; once
///   idle for `600s` (default), expires cleanly so UPnP/`cloudflared`/listeners tear down.
pub struct AutoCloseWatchdog {
    started_at: Instant,
    unconnected_limit_ms: u64,
    connected_idle_limit_ms: u64,
    connected: AtomicBool,
    transfer_active: AtomicBool,
    last_activity_ms: AtomicU64,
}

impl Default for AutoCloseWatchdog {
    fn default() -> Self {
        Self::new(
            Duration::from_secs(UNCONNECTED_AUTO_CLOSE_SECS),
            Duration::from_secs(CONNECTED_IDLE_AUTO_CLOSE_SECS),
        )
    }
}

impl AutoCloseWatchdog {
    pub fn new(unconnected_timeout: Duration, connected_idle_timeout: Duration) -> Self {
        Self {
            started_at: Instant::now(),
            unconnected_limit_ms: unconnected_timeout.as_millis().max(1) as u64,
            connected_idle_limit_ms: connected_idle_timeout.as_millis().max(1) as u64,
            connected: AtomicBool::new(false),
            transfer_active: AtomicBool::new(false),
            last_activity_ms: AtomicU64::new(0),
        }
    }

    #[inline]
    fn elapsed_ms_now(&self) -> u64 {
        self.started_at.elapsed().as_millis() as u64
    }

    /// Marks the session as connected and resets the Stage-2 idle timer.
    pub fn mark_connected(&self) {
        self.mark_connected_at_ms(self.elapsed_ms_now());
    }

    /// Deterministic timestamp variant of [`Self::mark_connected`] for unit tests.
    pub fn mark_connected_at_ms(&self, now_ms: u64) {
        self.last_activity_ms.store(now_ms, Ordering::SeqCst);
        self.connected.store(true, Ordering::SeqCst);
    }

    /// Marks the session back to unconnected (if desired) or resets activity.
    pub fn mark_disconnected_at_ms(&self, now_ms: u64) {
        self.transfer_active.store(false, Ordering::SeqCst);
        self.last_activity_ms.store(now_ms, Ordering::SeqCst);
        self.connected.store(false, Ordering::SeqCst);
    }

    /// Pauses or resumes the Stage-2 idle clock while a transfer batch is actively streaming.
    pub fn set_transfer_active(&self, active: bool) {
        self.set_transfer_active_at_ms(active, self.elapsed_ms_now());
    }

    /// Deterministic timestamp variant of [`Self::set_transfer_active`].
    pub fn set_transfer_active_at_ms(&self, active: bool, now_ms: u64) {
        self.last_activity_ms.store(now_ms, Ordering::SeqCst);
        self.transfer_active.store(active, Ordering::SeqCst);
    }

    /// Records chunk/frame activity, resetting the 10-minute connected idle timer.
    pub fn record_activity(&self) {
        self.record_activity_at_ms(self.elapsed_ms_now());
    }

    /// Deterministic timestamp variant of [`Self::record_activity`].
    pub fn record_activity_at_ms(&self, now_ms: u64) {
        self.last_activity_ms.store(now_ms, Ordering::Relaxed);
    }

    /// Evaluates current watchdog state against wall-clock monotonic time.
    pub fn evaluate(&self) -> AutoCloseStatus {
        self.evaluate_at_ms(self.elapsed_ms_now())
    }

    /// Deterministic evaluation at `now_ms` milliseconds since session creation.
    pub fn evaluate_at_ms(&self, now_ms: u64) -> AutoCloseStatus {
        if !self.connected.load(Ordering::Acquire) {
            let last = self.last_activity_ms.load(Ordering::Relaxed);
            let idle = now_ms.saturating_sub(last);
            if idle >= self.unconnected_limit_ms {
                return AutoCloseStatus::ExpiredUnconnected;
            }
            let rem_ms = self.unconnected_limit_ms - idle;
            return AutoCloseStatus::Active {
                connected: false,
                remaining_secs: rem_ms.div_ceil(1000),
            };
        }

        if self.transfer_active.load(Ordering::Acquire) {
            return AutoCloseStatus::Active {
                connected: true,
                remaining_secs: self.connected_idle_limit_ms.div_ceil(1000),
            };
        }

        let last = self.last_activity_ms.load(Ordering::Relaxed);
        let idle = now_ms.saturating_sub(last);
        if idle >= self.connected_idle_limit_ms {
            return AutoCloseStatus::ExpiredConnectedIdle;
        }
        let rem_ms = self.connected_idle_limit_ms - idle;
        AutoCloseStatus::Active {
            connected: true,
            remaining_secs: rem_ms.div_ceil(1000),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::net::{Ipv4Addr, TcpListener, TcpStream};

    #[test]
    fn key_derivation_and_constant_time_compare() {        let s1 = generate_session_secret().expect("BCryptGenRandom secret");
        let s2 = generate_session_secret().expect("second secret");
        assert_ne!(s1, s2, "two 128-bit random secrets must differ");

        let k1 = derive_session_keys(&s1, 0x1234_5678).expect("derive keys");
        assert_ne!(k1.auth_key, k1.enc_key, "auth_key and enc_key must be domain-separated");

        let k1_same = derive_session_keys(&s1, 0x1234_5678).expect("derive same");
        assert!(constant_time_eq(&k1.auth_key, &k1_same.auth_key));
        assert!(constant_time_eq(&k1.enc_key, &k1_same.enc_key));

        let k1_diff_sid = derive_session_keys(&s1, 0x1234_5679).expect("derive diff sid");
        assert!(!constant_time_eq(&k1.auth_key, &k1_diff_sid.auth_key));
        assert!(!constant_time_eq(&k1.enc_key, &k1_diff_sid.enc_key));
    }

    #[test]
    fn mutual_handshake_succeeds_and_rejects_wrong_token_and_replay() {
        let secret = generate_session_secret().unwrap();
        let keys_ok = derive_session_keys(&secret, 42).unwrap();
        let mut wrong_secret = secret;
        wrong_secret[0] ^= 0xFF;
        let keys_wrong = derive_session_keys(&wrong_secret, 42).unwrap();

        // 1. Valid mutual handshake over loopback TCP
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let host_auth = keys_ok.auth_key;
        let h_thread = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            mutual_handshake_host(&mut s, &host_auth)
        });
        let mut client = TcpStream::connect(addr).unwrap();
        let peer_res = mutual_handshake_peer(&mut client, &keys_ok.auth_key).expect("peer ok");
        let host_res = h_thread.join().unwrap().expect("host ok");
        assert_eq!(peer_res, host_res);

        // 2. Wrong token -> host silently drops (writes 0 ack bytes)
        let listener2 = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr2 = listener2.local_addr().unwrap();
        let host_auth2 = keys_ok.auth_key;
        let h_thread2 = std::thread::spawn(move || {
            let (mut s, _) = listener2.accept().unwrap();
            mutual_handshake_host(&mut s, &host_auth2)
        });
        let mut client2 = TcpStream::connect(addr2).unwrap();
        let peer_err = mutual_handshake_peer(&mut client2, &keys_wrong.auth_key);
        assert!(peer_err.is_err());
        assert!(h_thread2.join().unwrap().is_err());

        // 3. Replay of a recorded peer response against a fresh host nonce must fail
        let old_nonce_host = [0x11u8; 16];
        let old_nonce_peer = [0x22u8; 16];
        let old_mac = compute_peer_auth_tag(&keys_ok.auth_key, &old_nonce_host, &old_nonce_peer).unwrap();
        let mut replayed_resp = [0u8; 48];
        replayed_resp[0..16].copy_from_slice(&old_nonce_peer);
        replayed_resp[16..48].copy_from_slice(&old_mac);

        let listener3 = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr3 = listener3.local_addr().unwrap();
        let host_auth3 = keys_ok.auth_key;
        let h_thread3 = std::thread::spawn(move || {
            let (mut s, _) = listener3.accept().unwrap();
            mutual_handshake_host_with_nonce(&mut s, &host_auth3, [0x99u8; 16])
        });
        let mut client3 = TcpStream::connect(addr3).unwrap();
        let mut ch = [0u8; 20];
        client3.read_exact(&mut ch).unwrap();
        client3.write_all(&replayed_resp).unwrap();
        let mut ack_probe = [0u8; 1];
        // Silent drop: host closes without sending any bytes.
        assert_eq!(client3.read(&mut ack_probe).unwrap_or(0), 0);
        assert!(h_thread3.join().unwrap().is_err());
    }

    #[test]
    fn aes_gcm_roundtrip_tamper_and_replay_rejection() {
        let secret = generate_session_secret().unwrap();
        let keys = derive_session_keys(&secret, 99).unwrap();

        let mut host = EncryptedFrameCodec::new(&keys.enc_key, FrameDirection::HostToPeer).unwrap();
        let mut peer = EncryptedFrameCodec::new(&keys.enc_key, FrameDirection::PeerToHost).unwrap();

        // Round-trip two frames
        let mut wire = Vec::new();
        let c1 = host
            .write_frame(&mut wire, EncryptedFrameKind::Control, b"{\"hello\":1}")
            .unwrap();
        let c2 = host
            .write_frame(&mut wire, EncryptedFrameKind::DataChunk, &vec![0xAB; 4096])
            .unwrap();
        assert_eq!((c1, c2), (1, 2));

        let mut cursor = Cursor::new(&wire);
        let (k1, p1) = peer.read_frame(&mut cursor).unwrap();
        assert_eq!(k1, EncryptedFrameKind::Control);
        assert_eq!(p1, b"{\"hello\":1}");
        let (k2, p2) = peer.read_frame(&mut cursor).unwrap();
        assert_eq!(k2, EncryptedFrameKind::DataChunk);
        assert_eq!(p2, vec![0xAB; 4096]);
        assert_eq!(peer.last_recv_counter(), 2);

        // Replaying frame #1 (counter 1 <= last 2) must be rejected immediately
        let mut replay_cursor = Cursor::new(&wire);
        let err = peer.read_frame(&mut replay_cursor).unwrap_err();
        assert!(err.contains("Replayed"), "unexpected err: {err}");

        // Flipped bit in ciphertext must fail GCM tag authentication
        let mut fresh_peer = EncryptedFrameCodec::new(&keys.enc_key, FrameDirection::PeerToHost).unwrap();
        let mut tampered = wire.clone();
        tampered[ENCRYPTED_FRAME_HEADER_LEN + 2] ^= 0x01;
        let mut t_cursor = Cursor::new(&tampered);
        assert!(fresh_peer.read_frame(&mut t_cursor).is_err());
    }

    #[test]
    fn oversized_frame_rejected_before_allocation() {
        let secret = generate_session_secret().unwrap();
        let keys = derive_session_keys(&secret, 7).unwrap();
        let mut peer = EncryptedFrameCodec::new(&keys.enc_key, FrameDirection::PeerToHost).unwrap();

        // Forge header claiming 4 GB payload (0xEE6B2800 = 4,000,000,000 bytes)
        let mut evil_hdr = [0u8; ENCRYPTED_FRAME_HEADER_LEN];
        evil_hdr[0] = EncryptedFrameKind::DataChunk as u8;
        evil_hdr[1..9].copy_from_slice(&1u64.to_le_bytes());
        evil_hdr[9..13].copy_from_slice(&4_000_000_000u32.to_le_bytes());

        let mut cursor = Cursor::new(&evil_hdr);
        let err = peer.read_frame(&mut cursor).unwrap_err();
        assert!(err.contains("Anti-DoS"), "expected Anti-DoS rejection, got: {err}");

        // Control frame > 64 KiB rejected too
        let mut evil_ctrl = [0u8; ENCRYPTED_FRAME_HEADER_LEN];
        evil_ctrl[0] = EncryptedFrameKind::Control as u8;
        evil_ctrl[1..9].copy_from_slice(&1u64.to_le_bytes());
        evil_ctrl[9..13].copy_from_slice(&((MAX_CONTROL_FRAME_LEN + 1) as u32).to_le_bytes());
        let mut ctrl_cursor = Cursor::new(&evil_ctrl);
        assert!(peer.read_frame(&mut ctrl_cursor).is_err());
    }

    #[test]
    fn ip_ban_tracker_bans_after_three_failures() {
        let tracker = IpBanTracker::default();
        let attacker = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 99));
        assert!(!tracker.is_banned(attacker));
        assert!(!tracker.record_failure(attacker));
        assert!(!tracker.record_failure(attacker));
        assert!(tracker.record_failure(attacker));
        assert!(tracker.is_banned(attacker));
        assert_eq!(tracker.failure_count(attacker), 3);
    }

    #[test]
    fn auto_close_watchdog_180s_unconnected_and_600s_connected_idle() {
        let wd = AutoCloseWatchdog::default();

        // Stage 1: Unconnected timeout at 180s
        assert_eq!(
            wd.evaluate_at_ms(179_000),
            AutoCloseStatus::Active {
                connected: false,
                remaining_secs: 1,
            }
        );
        assert_eq!(wd.evaluate_at_ms(180_000), AutoCloseStatus::ExpiredUnconnected);

        // Peer connects at 50s -> transitions to Stage 2 (600s idle)
        wd.mark_connected_at_ms(50_000);
        assert_eq!(
            wd.evaluate_at_ms(649_000),
            AutoCloseStatus::Active {
                connected: true,
                remaining_secs: 1,
            }
        );

        // Chunk activity at 640s resets the 600s idle timer
        wd.record_activity_at_ms(640_000);
        assert_eq!(
            wd.evaluate_at_ms(1_239_000),
            AutoCloseStatus::Active {
                connected: true,
                remaining_secs: 1,
            }
        );

        // Active transfer pauses idle timeout even past 600s
        wd.set_transfer_active_at_ms(true, 1_239_000);
        assert_eq!(
            wd.evaluate_at_ms(5_000_000),
            AutoCloseStatus::Active {
                connected: true,
                remaining_secs: 600,
            }
        );

        // Transfer ends at 5_000_000ms -> expires after 600s of zero activity
        wd.set_transfer_active_at_ms(false, 5_000_000);
        assert_eq!(
            wd.evaluate_at_ms(5_600_000),
            AutoCloseStatus::ExpiredConnectedIdle
        );
    }

    /// A friend behind a LAN/Tailscale relay retries after every batch; the anti-scanning ban must
    /// never lock those peers out. Only publicly routable addresses are banned.
    #[test]
    fn share_listener_ban_tracker_exempts_private_link_local_and_cgnat_peers() {
        use std::net::{IpAddr, Ipv4Addr};
        let tracker = IpBanTracker::for_share_listener(3);

        let exempt = [
            Ipv4Addr::LOCALHOST,
            Ipv4Addr::new(192, 168, 5, 10),
            Ipv4Addr::new(10, 0, 0, 7),
            Ipv4Addr::new(172, 16, 3, 4),
            Ipv4Addr::new(169, 254, 1, 2),
            Ipv4Addr::new(100, 64, 0, 1),   // RFC 6598 (Tailscale / CGNAT)
            Ipv4Addr::new(100, 100, 5, 6),  // Tailscale 100.64/10
        ];
        for ip in exempt {
            let addr = IpAddr::V4(ip);
            for _ in 0..10 {
                assert!(!tracker.record_failure(addr), "{ip} must never be banned");
            }
            assert!(!tracker.is_banned(addr), "{ip} must never be banned");
        }

        let public = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 9));
        assert!(!tracker.record_failure(public));
        assert!(!tracker.record_failure(public));
        assert!(tracker.record_failure(public), "3rd public failure must ban");
        assert!(tracker.is_banned(public));
        tracker.record_success(public);
        assert!(!tracker.is_banned(public), "success must reset the counter");
    }

    #[test]
    fn split_codec_runs_concurrent_full_duplex_over_single_tcp_socket() {
        let secret = generate_session_secret().unwrap();
        let keys = derive_session_keys(&secret, 777).unwrap();

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();

        let host_handle = std::thread::spawn(move || {
            let (mut s_rx, _) = listener.accept().unwrap();
            let _ = s_rx.set_nodelay(true);
            let mut s_tx = s_rx.try_clone().unwrap();
            let (mut w, mut r) =
                EncryptedFrameCodec::new_split(&keys.enc_key, FrameDirection::HostToPeer).unwrap();

            let tx_t = std::thread::spawn(move || {
                for i in 0..32u32 {
                    let payload = vec![(i & 0xFF) as u8; 16 * 1024];
                    w.write_frame(&mut s_tx, EncryptedFrameKind::DuplexMux, &payload)
                        .unwrap();
                }
                s_tx.flush().unwrap();
            });
            let mut received = 0usize;
            for i in 0..32u32 {
                let (kind, data) = r.read_frame(&mut s_rx).unwrap();
                assert_eq!(kind, EncryptedFrameKind::DuplexMux);
                assert_eq!(data.len(), 16 * 1024);
                assert_eq!(data[0], ((i + 100) & 0xFF) as u8);
                received += 1;
            }
            tx_t.join().unwrap();
            received
        });

        let mut c_rx = TcpStream::connect(addr).unwrap();
        let _ = c_rx.set_nodelay(true);
        let mut c_tx = c_rx.try_clone().unwrap();
        let keys2 = derive_session_keys(&secret, 777).unwrap();
        let (mut w, mut r) =
            EncryptedFrameCodec::new_split(&keys2.enc_key, FrameDirection::PeerToHost).unwrap();

        let tx_t = std::thread::spawn(move || {
            for i in 0..32u32 {
                let payload = vec![((i + 100) & 0xFF) as u8; 16 * 1024];
                w.write_frame(&mut c_tx, EncryptedFrameKind::DuplexMux, &payload)
                    .unwrap();
            }
            c_tx.flush().unwrap();
        });
        for i in 0..32u32 {
            let (kind, data) = r.read_frame(&mut c_rx).unwrap();
            assert_eq!(kind, EncryptedFrameKind::DuplexMux);
            assert_eq!(data.len(), 16 * 1024);
            assert_eq!(data[0], (i & 0xFF) as u8);
        }
        tx_t.join().unwrap();
        assert_eq!(host_handle.join().unwrap(), 32);
    }
}
