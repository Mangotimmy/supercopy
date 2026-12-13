//! SFTP v3 client (draft-ietf-secsh-filexfer-02) on the CNG SSH2 transport.
//!
//! The transport (`super::SshSession`) provides one encrypted channel; this module speaks the
//! SFTP subsystem protocol over it and exposes an API analogous to
//! [`crate::core::remote::ftp::FtpSession`]: directory listing, stat/lstat, streaming
//! download/upload with progress + pause + cancel, mkdir/rmdir/remove/rename, and realpath.
//!
//! Framing: every SFTP packet is `uint32 length || byte type || payload` *inside* channel data.
//! Channel data reads may split or coalesce packets, so inbound bytes are buffered until a whole
//! packet is available. All parsers are pure functions with explicit length checks.

use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Threading::WaitForSingleObject;

use super::wire::{self, Reader};
use super::{HostKeyPolicy, HostKeyPrompter, SshOptions, SshSession};

// SSH_FXP_* packet types (draft-ietf-secsh-filexfer-02 §3).
pub const FXP_INIT: u8 = 1;
pub const FXP_VERSION: u8 = 2;
pub const FXP_OPEN: u8 = 3;
pub const FXP_CLOSE: u8 = 4;
pub const FXP_READ: u8 = 5;
pub const FXP_WRITE: u8 = 6;
pub const FXP_LSTAT: u8 = 7;
pub const FXP_FSTAT: u8 = 8;
pub const FXP_SETSTAT: u8 = 9;
pub const FXP_OPENDIR: u8 = 11;
pub const FXP_READDIR: u8 = 12;
pub const FXP_REMOVE: u8 = 13;
pub const FXP_MKDIR: u8 = 14;
pub const FXP_RMDIR: u8 = 15;
pub const FXP_REALPATH: u8 = 16;
pub const FXP_STAT: u8 = 17;
pub const FXP_RENAME: u8 = 18;
pub const FXP_READLINK: u8 = 19;
pub const FXP_SYMLINK: u8 = 20;
pub const FXP_STATUS: u8 = 101;
pub const FXP_HANDLE: u8 = 102;
pub const FXP_DATA: u8 = 103;
pub const FXP_NAME: u8 = 104;
pub const FXP_ATTRS: u8 = 105;
pub const FXP_EXTENDED: u8 = 200;
pub const FXP_EXTENDED_REPLY: u8 = 201;

// SSH_FX_* status codes.
pub const FX_OK: u32 = 0;
pub const FX_EOF: u32 = 1;
pub const FX_NO_SUCH_FILE: u32 = 2;
pub const FX_PERMISSION_DENIED: u32 = 3;
pub const FX_FAILURE: u32 = 4;
pub const FX_BAD_MESSAGE: u32 = 5;
pub const FX_NO_CONNECTION: u32 = 6;
pub const FX_CONNECTION_LOST: u32 = 7;
pub const FX_OP_UNSUPPORTED: u32 = 8;

// SSH_FXF_* open flags.
pub const FXF_READ: u32 = 0x0000_0001;
pub const FXF_WRITE: u32 = 0x0000_0002;
pub const FXF_APPEND: u32 = 0x0000_0004;
pub const FXF_CREAT: u32 = 0x0000_0008;
pub const FXF_TRUNC: u32 = 0x0000_0010;
pub const FXF_EXCL: u32 = 0x0000_0020;

// Attribute flags (§5).
pub const ATTR_SIZE: u32 = 0x0000_0001;
pub const ATTR_UIDGID: u32 = 0x0000_0002;
pub const ATTR_PERMISSIONS: u32 = 0x0000_0004;
pub const ATTR_ACMODTIME: u32 = 0x0000_0008;
pub const ATTR_EXTENDED: u32 = 0x8000_0000;

/// Maximum SFTP frame we accept from the server (channel window is 2 MiB; 1 MiB is ample and
/// still bounds a hostile peer).
pub const MAX_SFTP_PACKET: usize = 1024 * 1024;

/// `SSH_FILEXFER_VERSION` negotiated by this client.
pub const SFTP_VERSION: u32 = 3;

/// File attributes carried by NAME/ATTRS responses.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SftpAttrs {
    pub size: Option<u64>,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
    /// POSIX permissions (`st_mode`); 0 when the server omitted them.
    pub permissions: Option<u32>,
    pub atime: Option<u32>,
    pub mtime: Option<u32>,
}

impl SftpAttrs {
    pub fn is_directory(&self) -> bool {
        self.permissions.map_or(false, |mode| mode & 0o170000 == 0o040000)
    }

    pub fn is_symlink(&self) -> bool {
        self.permissions.map_or(false, |mode| mode & 0o170000 == 0o120000)
    }

    pub fn mode(&self) -> u32 {
        self.permissions.unwrap_or(0) & 0o7777
    }

    /// Encodes an empty or permission-only attribute set for OPEN/MKDIR/SETSTAT.
    pub fn encode(include_permissions: bool, include_mtime: Option<u32>) -> Vec<u8> {
        let mut flags = 0u32;
        if include_permissions {
            flags |= ATTR_PERMISSIONS;
        }
        if include_mtime.is_some() {
            flags |= ATTR_ACMODTIME;
        }
        let mut out = Vec::new();
        wire::put_u32(&mut out, flags);
        if include_permissions {
            wire::put_u32(&mut out, 0o755);
        }
        if let Some(mtime) = include_mtime {
            wire::put_u32(&mut out, mtime);
            wire::put_u32(&mut out, mtime);
        }
        out
    }
}

/// Parses the attribute block at the start of `bytes`, returning it and the consumed length.
pub fn parse_attributes(bytes: &[u8]) -> Result<(SftpAttrs, usize), String> {
    let mut reader = Reader::new(bytes);
    let flags = reader.u32()?;
    let mut attrs = SftpAttrs::default();
    if flags & ATTR_SIZE != 0 {
        attrs.size = Some(reader.u64()?);
    }
    if flags & ATTR_UIDGID != 0 {
        attrs.uid = Some(reader.u32()?);
        attrs.gid = Some(reader.u32()?);
    }
    if flags & ATTR_PERMISSIONS != 0 {
        attrs.permissions = Some(reader.u32()?);
    }
    if flags & ATTR_ACMODTIME != 0 {
        attrs.atime = Some(reader.u32()?);
        attrs.mtime = Some(reader.u32()?);
    }
    if flags & ATTR_EXTENDED != 0 {
        let count = reader.u32()?;
        for _ in 0..count.min(4096) {
            let _kind = reader.string()?;
            let _data = reader.string()?;
        }
    }
    Ok((attrs, reader.position()))
}

/// One directory entry returned by `READDIR`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SftpEntry {
    pub name: String,
    pub longname: String,
    pub is_directory: bool,
    pub is_symlink: bool,
    pub size: u64,
    pub mtime: u32,
}

/// Minimal longname fallback parser for servers that omit attributes (`ls -l`-style string).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LongnameInfo {
    pub is_directory: bool,
    pub is_symlink: bool,
    pub size: Option<u64>,
}

pub fn parse_longname(longname: &str) -> LongnameInfo {
    let tokens: Vec<&str> = longname.split_whitespace().collect();
    if tokens.is_empty() {
        return LongnameInfo::default();
    }
    let mode = tokens[0].as_bytes();
    let is_directory = mode.first() == Some(&b'd');
    let is_symlink = mode.first() == Some(&b'l');
    // Unix longname: mode links owner group size month day time name → size at index 4.
    let size = if mode.first().map_or(false, |b| b"[-dlbcps]".contains(b)) {
        tokens.get(4).and_then(|token| token.parse::<u64>().ok())
    } else {
        None
    };
    LongnameInfo {
        is_directory,
        is_symlink,
        size,
    }
}

/// Encodes one SFTP frame (length prefix + type + body).
pub fn encode_packet(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + body.len());
    wire::put_u32(&mut out, (1 + body.len()) as u32);
    out.push(kind);
    out.extend_from_slice(body);
    out
}

/// Tries to decode one SFTP frame at the start of `bytes`.
///
/// Returns `Ok(None)` when the buffer does not yet hold a complete frame, and `Ok(Some((kind,
/// body, consumed)))` when it does.
pub fn decode_packet(bytes: &[u8]) -> Result<Option<(u8, Vec<u8>, usize)>, String> {
    if bytes.len() < 4 {
        return Ok(None);
    }
    let length = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    if length == 0 || length > MAX_SFTP_PACKET {
        return Err(format!(
            "SFTP 封包長度無效: {} (invalid SFTP packet length)",
            length
        ));
    }
    let total = 4 + length;
    if bytes.len() < total {
        return Ok(None);
    }
    let kind = bytes[4];
    let body = bytes[5..total].to_vec();
    Ok(Some((kind, body, total)))
}

/// Maps an `SSH_FX_*` status to an honest, credential-free error string.
pub fn status_error(code: u32, message: &str, path: &str) -> String {
    let detail = filter_control(message.trim());
    let suffix = if detail.is_empty() {
        String::new()
    } else {
        format!(": {}", detail)
    };
    match code {
        FX_NO_SUCH_FILE => format!("SFTP: '{}' not found{}", path, suffix),
        FX_PERMISSION_DENIED => format!("SFTP: permission denied for '{}'{}", path, suffix),
        FX_OP_UNSUPPORTED => format!("SFTP: operation not supported by the server{}", suffix),
        FX_CONNECTION_LOST | FX_NO_CONNECTION => {
            format!("SFTP: connection to the server was lost{}", suffix)
        }
        FX_BAD_MESSAGE => format!("SFTP: the server rejected a malformed message{}", suffix),
        _ => format!("SFTP: operation on '{}' failed{}", path, suffix),
    }
}

fn filter_control(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
        .collect()
}

/// SFTP v3 names are UTF-8 by contract, but real servers still emit code-page bytes. Invalid
/// UTF-8 falls back to the same ANSI/code-page decoder the FTP listing uses (design §4.1).
fn decode_name(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_string(),
        Err(_) => crate::core::remote::ftp::decode_ftp_text(bytes, "Auto"),
    }
}

/// Builds the SFTP options from a site's connect options.
///
/// The host-key policy comes from the saved site (Advanced → SSH Host Key), defaulting to
/// **ask** (TOFU): an unknown key is shown to the user instead of being silently trusted. The
/// `SUPERCOPY_SFTP_KNOWN_HOSTS` environment override exists for tests and locked-down hosts.
pub fn sftp_options_from(
    ftp: &crate::core::remote::FtpConnectOptions,
    prompter: Option<Box<dyn HostKeyPrompter>>,
) -> SshOptions {
    let host_key_policy = HostKeyPolicy::from_u8(ftp.host_key_policy);
    let known_hosts_path = std::env::var_os("SUPERCOPY_SFTP_KNOWN_HOSTS").map(std::path::PathBuf::from);
    SshOptions {
        timeout_secs: ftp.timeout_secs.max(10),
        keepalive_enabled: ftp.keepalive_enabled,
        keepalive_secs: ftp.keepalive_secs,
        ip_version: ftp.ip_version,
        host_key_policy,
        use_user_known_hosts: ftp.use_user_known_hosts,
        known_hosts_path,
        preferred_kex: 0,
        public_key_path: None,
        buffer_size_kb: ftp.buffer_size_kb,
        // A prompt is only meaningful under `ask`; accept-new/strict decide without the UI.
        prompter: if host_key_policy == HostKeyPolicy::Ask {
            prompter
        } else {
            None
        },
    }
}

/// Engine defaults: the saved site's host-key policy (ask by default) against
/// `%LOCALAPPDATA%\SuperCopy\known_hosts`, with the UI prompt bridge when one is installed.
///
/// The first-use prompt/policy is wired by the site manager; an unknown key under `strict` is
/// refused with an actionable message, and headless runs under `ask` fail honestly instead of
/// silently trusting.
pub fn engine_sftp_options(host: &str, port: u16, user: Option<&str>) -> SshOptions {
    let ftp = crate::core::remote::site_connect_options(host, port, user);
    sftp_options_from(&ftp, crate::core::remote::ssh::engine_host_key_prompter())
}

/// SFTP client factory mirroring [`crate::core::remote::ftp::FtpClient`].
#[derive(Default)]
pub struct SftpClient;

impl SftpClient {
    pub fn new() -> Result<Self, String> {
        Ok(Self)
    }

    /// Connects with explicit SSH options (host-key policy, known_hosts path, key auth).
    pub fn connect_with_options(
        &self,
        host: &str,
        port: u16,
        user: &str,
        password: Option<&str>,
        options: SshOptions,
    ) -> Result<SftpSession, String> {
        SftpSession::connect(host, port, user, password, options)
    }

    /// Connects for the engine: the saved site's transport preferences and host-key policy
    /// (ask/accept-new/strict), with the UI prompt bridge when one is installed.
    pub fn connect(
        &self,
        host: &str,
        port: u16,
        user: &str,
        password: Option<&str>,
    ) -> Result<SftpSession, String> {
        let options = engine_sftp_options(host, port, Some(user));
        self.connect_with_options(host, port, user, password, options)
    }
}

/// One SFTP v3 session over an SSH channel.
pub struct SftpSession {
    ssh: SshSession,
    channel: u32,
    in_buffer: Vec<u8>,
    next_id: u32,
    server_version: u32,
    extensions: Vec<(String, Vec<u8>)>,
    realpath_home: Option<String>,
    buffer_size_kb: u32,
    disconnected: bool,
}

impl SftpSession {
    /// SSH connect + session channel + `sftp` subsystem + `SSH_FXP_INIT`.
    pub fn connect(
        host: &str,
        port: u16,
        user: &str,
        password: Option<&str>,
        options: SshOptions,
    ) -> Result<Self, String> {
        let buffer_size_kb = options.buffer_size_kb;
        let mut ssh = SshSession::connect(host, port, user, password, options)
            .map_err(|error| format!("SFTP connection to {}:{} failed: {}", host, port, error))?;
        let channel = ssh.open_session_channel()?;
        ssh.request_subsystem(channel, "sftp")
            .map_err(|error| format!("SFTP subsystem request failed: {}", error))?;
        let mut session = Self {
            ssh,
            channel,
            in_buffer: Vec::new(),
            next_id: 1,
            server_version: 0,
            extensions: Vec::new(),
            realpath_home: None,
            buffer_size_kb,
            disconnected: false,
        };
        session.init()?;
        Ok(session)
    }

    fn init(&mut self) -> Result<(), String> {
        let mut body = Vec::new();
        wire::put_u32(&mut body, SFTP_VERSION);
        self.send_frame(FXP_INIT, &body)?;
        let (kind, payload) = self.read_frame()?;
        if kind != FXP_VERSION {
            return Err(format!(
                "SFTP: expected VERSION (2), got {} (unexpected packet)",
                kind
            ));
        }
        let mut reader = Reader::new(&payload);
        let version = reader.u32()?;
        if version < 3 {
            return Err(format!(
                "SFTP: server only supports version {} (v3 is required)",
                version
            ));
        }
        self.server_version = version;
        while !reader.is_empty() {
            let name = reader.utf8()?;
            let data = reader.string_owned()?;
            self.extensions.push((name, data));
        }
        Ok(())
    }

    pub fn server_version(&self) -> u32 {
        self.server_version
    }

    pub fn extensions(&self) -> &[(String, Vec<u8>)] {
        &self.extensions
    }

    pub fn has_extension(&self, name: &str) -> bool {
        self.extensions.iter().any(|(extension, _)| extension == name)
    }

    pub fn host_key_fingerprint(&self) -> &str {
        &self.ssh.host_key().fingerprint_sha256
    }

    pub fn server_version_string(&self) -> &str {
        self.ssh.server_version()
    }

    fn next_request_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        id
    }

    fn send_frame(&mut self, kind: u8, body: &[u8]) -> Result<(), String> {
        let frame = encode_packet(kind, body);
        self.ssh.write_channel(self.channel, &frame)
    }

    /// Reads one complete SFTP frame from the channel, buffering split channel data.
    fn read_frame(&mut self) -> Result<(u8, Vec<u8>), String> {
        loop {
            if let Some((kind, body, consumed)) = decode_packet(&self.in_buffer)? {
                self.in_buffer.drain(..consumed);
                return Ok((kind, body));
            }
            let chunk = self.ssh.read_channel(self.channel, 64 * 1024)?;
            if chunk.is_empty() {
                return Err("SFTP: the server closed the channel".to_string());
            }
            self.in_buffer.extend_from_slice(&chunk);
            if self.in_buffer.len() > MAX_SFTP_PACKET + 4 {
                return Err("SFTP: inbound frame exceeds the maximum packet size".to_string());
            }
        }
    }

    fn request(&mut self, kind: u8, body: &[u8]) -> Result<u32, String> {
        let id = self.next_request_id();
        let mut payload = Vec::with_capacity(4 + body.len());
        wire::put_u32(&mut payload, id);
        payload.extend_from_slice(body);
        self.send_frame(kind, &payload)?;
        Ok(id)
    }

    /// Reads the response for `id`, returning `(kind, body-after-id)`.
    fn read_response(&mut self, id: u32) -> Result<(u8, Vec<u8>), String> {
        let (kind, payload) = self.read_frame()?;
        let mut reader = Reader::new(&payload);
        let response_id = reader.u32()?;
        if response_id != id {
            return Err(format!(
                "SFTP: response id {} does not match request {} (protocol error)",
                response_id, id
            ));
        }
        Ok((kind, reader.rest().to_vec()))
    }

    fn parse_status(body: &[u8]) -> Result<(u32, String), String> {
        let mut reader = Reader::new(body);
        let code = reader.u32()?;
        let message = reader.utf8().unwrap_or_default();
        let _language = reader.utf8().unwrap_or_default();
        Ok((code, message))
    }

    fn expect_status(&mut self, id: u32, path: &str) -> Result<(), String> {
        let (kind, body) = self.read_response(id)?;
        if kind != FXP_STATUS {
            return Err(format!(
                "SFTP: expected STATUS (101), got {} (unexpected response)",
                kind
            ));
        }
        let (code, message) = Self::parse_status(&body)?;
        if code == FX_OK {
            Ok(())
        } else {
            Err(status_error(code, &message, path))
        }
    }

    fn handle_response(&mut self, id: u32, path: &str) -> Result<Vec<u8>, String> {
        let (kind, body) = self.read_response(id)?;
        if kind == FXP_HANDLE {
            let mut reader = Reader::new(&body);
            return Ok(reader.string_owned()?);
        }
        if kind == FXP_STATUS {
            let (code, message) = Self::parse_status(&body)?;
            return Err(status_error(code, &message, path));
        }
        Err(format!(
            "SFTP: expected HANDLE (102), got {} (unexpected response)",
            kind
        ))
    }

    fn attrs_response(&mut self, kind: u8, path: &str) -> Result<SftpAttrs, String> {
        let mut body = Vec::new();
        wire::put_str(&mut body, path);
        let id = self.request(kind, &body)?;
        let (response_kind, payload) = self.read_response(id)?;
        match response_kind {
            FXP_ATTRS => Ok(parse_attributes(&payload)?.0),
            FXP_STATUS => {
                let (code, message) = Self::parse_status(&payload)?;
                Err(status_error(code, &message, path))
            }
            other => Err(format!(
                "SFTP: expected ATTRS (105), got {} (unexpected response)",
                other
            )),
        }
    }

    /// Canonicalises a path (`SSH_FXP_REALPATH`).
    pub fn realpath(&mut self, path: &str) -> Result<String, String> {
        let mut body = Vec::new();
        wire::put_str(&mut body, path);
        let id = self.request(FXP_REALPATH, &body)?;
        let (kind, payload) = self.read_response(id)?;
        match kind {
            FXP_NAME => {
                let mut reader = Reader::new(&payload);
                let _count = reader.u32()?;
                let name = decode_name(reader.string()?);
                let _longname = decode_name(reader.string().unwrap_or(&[]));
                let _attrs = parse_attributes(reader.rest())?;
                Ok(name)
            }
            FXP_STATUS => {
                let (code, message) = Self::parse_status(&payload)?;
                Err(status_error(code, &message, path))
            }
            other => Err(format!("SFTP: unexpected REALPATH response {}", other)),
        }
    }

    /// The session's home/canonical working directory (cached).
    pub fn home_directory(&mut self) -> Result<String, String> {
        if let Some(home) = &self.realpath_home {
            return Ok(home.clone());
        }
        let home = self.realpath(".")?;
        self.realpath_home = Some(home.clone());
        Ok(home)
    }

    pub fn stat(&mut self, path: &str) -> Result<SftpAttrs, String> {
        self.attrs_response(FXP_STAT, path)
    }

    pub fn lstat(&mut self, path: &str) -> Result<SftpAttrs, String> {
        self.attrs_response(FXP_LSTAT, path)
    }

    pub fn file_size(&mut self, path: &str) -> Result<u64, String> {
        self.stat(path).map(|attrs| attrs.size.unwrap_or(0))
    }

    fn open_handle(&mut self, path: &str, flags: u32, attrs: &[u8]) -> Result<Vec<u8>, String> {
        let mut body = Vec::new();
        wire::put_str(&mut body, path);
        wire::put_u32(&mut body, flags);
        body.extend_from_slice(attrs);
        let id = self.request(FXP_OPEN, &body)?;
        self.handle_response(id, path)
    }

    fn close_handle(&mut self, handle: &[u8], path: &str) -> Result<(), String> {
        let mut body = Vec::new();
        wire::put_string(&mut body, handle);
        let id = self.request(FXP_CLOSE, &body)?;
        self.expect_status(id, path)
    }

    fn read_chunk(
        &mut self,
        handle: &[u8],
        offset: u64,
        length: usize,
        path: &str,
    ) -> Result<Option<Vec<u8>>, String> {
        let mut body = Vec::new();
        wire::put_string(&mut body, handle);
        wire::put_u64(&mut body, offset);
        wire::put_u32(&mut body, length as u32);
        let id = self.request(FXP_READ, &body)?;
        let (kind, payload) = self.read_response(id)?;
        match kind {
            FXP_DATA => {
                let mut reader = Reader::new(&payload);
                Ok(Some(reader.string_owned()?))
            }
            FXP_STATUS => {
                let (code, message) = Self::parse_status(&payload)?;
                if code == FX_EOF {
                    Ok(None)
                } else {
                    Err(status_error(code, &message, path))
                }
            }
            other => Err(format!("SFTP: unexpected READ response {}", other)),
        }
    }

    fn write_chunk(
        &mut self,
        handle: &[u8],
        offset: u64,
        data: &[u8],
        path: &str,
    ) -> Result<(), String> {
        let mut body = Vec::new();
        wire::put_string(&mut body, handle);
        wire::put_u64(&mut body, offset);
        wire::put_string(&mut body, data);
        let id = self.request(FXP_WRITE, &body)?;
        self.expect_status(id, path)
    }

    /// Lists a directory. `.`/`..` are filtered; entries whose attributes are missing fall back
    /// to the server's `longname` string (the v3 reality that bites every client).
    pub fn list_directory(&mut self, path: &str) -> Result<Vec<SftpEntry>, String> {
        let mut body = Vec::new();
        wire::put_str(&mut body, path);
        let id = self.request(FXP_OPENDIR, &body)?;
        let handle = self.handle_response(id, path)?;

        let mut entries = Vec::new();
        loop {
            let mut request = Vec::new();
            wire::put_string(&mut request, &handle);
            let request_id = self.request(FXP_READDIR, &request)?;
            let (kind, payload) = match self.read_response(request_id) {
                Ok(response) => response,
                Err(error) => {
                    let _ = self.close_handle(&handle, path);
                    return Err(error);
                }
            };
            match kind {
                FXP_NAME => {
                    let mut reader = Reader::new(&payload);
                    let count = reader.u32()?;
                    for _ in 0..count {
                        let name = decode_name(reader.string()?);
                        let longname = decode_name(reader.string().unwrap_or(&[]));
                        let (attrs, consumed) = parse_attributes(reader.rest())?;
                        for _ in 0..consumed {
                            let _ = reader.byte()?;
                        }
                        if name == "." || name == ".." {
                            continue;
                        }
                        let fallback = parse_longname(&longname);
                        entries.push(SftpEntry {
                            name: name.clone(),
                            longname,
                            is_directory: attrs.is_directory() || (attrs.permissions.is_none() && fallback.is_directory),
                            is_symlink: attrs.is_symlink() || (attrs.permissions.is_none() && fallback.is_symlink),
                            size: attrs.size.or(fallback.size).unwrap_or(0),
                            mtime: attrs.mtime.unwrap_or(0),
                        });
                    }
                }
                FXP_STATUS => {
                    let (code, message) = Self::parse_status(&payload)?;
                    if code == FX_EOF {
                        break;
                    }
                    let _ = self.close_handle(&handle, path);
                    return Err(status_error(code, &message, path));
                }
                other => {
                    let _ = self.close_handle(&handle, path);
                    return Err(format!("SFTP: unexpected READDIR response {}", other));
                }
            }
        }
        let _ = self.close_handle(&handle, path);
        Ok(entries)
    }

    /// Creates one directory (`SSH_FXP_MKDIR`). An existing directory is accepted, matching the
    /// FTP path's tolerance for servers with different error codes.
    pub fn create_directory(&mut self, path: &str) -> Result<(), String> {
        let mut body = Vec::new();
        wire::put_str(&mut body, path);
        body.extend_from_slice(&SftpAttrs::encode(true, None));
        let id = self.request(FXP_MKDIR, &body)?;
        let (kind, payload) = self.read_response(id)?;
        if kind == FXP_STATUS {
            let (code, message) = Self::parse_status(&payload)?;
            if code == FX_OK {
                return Ok(());
            }
            // Some servers return FAILURE for "already exists"; verify it is a directory.
            if self.lstat(path).map(|attrs| attrs.is_directory()).unwrap_or(false) {
                return Ok(());
            }
            return Err(status_error(code, &message, path));
        }
        Err(format!("SFTP: unexpected MKDIR response {}", kind))
    }

    /// Creates every missing component of `remote_dir` (mirrors the FTP helper).
    pub fn create_directory_all(&mut self, remote_dir: &str) -> Result<(), String> {
        let clean = remote_dir.replace('\\', "/");
        let parts: Vec<&str> = clean.split('/').filter(|part| !part.is_empty()).collect();
        let mut current = if clean.starts_with('/') {
            "/".to_string()
        } else {
            String::new()
        };
        for part in parts {
            if current.is_empty() || current == "/" {
                current = format!("{}{}", current, part);
            } else {
                current = format!("{}/{}", current, part);
            }
            let _ = self.create_directory(&current);
        }
        Ok(())
    }

    /// Deletes a remote file (`SSH_FXP_REMOVE`).
    pub fn remove_file(&mut self, path: &str) -> Result<(), String> {
        let mut body = Vec::new();
        wire::put_str(&mut body, path);
        let id = self.request(FXP_REMOVE, &body)?;
        self.expect_status(id, path)
    }

    /// Alias matching the FTP session API.
    pub fn delete_file(&mut self, path: &str) -> Result<(), String> {
        self.remove_file(path)
    }

    /// Removes a remote directory (`SSH_FXP_RMDIR`).
    pub fn remove_directory(&mut self, path: &str) -> Result<(), String> {
        let mut body = Vec::new();
        wire::put_str(&mut body, path);
        let id = self.request(FXP_RMDIR, &body)?;
        self.expect_status(id, path)
    }

    /// Renames/moves a remote path, using `posix-rename@openssh.com` when advertised (atomic
    /// replace) and the v3 RENAME otherwise.
    pub fn rename_file(&mut self, old_path: &str, new_path: &str) -> Result<(), String> {
        let uses_posix = self.has_extension("posix-rename@openssh.com");
        let (kind, mut body) = if uses_posix {
            let mut body = Vec::new();
            wire::put_str(&mut body, "posix-rename@openssh.com");
            (FXP_EXTENDED, body)
        } else {
            (FXP_RENAME, Vec::new())
        };
        wire::put_str(&mut body, old_path);
        wire::put_str(&mut body, new_path);
        let id = self.request(kind, &body)?;
        self.expect_status(id, old_path)
    }

    /// Best-effort mtime/permission update (`SSH_FXP_SETSTAT`).
    pub fn set_mtime(&mut self, path: &str, mtime: u32) -> Result<(), String> {
        let mut body = Vec::new();
        wire::put_str(&mut body, path);
        body.extend_from_slice(&SftpAttrs::encode(false, Some(mtime)));
        let id = self.request(FXP_SETSTAT, &body)?;
        self.expect_status(id, path)
    }

    fn transfer_chunk_size(&self) -> usize {
        // Channel max packet is 32 KiB; keep SFTP frames comfortably below it.
        ((self.buffer_size_kb as usize) * 1024).clamp(8 * 1024, 32 * 1024)
    }

    fn wait_if_paused(pause: Option<HANDLE>, cancel: &AtomicBool) {
        if let Some(pause) = pause {
            if !pause.is_invalid() {
                while !cancel.load(Ordering::SeqCst) {
                    let r = unsafe { WaitForSingleObject(pause, 50) };
                    if r == windows::Win32::Foundation::WAIT_OBJECT_0 {
                        break;
                    }
                }
            }
        }
    }

    /// Streams a remote file to a local path with progress, pause and cancel.
    pub fn download_file_streaming<F>(
        &mut self,
        remote_path: &str,
        local_path: &str,
        cancel: &AtomicBool,
        pause: Option<HANDLE>,
        mut on_progress: F,
    ) -> Result<u64, String>
    where
        F: FnMut(u64),
    {
        if let Some(parent) = std::path::Path::new(local_path).parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let mut file = std::fs::File::create(local_path)
            .map_err(|error| format!("Cannot create local file {}: {}", local_path, error))?;
        let handle = match self.open_handle(
            remote_path,
            FXF_READ,
            &SftpAttrs::encode(false, None),
        ) {
            Ok(handle) => handle,
            Err(error) => {
                // Close the local file handle first so Windows permits deleting it.
                drop(file);
                let _ = std::fs::remove_file(local_path);
                return Err(error);
            }
        };
        let chunk_size = self.transfer_chunk_size();
        let mut offset = 0u64;

        loop {
            if cancel.load(Ordering::SeqCst) {
                let _ = self.close_handle(&handle, remote_path);
                drop(file);
                let _ = std::fs::remove_file(local_path);
                return Err("Operation cancelled".to_string());
            }
            Self::wait_if_paused(pause, cancel);
            if cancel.load(Ordering::SeqCst) {
                return Err("Operation cancelled".to_string());
            }
            if cancel.load(Ordering::SeqCst) {
                let _ = self.close_handle(&handle, remote_path);
                drop(file);
                let _ = std::fs::remove_file(local_path);
                return Err("Operation cancelled".to_string());
            }
            match self.read_chunk(&handle, offset, chunk_size, remote_path) {
                Ok(Some(data)) => {
                    if data.is_empty() {
                        break;
                    }
                    if let Err(error) = file.write_all(&data) {
                        let _ = self.close_handle(&handle, remote_path);
                        drop(file);
                        let _ = std::fs::remove_file(local_path);
                        return Err(format!("Error writing local file: {}", error));
                    }
                    offset += data.len() as u64;
                    on_progress(offset);
                }
                Ok(None) => break,
                Err(error) => {
                    let _ = self.close_handle(&handle, remote_path);
                    drop(file);
                    let _ = std::fs::remove_file(local_path);
                    return Err(error);
                }
            }
        }

        if let Err(error) = file.flush() {
            let _ = self.close_handle(&handle, remote_path);
            drop(file);
            let _ = std::fs::remove_file(local_path);
            return Err(format!("Error flushing local file: {}", error));
        }
        drop(file);
        self.close_handle(&handle, remote_path)?;
        Ok(offset)
    }

    /// Streams a local file to a remote path with progress, pause and cancel.
    ///
    /// Parent directories are created like the FTP path; a cancelled/failed upload removes the
    /// partial remote file (best effort) rather than leaving a truncated destination behind.
    pub fn upload_file_streaming<F>(
        &mut self,
        local_path: &str,
        remote_path: &str,
        cancel: &AtomicBool,
        pause: Option<HANDLE>,
        mut on_progress: F,
    ) -> Result<u64, String>
    where
        F: FnMut(u64),
    {
        if let Some(idx) = remote_path.rfind('/') {
            let parent = &remote_path[..idx];
            if !parent.is_empty() {
                let _ = self.create_directory_all(parent);
            }
        }
        let mut source = std::fs::File::open(local_path)
            .map_err(|error| format!("Cannot open local file {}: {}", local_path, error))?;
        let flags = FXF_WRITE | FXF_CREAT | FXF_TRUNC;
        let handle = self.open_handle(remote_path, flags, &SftpAttrs::encode(true, None))?;
        let chunk_size = self.transfer_chunk_size();
        let mut offset = 0u64;
        let mut buffer = vec![0u8; chunk_size];

        loop {
            if cancel.load(Ordering::SeqCst) {
                let _ = self.close_handle(&handle, remote_path);
                let _ = self.remove_file(remote_path);
                return Err("Operation cancelled".to_string());
            }
            Self::wait_if_paused(pause, cancel);
            if cancel.load(Ordering::SeqCst) {
                return Err("Operation cancelled".to_string());
            }
            if cancel.load(Ordering::SeqCst) {
                let _ = self.close_handle(&handle, remote_path);
                let _ = self.remove_file(remote_path);
                return Err("Operation cancelled".to_string());
            }
            let read = match source.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => read,
                Err(error) => {
                    let _ = self.close_handle(&handle, remote_path);
                    let _ = self.remove_file(remote_path);
                    return Err(format!("Error reading local file: {}", error));
                }
            };
            if let Err(error) = self.write_chunk(&handle, offset, &buffer[..read], remote_path) {
                let _ = self.close_handle(&handle, remote_path);
                let _ = self.remove_file(remote_path);
                return Err(error);
            }
            offset += read as u64;
            on_progress(offset);
        }

        self.close_handle(&handle, remote_path)?;
        Ok(offset)
    }

    /// Simple download helper without progress (mirrors `FtpSession::download_file`).
    pub fn download_file(
        &mut self,
        remote_path: &str,
        local_path: &str,
        cancel: &AtomicBool,
    ) -> Result<u64, String> {
        self.download_file_streaming(remote_path, local_path, cancel, None, |_| {})
    }

    /// Simple upload helper without progress (mirrors `FtpSession::upload_file`).
    pub fn upload_file(
        &mut self,
        local_path: &str,
        remote_path: &str,
        cancel: &AtomicBool,
    ) -> Result<u64, String> {
        self.upload_file_streaming(local_path, remote_path, cancel, None, |_| {})
    }

    /// Sends a clean SSH disconnect for this session.
    pub fn disconnect(&mut self, reason: &str) {
        if self.disconnected {
            return;
        }
        self.ssh.close_channel(self.channel);
        self.ssh
            .disconnect(super::DISCONNECT_BY_APPLICATION, reason);
        self.disconnected = true;
    }
}

impl Drop for SftpSession {
    fn drop(&mut self) {
        self.disconnect("SFTP session closed");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn longname_parsing() {
        let info = parse_longname("-rw-r--r-- 1 user group 1234 Jan  1 12:00 file.txt");
        assert!(!info.is_directory);
        assert_eq!(info.size, Some(1234));
        assert!(parse_longname("drwxr-xr-x 2 root root 4096 Jan 1 12:00 dir").is_directory);
        assert!(parse_longname("lrwxrwxrwx 1 root root 7 Jan 1 12:00 link -> target").is_symlink);
    }

    #[test]
    fn packet_framing() {
        let frame = encode_packet(FXP_STATUS, &[0, 0, 0, 1]);
        assert_eq!(decode_packet(&frame).unwrap().unwrap().0, FXP_STATUS);
        assert!(decode_packet(&frame[..3]).unwrap().is_none());
        assert!(decode_packet(&[0xff, 0xff, 0xff, 0xff]).is_err());
    }

    #[test]
    fn attribute_parsing() {
        let mut bytes = Vec::new();
        wire::put_u32(&mut bytes, ATTR_SIZE | ATTR_PERMISSIONS | ATTR_ACMODTIME);
        wire::put_u64(&mut bytes, 42);
        wire::put_u32(&mut bytes, 0o100644);
        wire::put_u32(&mut bytes, 100);
        wire::put_u32(&mut bytes, 200);
        let attrs = parse_attributes(&bytes).unwrap().0;
        assert_eq!(attrs.size, Some(42));
        assert_eq!(attrs.mtime, Some(200));
        assert!(!attrs.is_directory());
    }
}
