//! SSH binary packet protocol: version exchange, framing, AES-GCM / AES-CTR+HMAC, sequence
//! numbers and strict-KEX sequence resets.
//!
//! The framing helpers are pure functions over byte slices and are covered by known-answer
//! tests. The `Transport` owns the TCP socket and the per-direction cipher state; every packet
//! is checked before its payload is handed to a message parser.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

use super::cng::{self, AesCtr, AesGcm, EcCurve};
use super::wire::{put_u32, Reader};

/// RFC 4253 §6.1 allows 35000; we accept up to 256 KiB (channel window design) and reject more.
pub const MAX_PACKET_LENGTH: usize = 256 * 1024;
pub const MIN_PADDING: usize = 4;
pub const MAX_PADDING: usize = 255;
pub const MAC_SHA256_LEN: usize = 32;
pub const GCM_TAG_LEN: usize = 16;
pub const CLIENT_IDENTIFICATION: &str = "SSH-2.0-SuperCopy_1.0";
const MAX_PRE_BANNER_BYTES: usize = 8 * 1024;
const MAX_BANNER_LINES: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CipherAlgorithm {
    Aes256Gcm,
    Aes128Ctr,
}

impl CipherAlgorithm {
    pub fn name(self) -> &'static str {
        match self {
            CipherAlgorithm::Aes256Gcm => "aes256-gcm@openssh.com",
            CipherAlgorithm::Aes128Ctr => "aes128-ctr",
        }
    }

    pub fn key_len(self) -> usize {
        match self {
            CipherAlgorithm::Aes256Gcm => 32,
            CipherAlgorithm::Aes128Ctr => 16,
        }
    }

    pub fn iv_len(self) -> usize {
        match self {
            CipherAlgorithm::Aes256Gcm => 12,
            CipherAlgorithm::Aes128Ctr => 16,
        }
    }

    pub fn block_size(self) -> usize {
        16
    }

    pub fn mac_len(self) -> usize {
        match self {
            CipherAlgorithm::Aes256Gcm => 0,
            CipherAlgorithm::Aes128Ctr => MAC_SHA256_LEN,
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "aes256-gcm@openssh.com" => Some(CipherAlgorithm::Aes256Gcm),
            "aes128-ctr" => Some(CipherAlgorithm::Aes128Ctr),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MacAlgorithm {
    HmacSha256,
}

impl MacAlgorithm {
    pub fn name(self) -> &'static str {
        match self {
            MacAlgorithm::HmacSha256 => "hmac-sha2-256",
        }
    }

    pub fn key_len(self) -> usize {
        MAC_SHA256_LEN
    }

    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "hmac-sha2-256" => Some(MacAlgorithm::HmacSha256),
            _ => None,
        }
    }
}

/// Number of random padding bytes for a payload, so `4 + packet_length` is a multiple of the
/// cipher block size (8 before NEWKEYS, 16 after) and padding is in `4..=255`.
pub fn padding_length(payload_len: usize, block_size: usize) -> usize {
    let block = block_size.max(8);
    let mut pad = block - ((4 + 1 + payload_len) % block);
    if pad < MIN_PADDING {
        pad += block;
    }
    debug_assert!(pad >= MIN_PADDING && pad <= MAX_PADDING);
    pad
}

/// Builds `padding_length || payload || padding` (the bytes covered by `packet_length`).
pub fn build_packet_body(payload: &[u8], block_size: usize) -> Result<Vec<u8>, String> {
    let pad = padding_length(payload.len(), block_size);
    let mut body = Vec::with_capacity(1 + payload.len() + pad);
    body.push(pad as u8);
    body.extend_from_slice(payload);
    let mut padding = vec![0u8; pad];
    cng::random_bytes(&mut padding)?;
    body.extend_from_slice(&padding);
    Ok(body)
}

/// Builds a packet body for AEAD ciphers: RFC 5647 §7.2 requires the *plaintext* length
/// (`packet_length`) to be a multiple of the AES block size, unlike classic SSH framing where
/// `4 + packet_length` is aligned.
pub fn build_packet_body_aead(payload: &[u8], block_size: usize) -> Result<Vec<u8>, String> {
    let block = block_size.max(16);
    let mut pad = block - ((1 + payload.len()) % block);
    if pad < MIN_PADDING {
        pad += block;
    }
    debug_assert!(pad >= MIN_PADDING && pad <= MAX_PADDING);
    let mut body = Vec::with_capacity(1 + payload.len() + pad);
    body.push(pad as u8);
    body.extend_from_slice(payload);
    let mut padding = vec![0u8; pad];
    cng::random_bytes(&mut padding)?;
    body.extend_from_slice(&padding);
    Ok(body)
}

/// Validates a received body (everything after the 4-byte length) and returns the payload.
pub fn open_packet_body(body: &[u8]) -> Result<&[u8], String> {
    if body.is_empty() {
        return Err("SSH 封包為空 (empty SSH packet)".to_string());
    }
    let pad = body[0] as usize;
    if !(MIN_PADDING..=MAX_PADDING).contains(&pad) {
        return Err(format!("SSH padding 長度無效: {} (invalid padding length)", pad));
    }
    if pad + 1 > body.len() {
        return Err("SSH padding 超過封包長度 (padding overruns packet)".to_string());
    }
    Ok(&body[1..body.len() - pad])
}

/// The SSH identification line from a menu-esque pre-banner stream.
pub fn parse_identification(line: &[u8]) -> Option<String> {
    let text = line.strip_suffix(b"\r").unwrap_or(line);
    let text = std::str::from_utf8(text).ok()?;
    if text.starts_with("SSH-1.") {
        return Some(text.to_string());
    }
    if text.starts_with("SSH-2.0-") || text.starts_with("SSH-2.0 ") {
        return Some(text.to_string());
    }
    None
}

fn read_exact_timeout(stream: &mut TcpStream, buf: &mut [u8]) -> Result<(), String> {
    stream
        .read_exact(buf)
        .map_err(|error| format!("SSH 連線讀取失敗 (SSH read failed): {}", error))
}

fn write_all_timeout(stream: &mut TcpStream, buf: &[u8]) -> Result<(), String> {
    stream
        .write_all(buf)
        .and_then(|_| stream.flush())
        .map_err(|error| format!("SSH 連線寫入失敗 (SSH write failed): {}", error))
}

/// Performs the RFC 4253 §4.2 version exchange on a fresh TCP connection.
///
/// Returns `(server_identification, pre_banner_lines)`.
pub fn version_exchange(
    stream: &mut TcpStream,
    timeout: Duration,
) -> Result<(String, Vec<String>), String> {
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|error| format!("無法設定 SSH 讀取逾時: {}", error))?;
    write_all_timeout(stream, format!("{}\r\n", CLIENT_IDENTIFICATION).as_bytes())?;

    let mut pre_banner = Vec::new();
    let mut total = 0usize;
    for _ in 0..MAX_BANNER_LINES {
        let mut line = Vec::new();
        loop {
            let mut byte = [0u8; 1];
            read_exact_timeout(stream, &mut byte)?;
            total += 1;
            if total > MAX_PRE_BANNER_BYTES {
                return Err("SSH 伺服器 banner 過長，已中止 (server banner exceeds 8 KiB)".to_string());
            }
            if byte[0] == b'\n' {
                break;
            }
            line.push(byte[0]);
            if line.len() > 1024 {
                return Err("SSH 伺服器 banner 單行過長 (banner line too long)".to_string());
            }
        }
        if let Some(ident) = parse_identification(&line) {
            if ident.starts_with("SSH-1.") {
                return Err(
                    "伺服器只支援 SSH-1，SuperCopy 需要 SSH-2 (server only offers SSH-1; SSH-2 is required)"
                        .to_string(),
                );
            }
            let text = pre_banner.join("\n");
            return Ok((ident, if text.is_empty() { Vec::new() } else { vec![text] }));
        }
        pre_banner.push(String::from_utf8_lossy(&line).into_owned());
    }
    Err("SSH 伺服器未傳送有效的識別字串 (no valid SSH identification received)".to_string())
}

enum InCipher {
    None,
    Gcm {
        cipher: AesGcm,
        /// 12-byte nonce = 4-byte fixed field ‖ 8-byte invocation counter, initialised from the
        /// KDF's IV and incremented after every packet (RFC 5647 §7.1; OpenSSH uses the derived
        /// IV directly as the initial nonce).
        iv: [u8; 12],
    },
    Ctr {
        stream: AesCtr,
        mac_key: Vec<u8>,
    },
}

enum OutCipher {
    None,
    Gcm {
        cipher: AesGcm,
        iv: [u8; 12],
    },
    Ctr {
        stream: AesCtr,
        mac_key: Vec<u8>,
    },
}

/// Keys derived by the KEX for one direction.
pub struct DirectionKeys {
    pub cipher: CipherAlgorithm,
    pub encryption_key: Vec<u8>,
    pub iv: Vec<u8>,
    pub mac: MacAlgorithm,
    pub mac_key: Vec<u8>,
}

impl Drop for DirectionKeys {
    fn drop(&mut self) {
        cng::secure_zero(&mut self.encryption_key);
        cng::secure_zero(&mut self.mac_key);
    }
}

fn make_inbound(keys: DirectionKeys) -> Result<InCipher, String> {
    match keys.cipher {
        CipherAlgorithm::Aes256Gcm => {
            if keys.iv.len() < 12 {
                return Err("GCM IV 太短 (GCM IV too short)".to_string());
            }
            let mut iv = [0u8; 12];
            iv.copy_from_slice(&keys.iv[..12]);
            Ok(InCipher::Gcm {
                cipher: AesGcm::new(&keys.encryption_key)?,
                iv,
            })
        }
        CipherAlgorithm::Aes128Ctr => Ok(InCipher::Ctr {
            stream: AesCtr::new(&keys.encryption_key, &keys.iv)?,
            mac_key: keys.mac_key.clone(),
        }),
    }
}

fn make_outbound(keys: DirectionKeys) -> Result<OutCipher, String> {
    match keys.cipher {
        CipherAlgorithm::Aes256Gcm => {
            if keys.iv.len() < 12 {
                return Err("GCM IV 太短 (GCM IV too short)".to_string());
            }
            let mut iv = [0u8; 12];
            iv.copy_from_slice(&keys.iv[..12]);
            Ok(OutCipher::Gcm {
                cipher: AesGcm::new(&keys.encryption_key)?,
                iv,
            })
        }
        CipherAlgorithm::Aes128Ctr => Ok(OutCipher::Ctr {
            stream: AesCtr::new(&keys.encryption_key, &keys.iv)?,
            mac_key: keys.mac_key.clone(),
        }),
    }
}

/// Increments the 8-byte big-endian invocation counter in the last 8 bytes of the nonce.
fn increment_gcm_nonce(iv: &mut [u8; 12]) {
    for byte in iv[4..].iter_mut().rev() {
        let (next, carry) = byte.overflowing_add(1);
        *byte = next;
        if !carry {
            return;
        }
    }
}

fn sequence_prefix(seq: u32) -> [u8; 4] {
    seq.to_be_bytes()
}

/// SSH transport over one TCP stream: framing, ciphers, MACs and sequence numbers.
pub struct Transport {
    stream: TcpStream,
    in_seq: u32,
    out_seq: u32,
    in_cipher: InCipher,
    out_cipher: OutCipher,
    strict_kex: bool,
    last_inbound: Instant,
    last_outbound: Instant,
    pub bytes_in: u64,
    pub bytes_out: u64,
}

impl Transport {
    pub fn new(stream: TcpStream, read_timeout: Duration) -> Result<Self, String> {
        stream
            .set_read_timeout(Some(read_timeout))
            .ok();
        stream.set_write_timeout(Some(read_timeout)).ok();
        stream
            .set_nodelay(true)
            .map_err(|error| format!("無法設定 TCP_NODELAY: {}", error))?;
        Ok(Self {
            stream,
            in_seq: 0,
            out_seq: 0,
            in_cipher: InCipher::None,
            out_cipher: OutCipher::None,
            strict_kex: false,
            last_inbound: Instant::now(),
            last_outbound: Instant::now(),
            bytes_in: 0,
            bytes_out: 0,
        })
    }

    pub fn set_strict_kex(&mut self, enabled: bool) {
        self.strict_kex = enabled;
    }

    /// Runs the RFC 4253 §4.2 version exchange on this transport's socket.
    pub fn exchange_versions(&mut self, timeout: Duration) -> Result<(String, Vec<String>), String> {
        super::transport::version_exchange(&mut self.stream, timeout)
    }

    pub fn strict_kex(&self) -> bool {
        self.strict_kex
    }

    pub fn install_outbound(&mut self, keys: DirectionKeys) -> Result<(), String> {
        self.out_cipher = make_outbound(keys)?;
        if self.strict_kex {
            self.out_seq = 0;
        }
        Ok(())
    }

    pub fn install_inbound(&mut self, keys: DirectionKeys) -> Result<(), String> {
        self.in_cipher = make_inbound(keys)?;
        if self.strict_kex {
            self.in_seq = 0;
        }
        Ok(())
    }

    pub fn reset_sequences(&mut self) {
        self.in_seq = 0;
        self.out_seq = 0;
    }

    pub fn local_addr(&self) -> std::io::Result<std::net::SocketAddr> {
        self.stream.local_addr()
    }

    pub fn shutdown(&mut self) {
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }

    pub fn idle_for(&self) -> Duration {
        self.last_inbound.elapsed()
    }

    pub fn seconds_since_inbound(&self) -> u64 {
        self.last_inbound.elapsed().as_secs()
    }

    pub fn seconds_since_outbound(&self) -> u64 {
        self.last_outbound.elapsed().as_secs()
    }

    /// Reads one packet and returns its payload. A socket timeout mid-packet is fatal: SSH has
    /// no way to "resume" a partial packet, so the session is declared dead.
    pub fn read_packet(&mut self) -> Result<Vec<u8>, String> {
        let seq = self.in_seq;
        let mut length_bytes = [0u8; 4];
        let payload;

        match &mut self.in_cipher {
            InCipher::None => {
                read_exact_timeout(&mut self.stream, &mut length_bytes)?;
                let length = u32::from_be_bytes(length_bytes) as usize;
                if length == 0 || length > MAX_PACKET_LENGTH {
                    return Err(format!(
                        "SSH 封包長度無效: {} (invalid packet length)",
                        length
                    ));
                }
                let mut body = vec![0u8; length];
                read_exact_timeout(&mut self.stream, &mut body)?;
                payload = open_packet_body(&body)?.to_vec();
                self.bytes_in += (4 + length) as u64;
            }
            InCipher::Gcm { cipher, iv } => {
                read_exact_timeout(&mut self.stream, &mut length_bytes)?;
                let length = u32::from_be_bytes(length_bytes) as usize;
                if length == 0 || length > MAX_PACKET_LENGTH {
                    return Err(format!(
                        "SSH 封包長度無效: {} (invalid packet length)",
                        length
                    ));
                }
                let nonce = *iv;
                increment_gcm_nonce(iv);
                let mut ciphertext = vec![0u8; length];
                read_exact_timeout(&mut self.stream, &mut ciphertext)?;
                let mut tag = [0u8; GCM_TAG_LEN];
                read_exact_timeout(&mut self.stream, &mut tag)?;
                let body = cipher.decrypt(&nonce, &length_bytes, &ciphertext, &tag)?;
                payload = open_packet_body(&body)?.to_vec();
                self.bytes_in += (4 + length + GCM_TAG_LEN) as u64;
            }
            InCipher::Ctr { stream, mac_key } => {
                read_exact_timeout(&mut self.stream, &mut length_bytes)?;
                stream.apply_keystream(&mut length_bytes)?;
                let length = u32::from_be_bytes(length_bytes) as usize;
                if length == 0 || length > MAX_PACKET_LENGTH {
                    return Err(format!(
                        "SSH 封包長度無效: {} (invalid packet length)",
                        length
                    ));
                }
                let mut body = vec![0u8; length];
                read_exact_timeout(&mut self.stream, &mut body)?;
                let mut mac = vec![0u8; MAC_SHA256_LEN];
                read_exact_timeout(&mut self.stream, &mut mac)?;
                stream.apply_keystream(&mut body)?;
                let mut plaintext = Vec::with_capacity(4 + length);
                plaintext.extend_from_slice(&length_bytes);
                plaintext.extend_from_slice(&body);
                let seq_bytes = sequence_prefix(seq);
                let expected = cng::hmac_sha256(mac_key, &[&seq_bytes, &plaintext])?;
                if !cng::constant_time_compare(&expected, &mac) {
                    return Err(
                        "SSH MAC 驗證失敗 (SSH MAC verification failed)".to_string()
                    );
                }
                payload = open_packet_body(&body)?.to_vec();
                self.bytes_in += (4 + length + MAC_SHA256_LEN) as u64;
            }
        }

        self.in_seq = self.in_seq.wrapping_add(1);
        self.last_inbound = Instant::now();
        Ok(payload)
    }

    /// Frames and encrypts one payload, writing it to the socket.
    pub fn write_packet(&mut self, payload: &[u8]) -> Result<(), String> {
        let seq = self.out_seq;
        let seq_bytes = sequence_prefix(seq);
        let written;

        match &mut self.out_cipher {
            OutCipher::None => {
                let body = build_packet_body(payload, 8)?;
                let length = body.len() as u32;
                let mut packet = Vec::with_capacity(4 + body.len());
                put_u32(&mut packet, length);
                packet.extend_from_slice(&body);
                write_all_timeout(&mut self.stream, &packet)?;
                written = packet.len();
            }
            OutCipher::Gcm { cipher, iv } => {
                let body = build_packet_body_aead(payload, 16)?;
                let length = body.len() as u32;
                let length_bytes = length.to_be_bytes();
                let nonce = *iv;
                increment_gcm_nonce(iv);
                let (ciphertext, tag) = cipher.encrypt(&nonce, &length_bytes, &body)?;
                let mut packet = Vec::with_capacity(4 + ciphertext.len() + GCM_TAG_LEN);
                packet.extend_from_slice(&length_bytes);
                packet.extend_from_slice(&ciphertext);
                packet.extend_from_slice(&tag);
                write_all_timeout(&mut self.stream, &packet)?;
                written = packet.len();
            }
            OutCipher::Ctr { stream, mac_key } => {
                let body = build_packet_body(payload, 16)?;
                let length = body.len() as u32;
                let mut plaintext = Vec::with_capacity(4 + body.len());
                put_u32(&mut plaintext, length);
                plaintext.extend_from_slice(&body);
                let mac = cng::hmac_sha256(mac_key, &[&seq_bytes, &plaintext])?;
                stream.apply_keystream(&mut plaintext)?;
                let mut packet = plaintext;
                packet.extend_from_slice(&mac);
                write_all_timeout(&mut self.stream, &packet)?;
                written = packet.len();
            }
        }

        self.out_seq = self.out_seq.wrapping_add(1);
        self.last_outbound = Instant::now();
        self.bytes_out += written as u64;
        Ok(())
    }

    /// Sends `SSH_MSG_DISCONNECT` (best effort; a dead socket is ignored) and shuts down.
    pub fn disconnect(&mut self, reason_code: u32, description: &str) {
        let mut payload = Vec::new();
        payload.push(super::MSG_DISCONNECT);
        put_u32(&mut payload, reason_code);
        super::wire::put_str(&mut payload, description);
        super::wire::put_str(&mut payload, "");
        let _ = self.write_packet(&payload);
        self.shutdown();
    }

    pub fn read_raw_payload(&mut self) -> Result<Vec<u8>, String> {
        self.read_packet()
    }

    /// Reads a packet and returns its message id plus the rest of the payload.
    pub fn read_message(&mut self) -> Result<(u8, Vec<u8>), String> {
        let payload = self.read_packet()?;
        if payload.is_empty() {
            return Err("SSH 訊息為空 (empty SSH message)".to_string());
        }
        Ok((payload[0], payload[1..].to_vec()))
    }

    pub fn write_message(&mut self, message_id: u8, body: &[u8]) -> Result<(), String> {
        let mut payload = Vec::with_capacity(1 + body.len());
        payload.push(message_id);
        payload.extend_from_slice(body);
        self.write_packet(&payload)
    }
}

/// Reads a `string` from a message body and errors if anything follows it.
pub fn read_exact_string<'a>(reader: &mut Reader<'a>, context: &str) -> Result<&'a [u8], String> {
    let value = reader.string()?;
    if !reader.is_empty() {
        return Err(format!("{}: 多餘資料 (unexpected trailing data)", context));
    }
    Ok(value)
}

/// Maps a negotiated cipher to its SSH block size (16 for both of our ciphers).
pub fn negotiated_block_size(cipher: CipherAlgorithm) -> usize {
    cipher.block_size()
}

/// True when the curve is known to this build (diagnostics helper).
pub fn curve_supported(curve: EcCurve) -> bool {
    match curve {
        EcCurve::P256 => true,
        EcCurve::Curve25519 => cng::platform_support()
            .map(|support| support.curve25519)
            .unwrap_or(false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn padding_arithmetic_matches_rfc_4253() {
        for block in [8usize, 16] {
            for payload_len in 0..200usize {
                let pad = padding_length(payload_len, block);
                assert!((MIN_PADDING..=MAX_PADDING).contains(&pad));
                assert_eq!((4 + 1 + payload_len + pad) % block, 0);
                assert!(pad < block + MIN_PADDING);
            }
        }
    }

    #[test]
    fn packet_body_round_trip_and_rejects() {
        for payload_len in [0usize, 1, 15, 16, 31, 1000] {
            let payload = vec![0xA5u8; payload_len];
            let body = build_packet_body(&payload, 16).unwrap();
            assert_eq!((4 + body.len()) % 16, 0);
            assert_eq!(open_packet_body(&body).unwrap(), &payload[..]);
        }

        assert!(open_packet_body(&[]).is_err());
        assert!(open_packet_body(&[3, 1, 2, 3, 4, 5, 6, 7]).is_err(), "padding < 4");
        assert!(open_packet_body(&[255, 1]).is_err(), "padding overruns");
        // padding must leave at least one payload byte? RFC allows empty payload, so
        // pad == body.len()-1 is accepted and yields an empty payload.
        assert!(open_packet_body(&[4, 0, 0, 0, 0]).unwrap().is_empty());
    }

    #[test]
    fn identification_lines_are_recognised() {
        assert_eq!(
            parse_identification(b"SSH-2.0-OpenSSH_9.5\r"),
            Some("SSH-2.0-OpenSSH_9.5".to_string())
        );
        assert_eq!(
            parse_identification(b"SSH-2.0-SuperCopy_1.0"),
            Some("SSH-2.0-SuperCopy_1.0".to_string())
        );
        assert!(parse_identification(b"SSH-1.99-old").is_some());
        assert!(parse_identification(b"welcome to the server").is_none());
        assert!(parse_identification(&[0xff, 0xfe]).is_none());
    }

    #[test]
    fn ciphers_and_macs_report_their_parameters() {
        assert_eq!(CipherAlgorithm::Aes256Gcm.key_len(), 32);
        assert_eq!(CipherAlgorithm::Aes256Gcm.mac_len(), 0);
        assert_eq!(CipherAlgorithm::Aes128Ctr.key_len(), 16);
        assert_eq!(CipherAlgorithm::Aes128Ctr.mac_len(), 32);
        assert_eq!(
            CipherAlgorithm::from_name("aes128-ctr"),
            Some(CipherAlgorithm::Aes128Ctr)
        );
        assert_eq!(MacAlgorithm::from_name("hmac-sha2-256"), Some(MacAlgorithm::HmacSha256));
        assert_eq!(MacAlgorithm::from_name("hmac-md5"), None);
        // The 12-byte GCM nonce is a 4-byte fixed field followed by an 8-byte big-endian
        // invocation counter: only the counter increments.
        let mut nonce = [0u8, 0, 0, 0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01];
        increment_gcm_nonce(&mut nonce);
        assert_eq!(nonce, [0, 0, 0, 0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02]);

        // A carry propagates across the whole 8-byte counter, not into the fixed field.
        let mut nonce = [0u8, 0, 0, 0, 0x00, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff];
        increment_gcm_nonce(&mut nonce);
        assert_eq!(nonce, [0, 0, 0, 0, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00]);

        // Counter wrap leaves the fixed field untouched (RFC 5288: the counter must not wrap
        // into the salt; the caller re-keys before that can happen).
        let mut nonce = [0x11, 0x22, 0x33, 0x44, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff];
        increment_gcm_nonce(&mut nonce);
        assert_eq!(nonce, [0x11, 0x22, 0x33, 0x44, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00]);
    }
}
