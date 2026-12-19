//! Custom 16-byte little-endian binary packet framing, Win32 CNG SHA-256 streaming hasher,
//! zero-allocation 64 KiB payload streaming, hand-written JSON manifest serialization, and
//! path-traversal sanitization for P2P LAN file transfer.

pub use crate::core::crypto_hash::CngSha256;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

/// Magic header prefix `"SC"` (`[0x53, 0x43]`).
pub const MAGIC_BYTES: [u8; 2] = [0x53, 0x43];
/// Binary framing wire version (`0x01`).
pub const PROTOCOL_VERSION: u8 = 0x01;
/// Fixed 64 KiB streaming chunk size so `FileDataChunk` never allocates `payload_len` on the heap.
pub const STREAM_CHUNK_SIZE: usize = 65_536;
/// Safety cap for control JSON payloads (`16 MiB`).
pub const MAX_CONTROL_PAYLOAD_LEN: u64 = 16 * 1024 * 1024;

/// Wire message type inside the 16-byte [`PacketHeader`].
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MsgType {
    /// `0x01` — Session token + worker thread ID handshake.
    HelloHandshake = 0x01,
    /// `0x02` — Hand-written JSON manifest offer (files, sizes, mtimes, 4-digit PIN).
    ManifestOffer = 0x02,
    /// `0x03` — Receiver accepts offer + returns `.scpart` resume byte offsets per `file_id`.
    ManifestAccept = 0x03,
    /// `0x04` — Receiver declines transfer offer.
    ManifestReject = 0x04,
    /// `0x05` — Worker declares target `file_id` and 8-byte little-endian starting `offset: u64`.
    FileSeekStart = 0x05,
    /// `0x06` — Raw binary file stream chunk (typically `64 KiB – 256 KiB`).
    FileDataChunk = 0x06,
    /// `0x07` — Sender finished file stream; payload is the 32-byte raw SHA-256 digest.
    FileVerifyEnd = 0x07,
    /// `0x08` — Receiver confirms SHA-256 match + rename (`1`) or mismatch (`0`).
    FileVerifyAck = 0x08,
    /// `0x09` — Sender requests RUDP high-speed data channel for `file_id`.
    UdpStreamOffer = 0x09,
    /// `0x0A` — Receiver replies with 2-byte little-endian UDP port ready to receive RUDP frames.
    UdpStreamPortAck = 0x0A,
    /// `0x0B` — Receiver confirms that every file was finalized (written + renamed) after the
    /// last `FileVerifyAck`; the sender may show the completed screen.
    TransferCompleteAck = 0x0B,
    /// `0x0C` — Persistent-session heartbeat request.
    SessionPing = 0x0C,
    /// `0x0D` — Response to a [`MsgType::SessionPing`].
    SessionPong = 0x0D,
    /// `0x0E` — Peer is closing the persistent session; the other side may release the code.
    SessionClose = 0x0E,
    /// `0x0F` — LAN initiator upgrades a single TCP connection to a persistent full-duplex session.
    DuplexStreamOpen = 0x0F,
    /// `0x10` — LAN responder accepts upgrade into a persistent full-duplex session.
    DuplexStreamReady = 0x10,
}

impl MsgType {
    /// Converts a raw byte into a validated [`MsgType`].
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0x01 => Some(Self::HelloHandshake),
            0x02 => Some(Self::ManifestOffer),
            0x03 => Some(Self::ManifestAccept),
            0x04 => Some(Self::ManifestReject),
            0x05 => Some(Self::FileSeekStart),
            0x06 => Some(Self::FileDataChunk),
            0x07 => Some(Self::FileVerifyEnd),
            0x08 => Some(Self::FileVerifyAck),
            0x09 => Some(Self::UdpStreamOffer),
            0x0A => Some(Self::UdpStreamPortAck),
            0x0B => Some(Self::TransferCompleteAck),
            0x0C => Some(Self::SessionPing),
            0x0D => Some(Self::SessionPong),
            0x0E => Some(Self::SessionClose),
            0x0F => Some(Self::DuplexStreamOpen),
            0x10 => Some(Self::DuplexStreamReady),
            _ => None,
        }
    }
}

/// Fixed 16-byte little-endian packet header sent before every frame payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PacketHeader {
    pub magic: [u8; 2],
    pub version: u8,
    pub msg_type: MsgType,
    pub file_id: u32,
    pub payload_len: u64,
}

impl PacketHeader {
    /// Creates a new [`PacketHeader`] with canonical `"SC"` magic and version `0x01`.
    pub fn new(msg_type: MsgType, file_id: u32, payload_len: u64) -> Self {
        Self {
            magic: MAGIC_BYTES,
            version: PROTOCOL_VERSION,
            msg_type,
            file_id,
            payload_len,
        }
    }

    /// Encodes this header into its exact 16-byte little-endian wire representation.
    pub fn to_bytes(&self) -> [u8; 16] {
        let mut out = [0u8; 16];
        out[0] = self.magic[0];
        out[1] = self.magic[1];
        out[2] = self.version;
        out[3] = self.msg_type as u8;
        out[4..8].copy_from_slice(&self.file_id.to_le_bytes());
        out[8..16].copy_from_slice(&self.payload_len.to_le_bytes());
        out
    }

    /// Decodes and validates a 16-byte wire header, rejecting invalid magic, version, or message type.
    pub fn from_bytes(buf: &[u8; 16]) -> Result<Self, String> {
        if buf[0..2] != MAGIC_BYTES {
            return Err(format!(
                "Invalid packet magic: [{:#04x}, {:#04x}]",
                buf[0], buf[1]
            ));
        }
        if buf[2] != PROTOCOL_VERSION {
            return Err(format!("Unsupported protocol version: {:#04x}", buf[2]));
        }
        let Some(msg_type) = MsgType::from_u8(buf[3]) else {
            return Err(format!("Unknown message type: {:#04x}", buf[3]));
        };
        let file_id = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
        let payload_len = u64::from_le_bytes([
            buf[8], buf[9], buf[10], buf[11], buf[12], buf[13], buf[14], buf[15],
        ]);
        Ok(Self {
            magic: MAGIC_BYTES,
            version: PROTOCOL_VERSION,
            msg_type,
            file_id,
            payload_len,
        })
    }

    /// Writes the 16-byte header to `writer`.
    pub fn write_to<W: Write>(&self, writer: &mut W) -> Result<(), String> {
        let bytes = self.to_bytes();
        writer
            .write_all(&bytes)
            .map_err(|e| format!("Failed to write packet header: {e}"))
    }

    /// Reads and validates a 16-byte header from `reader`.
    pub fn read_from<R: Read>(reader: &mut R) -> Result<Self, String> {
        let mut buf = [0u8; 16];
        reader
            .read_exact(&mut buf)
            .map_err(|e| format!("Failed to read packet header: {e}"))?;
        Self::from_bytes(&buf)
    }
}

/// Zero-allocation streaming copy of `payload_len` bytes from `reader` into `writer`,
/// updating `hasher` in-flight using a fixed 64 KiB stack buffer.
pub fn stream_payload_to_writer<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    payload_len: u64,
    mut hasher: Option<&mut CngSha256>,
) -> Result<u64, String> {
    let mut buf = [0u8; STREAM_CHUNK_SIZE];
    let mut remaining = payload_len;
    let mut total_written = 0u64;
    while remaining > 0 {
        let to_read = (remaining.min(STREAM_CHUNK_SIZE as u64)) as usize;
        reader
            .read_exact(&mut buf[..to_read])
            .map_err(|e| format!("Stream read interrupted: {e}"))?;
        if let Some(h) = hasher.as_deref_mut() {
            h.update(&buf[..to_read])?;
        }
        writer
            .write_all(&buf[..to_read])
            .map_err(|e| format!("Disk write error: {e}"))?;
        remaining -= to_read as u64;
        total_written += to_read as u64;
    }
    Ok(total_written)
}

/// Sanitizes a relative manifest path, strictly rejecting `..`, leading `/` or `\`, drive colons,
/// and control characters to prevent directory traversal attacks.
pub fn sanitize_relative_path(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Empty relative path in manifest".to_string());
    }
    if trimmed.starts_with('/') || trimmed.starts_with('\\') || trimmed.contains(':') {
        return Err(format!("Absolute or drive-prefixed path rejected: {trimmed}"));
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err("Control character in relative path rejected".to_string());
    }
    let normalized = trimmed.replace('\\', "/");
    let mut out = PathBuf::new();
    for part in normalized.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            return Err(format!("Path traversal '..' rejected: {trimmed}"));
        }
        out.push(part);
    }
    if out.as_os_str().is_empty() {
        return Err("Relative path resolved to empty".to_string());
    }
    for comp in out.components() {
        if !matches!(comp, Component::Normal(_)) {
            return Err(format!("Non-normal path component rejected: {trimmed}"));
        }
    }
    // Reject reserved Windows DOS device names in any path component.
    for comp in out.components() {
        if let Component::Normal(os) = comp {
            let s = os.to_string_lossy();
            let stem = s.split('.').next().unwrap_or(&s).to_ascii_uppercase();
            if matches!(
                stem.as_str(),
                "CON"
                    | "PRN"
                    | "AUX"
                    | "NUL"
                    | "COM1"
                    | "COM2"
                    | "COM3"
                    | "COM4"
                    | "COM5"
                    | "COM6"
                    | "COM7"
                    | "COM8"
                    | "COM9"
                    | "LPT1"
                    | "LPT2"
                    | "LPT3"
                    | "LPT4"
                    | "LPT5"
                    | "LPT6"
                    | "LPT7"
                    | "LPT8"
                    | "LPT9"
            ) {
                return Err(format!("Reserved Windows device name rejected: {trimmed}"));
            }
        }
    }
    Ok(out)
}

/// Resolves a manifest relative path under `dest_root`, enforcing both lexical sanitization
/// and canonical containment inside `dest_root` so no file or directory can escape.
pub fn resolve_safe_destination_path(dest_root: &Path, raw_rel: &str) -> Result<PathBuf, String> {
    let safe_rel = sanitize_relative_path(raw_rel)?;
    let root_canon = std::fs::canonicalize(dest_root).ok();
    let base = root_canon.as_deref().unwrap_or(dest_root);
    let candidate = base.join(&safe_rel);
    if !candidate.starts_with(base) {
        return Err(format!(
            "Resolved destination escapes target directory: {}",
            raw_rel
        ));
    }
    // Also verify both the leaf (if it already exists as a symlink/reparse point) and the deepest
    // existing ancestor stay within canonical_root (blocks symlink escapes & leaf-symlink overwrites).
    if let Some(canon_root) = root_canon.as_deref() {
        if let Ok(meta) = std::fs::symlink_metadata(&candidate) {
            if meta.file_type().is_symlink() {
                let canon_leaf = std::fs::canonicalize(&candidate).map_err(|_| {
                    format!("Refusing to overwrite unresolved symlink: {}", raw_rel)
                })?;
                if !canon_leaf.starts_with(canon_root) {
                    return Err(format!(
                        "Destination leaf symlink escapes target directory: {}",
                        raw_rel
                    ));
                }
            }
        }
        let mut probe = candidate.as_path();
        while let Some(parent) = probe.parent() {
            if parent.exists() {
                if let Ok(canon_parent) = std::fs::canonicalize(parent) {
                    if !canon_parent.starts_with(canon_root) {
                        return Err(format!(
                            "Canonical parent escapes target directory: {}",
                            raw_rel
                        ));
                    }
                }
                break;
            }
            probe = parent;
        }
    }
    Ok(candidate)
}

/// Handshake JSON payload for `MsgType::HelloHandshake (0x01)` carrying `sessionId` (u32)
/// and `clientInstanceId` (16-byte UUID string) for Share Code sessions and reconnect locking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareHandshakePayload {
    pub session_id: u32,
    pub client_instance_id: String,
    pub accepted: bool,
    pub reason: String,
}

impl ShareHandshakePayload {
    pub fn to_json(&self) -> String {
        format!(
            "{{\"sessionId\":{},\"clientInstanceId\":\"{}\",\"accepted\":{},\"reason\":\"{}\"}}",
            self.session_id,
            json_escape(&self.client_instance_id),
            if self.accepted { 1 } else { 0 },
            json_escape(&self.reason),
        )
    }

    pub fn from_json(json: &str) -> Result<Self, String> {
        let session_id = extract_json_u64(json, "sessionId")
            .ok_or_else(|| "Missing sessionId in handshake".to_string())? as u32;
        let client_instance_id = extract_json_str(json, "clientInstanceId")
            .ok_or_else(|| "Missing clientInstanceId in handshake".to_string())?;
        let accepted = extract_json_u64(json, "accepted").unwrap_or(0) != 0;
        let reason = extract_json_str(json, "reason").unwrap_or_default();
        Ok(Self {
            session_id,
            client_instance_id,
            accepted,
            reason,
        })
    }
}

/// Metadata for a single file inside a [`ManifestOffer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestFileEntry {
    pub file_id: u32,
    pub relative_path: String,
    pub size: u64,
    pub last_write_time_100ns: u64,
}

/// Hand-written JSON payload for `MsgType::ManifestOffer (0x02)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestOffer {
    pub session_token: String,
    pub sender_hostname: String,
    pub sender_ip: String,
    pub pin: String,
    pub total_bytes: u64,
    pub files: Vec<ManifestFileEntry>,
    /// True when the top-level payload the user sent was a folder (or contained one). Used only
    /// for the receiver's PC→PC illustration; older peers omit it and default to false.
    pub payload_is_dir: bool,
    /// Sender's active transport mode (`"tcp"`, `"udp"`, `"auto"`, or `""` for legacy peers).
    pub transport_mode: String,
}

/// Existing `.scpart` byte offset reported by the receiver for resumable transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResumeOffset {
    pub file_id: u32,
    pub offset: u64,
}

/// Hand-written JSON payload for `MsgType::DuplexStreamOpen (0x0F)` and `DuplexStreamReady (0x10)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplexStreamHello {
    pub session_token: String,
    pub hostname: String,
    pub pin: String,
    pub duplex: bool,
    pub transport_mode: String,
}

impl DuplexStreamHello {
    pub fn to_json(&self) -> String {
        format!(
            "{{\"session_token\":\"{}\",\"hostname\":\"{}\",\"pin\":\"{}\",\"duplex\":{},\"transport_mode\":\"{}\"}}",
            json_escape(&self.session_token),
            json_escape(&self.hostname),
            json_escape(&self.pin),
            if self.duplex { 1 } else { 0 },
            json_escape(&self.transport_mode),
        )
    }

    pub fn from_json(json: &str) -> Result<Self, String> {
        let session_token =
            extract_json_str(json, "session_token").unwrap_or_default();
        let hostname =
            extract_json_str(json, "hostname").unwrap_or_else(|| "Peer".to_string());
        let pin = extract_json_str(json, "pin").unwrap_or_default();
        let duplex = extract_json_u64(json, "duplex").unwrap_or(0) != 0;
        let transport_mode =
            extract_json_str(json, "transport_mode").unwrap_or_default();
        Ok(Self {
            session_token,
            hostname,
            pin,
            duplex,
            transport_mode,
        })
    }
}

/// Hand-written JSON payload for `MsgType::ManifestAccept (0x03)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestAccept {
    pub session_token: String,
    pub worker_streams: u8,
    pub resume_offsets: Vec<ResumeOffset>,
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

fn extract_json_str(src: &str, key: &str) -> Option<String> {
    let pat = format!("\"{key}\"");
    let pos = src.find(&pat)?;
    let after_key = &src[pos + pat.len()..];
    let colon = after_key.find(':')?;
    let rest = after_key[colon + 1..].trim_start();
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
                match esc {
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    other => out.push(other),
                }
            }
        } else {
            out.push(c);
        }
    }
    None
}

fn extract_json_u64(src: &str, key: &str) -> Option<u64> {
    let pat = format!("\"{key}\":");
    let pos = src.find(&pat)?;
    let rest = src[pos + pat.len()..].trim_start();
    let digits: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse::<u64>().ok()
}

impl ManifestOffer {
    /// Serializes this offer to lightweight UTF-8 JSON without external crates.
    pub fn to_json(&self) -> String {
        let mut s = String::from("{");
        s.push_str(&format!(
            "\"session_token\":\"{}\",\"sender_hostname\":\"{}\",\"sender_ip\":\"{}\",\"pin\":\"{}\",\"total_bytes\":{},\"payload_is_dir\":{},\"transport_mode\":\"{}\",\"files\":[",
            json_escape(&self.session_token),
            json_escape(&self.sender_hostname),
            json_escape(&self.sender_ip),
            json_escape(&self.pin),
            self.total_bytes,
            if self.payload_is_dir { 1 } else { 0 },
            json_escape(&self.transport_mode)
        ));
        for (i, f) in self.files.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            s.push_str(&format!(
                "{{\"file_id\":{},\"relative_path\":\"{}\",\"size\":{},\"last_write_time_100ns\":{}}}",
                f.file_id,
                json_escape(&f.relative_path),
                f.size,
                f.last_write_time_100ns
            ));
        }
        s.push_str("]}");
        s
    }

    /// Parses a [`ManifestOffer`] from JSON and validates every relative path.
    pub fn from_json(json: &str) -> Result<Self, String> {
        let session_token =
            extract_json_str(json, "session_token").ok_or("Missing session_token")?;
        let sender_hostname =
            extract_json_str(json, "sender_hostname").unwrap_or_else(|| "Peer".to_string());
        let sender_ip = extract_json_str(json, "sender_ip").unwrap_or_default();
        let pin = extract_json_str(json, "pin").unwrap_or_default();
        let total_bytes = extract_json_u64(json, "total_bytes").unwrap_or(0);
        let payload_is_dir = extract_json_u64(json, "payload_is_dir").unwrap_or(0) != 0;
        let transport_mode = extract_json_str(json, "transport_mode").unwrap_or_default();

        let mut files = Vec::new();
        if let Some(arr_pos) = json.find("\"files\"") {
            let after = &json[arr_pos..];
            if let (Some(open), Some(close)) = (after.find('['), after.rfind(']')) {
                if open < close {
                    let body = &after[open + 1..close];
                    // Scan balanced JSON objects while respecting quoted strings & escapes so
                    // filenames containing `}` (e.g. `{GUID}` folders) never truncate the entry.
                    let bytes = body.as_bytes();
                    let mut i = 0usize;
                    let mut in_str = false;
                    let mut escaped = false;
                    let mut depth = 0usize;
                    let mut obj_start = None;
                    while i < bytes.len() {
                        let b = bytes[i];
                        if in_str {
                            if escaped {
                                escaped = false;
                            } else if b == b'\\' {
                                escaped = true;
                            } else if b == b'"' {
                                in_str = false;
                            }
                        } else {
                            match b {
                                b'"' => in_str = true,
                                b'{' => {
                                    if depth == 0 {
                                        obj_start = Some(i);
                                    }
                                    depth += 1;
                                }
                                b'}' => {
                                    if depth > 0 {
                                        depth -= 1;
                                        if depth == 0 {
                                            if let Some(s) = obj_start.take() {
                                                let obj = &body[s..=i];
                                                let file_id = extract_json_u64(obj, "file_id")
                                                    .ok_or("Missing file_id")?
                                                    as u32;
                                                let rel = extract_json_str(obj, "relative_path")
                                                    .ok_or("Missing relative_path")?;
                                                let _ = sanitize_relative_path(&rel)?;
                                                let size =
                                                    extract_json_u64(obj, "size").unwrap_or(0);
                                                let mtime = extract_json_u64(
                                                    obj,
                                                    "last_write_time_100ns",
                                                )
                                                .unwrap_or(0);
                                                files.push(ManifestFileEntry {
                                                    file_id,
                                                    relative_path: rel,
                                                    size,
                                                    last_write_time_100ns: mtime,
                                                });
                                            }
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                        i += 1;
                    }
                }
            }
        }
        Ok(Self {
            session_token,
            sender_hostname,
            sender_ip,
            pin,
            total_bytes,
            files,
            payload_is_dir,
            transport_mode,
        })
    }
}

impl ManifestAccept {
    /// Serializes this accept response to lightweight UTF-8 JSON.
    pub fn to_json(&self) -> String {
        let mut s = format!(
            "{{\"session_token\":\"{}\",\"worker_streams\":{},\"resume_offsets\":[",
            json_escape(&self.session_token),
            self.worker_streams
        );
        for (i, r) in self.resume_offsets.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            s.push_str(&format!(
                "{{\"file_id\":{},\"offset\":{}}}",
                r.file_id, r.offset
            ));
        }
        s.push_str("]}");
        s
    }

    /// Parses a [`ManifestAccept`] from JSON.
    pub fn from_json(json: &str) -> Result<Self, String> {
        let session_token =
            extract_json_str(json, "session_token").ok_or("Missing session_token")?;
        let worker_streams = extract_json_u64(json, "worker_streams").unwrap_or(4).clamp(1, 8) as u8;
        let mut resume_offsets = Vec::new();
        if let Some(arr_pos) = json.find("\"resume_offsets\"") {
            let after = &json[arr_pos..];
            if let (Some(open), Some(close)) = (after.find('['), after.rfind(']')) {
                if open < close {
                    let body = &after[open + 1..close];
                    for chunk in body.split('}') {
                        let Some(obj_start) = chunk.find('{') else {
                            continue;
                        };
                        let obj = &chunk[obj_start..];
                        if let (Some(fid), Some(off)) = (
                            extract_json_u64(obj, "file_id"),
                            extract_json_u64(obj, "offset"),
                        ) {
                            resume_offsets.push(ResumeOffset {
                                file_id: fid as u32,
                                offset: off,
                            });
                        }
                    }
                }
            }
        }
        Ok(Self {
            session_token,
            worker_streams,
            resume_offsets,
        })
    }
}

/// Converts a `Path` inside `base_dir` to a forward-slash relative path string.
pub fn to_manifest_relative_path(base_dir: &Path, full_path: &Path) -> Result<String, String> {
    let rel = full_path
        .strip_prefix(base_dir)
        .map_err(|_| format!("Path {:?} is not under {:?}", full_path, base_dir))?;
    let s = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/");
    let _ = sanitize_relative_path(&s)?;
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packet_header_roundtrip_and_validation() {
        let hdr = PacketHeader::new(MsgType::FileDataChunk, 42, 10_000_000_000);
        let bytes = hdr.to_bytes();
        assert_eq!(&bytes[0..2], b"SC");
        assert_eq!(bytes[2], 0x01);
        assert_eq!(bytes[3], 0x06);
        let decoded = PacketHeader::from_bytes(&bytes).expect("valid header");
        assert_eq!(decoded, hdr);

        let mut bad_magic = bytes;
        bad_magic[0] = b'X';
        assert!(PacketHeader::from_bytes(&bad_magic).is_err());

        let mut bad_type = bytes;
        bad_type[3] = 0xFF;
        assert!(PacketHeader::from_bytes(&bad_type).is_err());
    }

    #[test]
    fn cng_sha256_matches_reference_implementation() {
        let payload = b"SuperCopy P2P LAN binary frame verification test payload 1234567890";
        let cng_digest = CngSha256::digest_bytes(payload).expect("CNG SHA-256");
        let ref_digest = crate::core::crypto_hash::sha256(payload);
        assert_eq!(cng_digest, ref_digest);
    }

    #[test]
    fn zero_alloc_stream_copies_and_hashes_multi_chunk_payload() {
        let data: Vec<u8> = (0..(STREAM_CHUNK_SIZE * 2 + 1234))
            .map(|i| (i % 251) as u8)
            .collect();
        let mut cursor = std::io::Cursor::new(&data);
        let mut out = Vec::new();
        let mut hasher = CngSha256::new().expect("hasher");
        let written =
            stream_payload_to_writer(&mut cursor, &mut out, data.len() as u64, Some(&mut hasher))
                .expect("stream");
        assert_eq!(written, data.len() as u64);
        assert_eq!(out, data);
        assert_eq!(
            hasher.finalize().expect("finalize"),
            crate::core::crypto_hash::sha256(&data)
        );
    }

    #[test]
    fn manifest_offer_and_accept_json_roundtrip() {
        let offer = ManifestOffer {
            session_token: "tok-9912".to_string(),
            sender_hostname: "DESKTOP-WIN11".to_string(),
            sender_ip: "192.168.1.50".to_string(),
            pin: "4829".to_string(),
            total_bytes: 1_048_576,
            payload_is_dir: true,
            transport_mode: "udp".to_string(),
            files: vec![
                ManifestFileEntry {
                    file_id: 0,
                    relative_path: "photos/2026/img_01.jpg".to_string(),
                    size: 524_288,
                    last_write_time_100ns: 133_500_000_000_000_000,
                },
                ManifestFileEntry {
                    file_id: 1,
                    relative_path: "docs/report \"final\".pdf".to_string(),
                    size: 524_288,
                    last_write_time_100ns: 133_500_000_000_000_001,
                },
            ],
        };
        let json = offer.to_json();
        let parsed = ManifestOffer::from_json(&json).expect("parse offer");
        assert_eq!(parsed, offer);

        let accept = ManifestAccept {
            session_token: "tok-9912".to_string(),
            worker_streams: 4,
            resume_offsets: vec![
                ResumeOffset {
                    file_id: 0,
                    offset: 65_536,
                },
                ResumeOffset {
                    file_id: 1,
                    offset: 0,
                },
            ],
        };
        let acc_json = accept.to_json();
        let acc_parsed = ManifestAccept::from_json(&acc_json).expect("parse accept");
        assert_eq!(acc_parsed, accept);
    }

    #[test]
    fn legacy_manifest_without_payload_is_dir_defaults_to_file() {
        let legacy = r#"{"session_token":"tok","sender_hostname":"PC","sender_ip":"","pin":"","total_bytes":0,"files":[]}"#;
        let offer = ManifestOffer::from_json(legacy).expect("legacy offer");
        assert!(!offer.payload_is_dir);
    }

    #[test]
    fn sanitize_relative_path_blocks_traversal_and_absolute_paths() {
        assert!(sanitize_relative_path("folder/sub/file.bin").is_ok());
        assert!(sanitize_relative_path("../secret.txt").is_err());
        assert!(sanitize_relative_path("a/../../secret.txt").is_err());
        assert!(sanitize_relative_path("/etc/passwd").is_err());
        assert!(sanitize_relative_path("\\\\server\\share\\file").is_err());
        assert!(sanitize_relative_path("C:\\Windows\\System32\\cmd.exe").is_err());
    }

    #[test]
    fn duplex_stream_hello_roundtrip_and_msg_types() {
        assert_eq!(MsgType::from_u8(0x0F), Some(MsgType::DuplexStreamOpen));
        assert_eq!(MsgType::from_u8(0x10), Some(MsgType::DuplexStreamReady));
        let hello = DuplexStreamHello {
            session_token: "dup-123".to_string(),
            hostname: "STUDIO-PC".to_string(),
            pin: "7412".to_string(),
            duplex: true,
            transport_mode: "duplex".to_string(),
        };
        let json = hello.to_json();
        let parsed = DuplexStreamHello::from_json(&json).expect("parse duplex hello");
        assert_eq!(parsed, hello);
    }
}
