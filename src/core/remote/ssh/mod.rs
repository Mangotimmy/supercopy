//! SSH2 transport (RFC 4253/4252/5656/8731) built on Windows CNG only — no third-party crate.
//!
//! Scope of this module (t21): version exchange, packet framing, ECDH P-256 / Curve25519 key
//! exchange, AES-256-GCM and AES-128-CTR + HMAC-SHA2-256, host-key verification with
//! `known_hosts`/TOFU, password and publickey userauth, keepalive/timeouts, session channels for
//! a subsystem (the SFTP client itself lives in `sftp.rs`, t22) and the Windows 8.1+ runtime gate.
//!
//! Deliberate v1 limitations, reported honestly instead of silently:
//! * no Ed25519 (CNG has no Ed25519): the error names the missing host key type and the fix;
//! * no passphrase-protected OpenSSH keys (no Blowfish/bcrypt_pbkdf in CNG);
//! * no server-initiated re-key mid-session (a KEXINIT after the initial exchange is reported
//!   as an error; the caller can reconnect). Client-side rekey thresholds are tracked.

pub mod base64;
pub mod cng;
pub mod hostkey;
pub mod kex;
pub mod keys;
pub mod known_hosts;
pub mod sftp;
pub mod transport;
pub mod userauth;
pub mod wire;

use std::collections::HashMap;
use std::net::{TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use cng::PlatformSupport;
use hostkey::HostKeyInfo;
use kex::{KexInit, Negotiated};
use keys::ParsedPrivateKey;
use known_hosts::{HostKeyMatch, KnownHosts};
use transport::Transport;
use userauth::AuthMethod;

// SSH message numbers (RFC 4250 §4.1).
pub const MSG_DISCONNECT: u8 = 1;
pub const MSG_IGNORE: u8 = 2;
pub const MSG_UNIMPLEMENTED: u8 = 3;
pub const MSG_DEBUG: u8 = 4;
pub const MSG_SERVICE_REQUEST: u8 = 5;
pub const MSG_SERVICE_ACCEPT: u8 = 6;
pub const MSG_EXT_INFO: u8 = 7;
pub const MSG_KEXINIT: u8 = 20;
pub const MSG_NEWKEYS: u8 = 21;
pub const MSG_KEX_ECDH_INIT: u8 = 30;
pub const MSG_KEX_ECDH_REPLY: u8 = 31;
pub const MSG_USERAUTH_REQUEST: u8 = 50;
pub const MSG_USERAUTH_FAILURE: u8 = 51;
pub const MSG_USERAUTH_SUCCESS: u8 = 52;
pub const MSG_USERAUTH_BANNER: u8 = 53;
pub const MSG_USERAUTH_PASSWD_CHANGEREQ: u8 = 60;
pub const MSG_GLOBAL_REQUEST: u8 = 80;
pub const MSG_REQUEST_SUCCESS: u8 = 81;
pub const MSG_REQUEST_FAILURE: u8 = 82;
pub const MSG_CHANNEL_OPEN: u8 = 90;
pub const MSG_CHANNEL_OPEN_CONFIRMATION: u8 = 91;
pub const MSG_CHANNEL_OPEN_FAILURE: u8 = 92;
pub const MSG_CHANNEL_WINDOW_ADJUST: u8 = 93;
pub const MSG_CHANNEL_DATA: u8 = 94;
pub const MSG_CHANNEL_EXTENDED_DATA: u8 = 95;
pub const MSG_CHANNEL_EOF: u8 = 96;
pub const MSG_CHANNEL_CLOSE: u8 = 97;
pub const MSG_CHANNEL_REQUEST: u8 = 98;
pub const MSG_CHANNEL_SUCCESS: u8 = 99;
pub const MSG_CHANNEL_FAILURE: u8 = 100;

// Disconnect reason codes (RFC 4250 §4.2.2).
pub const DISCONNECT_HOST_NOT_ALLOWED: u32 = 1;
pub const DISCONNECT_PROTOCOL_ERROR: u32 = 2;
pub const DISCONNECT_KEY_EXCHANGE_FAILED: u32 = 3;
pub const DISCONNECT_MAC_ERROR: u32 = 5;
pub const DISCONNECT_SERVICE_NOT_AVAILABLE: u32 = 7;
pub const DISCONNECT_BY_APPLICATION: u32 = 11;
pub const DISCONNECT_NO_MORE_AUTH_METHODS: u32 = 14;

/// Channel flow-control values used by the SFTP client.
pub const CHANNEL_INITIAL_WINDOW: u32 = 2 * 1024 * 1024;
pub const CHANNEL_MAX_PACKET: u32 = 32 * 1024;

/// Interoperability gate: true when this Windows build can run the CNG SSH transport.
pub fn platform_supported() -> bool {
    cng::is_platform_supported()
}

/// `None` when SFTP can run; otherwise the user-facing message (Windows 8.1+ requirement).
pub fn platform_gate_message() -> Option<String> {
    match cng::platform_support() {
        Ok(_) => None,
        Err(message) => Some(message),
    }
}

pub fn platform_support() -> Result<PlatformSupport, String> {
    cng::platform_support()
}

/// TOFU policy (§3.4 of the design).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostKeyPolicy {
    Ask,
    AcceptNew,
    Strict,
}

impl HostKeyPolicy {
    pub fn from_u8(value: u8) -> Self {
        match value {
            1 => HostKeyPolicy::AcceptNew,
            2 => HostKeyPolicy::Strict,
            _ => HostKeyPolicy::Ask,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostKeyDecision {
    TrustAndSave,
    TrustOnce,
    Abort,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostKeyPrompt {
    pub host: String,
    pub port: u16,
    pub key_type: String,
    pub fingerprint_sha256: String,
    pub is_changed: bool,
    pub previous_fingerprint_sha256: Option<String>,
    pub known_hosts_path: PathBuf,
    pub known_hosts_line: Option<usize>,
}

/// The UI supplies this (via a `PostMessage`-based implementation in t22/t24). The transport
/// never touches UI threads itself; `None` means "no interactive prompt available" and the
/// unknown-key result is an error, not an implicit trust.
pub trait HostKeyPrompter: Send {
    fn decide(&mut self, prompt: &HostKeyPrompt) -> HostKeyDecision;
}

/// Process-wide hook the UI installs so *worker-thread* transfers can ask the user about an
/// unknown host key. Core never creates a window: the factory returns a prompter that marshals
/// the prompt to the UI thread and returns [`HostKeyDecision::Abort`] if no answer arrives
/// within its bounded wait.
pub type HostKeyPrompterFactory = fn() -> Box<dyn HostKeyPrompter>;

static HOST_KEY_PROMPTER_FACTORY: OnceLock<HostKeyPrompterFactory> = OnceLock::new();

/// Installs the UI prompt bridge once per process. Later calls are ignored: a second window or a
/// test must not silently change how host keys are trusted.
pub fn set_host_key_prompter_factory(factory: HostKeyPrompterFactory) {
    let _ = HOST_KEY_PROMPTER_FACTORY.set(factory);
}

/// A fresh engine prompter, or `None` for headless runs (the unknown key then fails with an
/// actionable message instead of being trusted silently).
pub fn engine_host_key_prompter() -> Option<Box<dyn HostKeyPrompter>> {
    HOST_KEY_PROMPTER_FACTORY.get().map(|factory| factory())
}

/// Options shared with the rest of the remote stack (mirrors the applicable
/// `FtpConnectOptions` fields; FTP/TLS-only fields are intentionally absent).
pub struct SshOptions {
    pub timeout_secs: u32,
    pub keepalive_enabled: bool,
    pub keepalive_secs: u32,
    /// 0 = auto, 1 = IPv4 only, 2 = IPv6 only.
    pub ip_version: u8,
    pub host_key_policy: HostKeyPolicy,
    pub use_user_known_hosts: bool,
    pub known_hosts_path: Option<PathBuf>,
    /// 0 = auto, 1 = force ecdh-sha2-nistp256 (diagnostics; never "no kex").
    pub preferred_kex: u8,
    pub public_key_path: Option<PathBuf>,
    pub buffer_size_kb: u32,
    pub prompter: Option<Box<dyn HostKeyPrompter>>,
}

impl Default for SshOptions {
    fn default() -> Self {
        Self {
            timeout_secs: 30,
            keepalive_enabled: false,
            keepalive_secs: 30,
            ip_version: 0,
            host_key_policy: HostKeyPolicy::Ask,
            use_user_known_hosts: false,
            known_hosts_path: None,
            preferred_kex: 0,
            public_key_path: None,
            buffer_size_kb: 1024,
            prompter: None,
        }
    }
}

impl std::fmt::Debug for SshOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SshOptions")
            .field("timeout_secs", &self.timeout_secs)
            .field("keepalive_enabled", &self.keepalive_enabled)
            .field("keepalive_secs", &self.keepalive_secs)
            .field("ip_version", &self.ip_version)
            .field("host_key_policy", &self.host_key_policy)
            .field("use_user_known_hosts", &self.use_user_known_hosts)
            .field("known_hosts_path", &self.known_hosts_path)
            .field("preferred_kex", &self.preferred_kex)
            .field("public_key_path", &self.public_key_path)
            .field("buffer_size_kb", &self.buffer_size_kb)
            .field("prompter", &self.prompter.is_some())
            .finish()
    }
}

impl SshOptions {
    pub fn sanitized(mut self) -> Self {
        self.timeout_secs = self.timeout_secs.clamp(5, 3600);
        self.keepalive_secs = self.keepalive_secs.clamp(5, 3600);
        if self.ip_version > 2 {
            self.ip_version = 0;
        }
        if self.preferred_kex > 1 {
            self.preferred_kex = 0;
        }
        self.buffer_size_kb = self.buffer_size_kb.clamp(16, 16 * 1024);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostKeySummary {
    pub key_type: String,
    pub fingerprint_sha256: String,
    pub bits: usize,
    pub known_hosts_line: Option<usize>,
    pub trusted_once: bool,
}

struct ChannelState {
    remote_id: u32,
    local_window: u32,
    remote_window: u32,
    remote_max_packet: u32,
    data: Vec<u8>,
    data_offset: usize,
    eof: bool,
    closed: bool,
    open: bool,
    pending_request: bool,
    last_request_ok: bool,
}

impl ChannelState {
    fn new(remote_id: u32, remote_window: u32, remote_max_packet: u32) -> Self {
        Self {
            remote_id,
            local_window: CHANNEL_INITIAL_WINDOW,
            remote_window,
            remote_max_packet: remote_max_packet.min(1024 * 1024).max(1024),
            data: Vec::new(),
            data_offset: 0,
            eof: false,
            closed: false,
            open: true,
            pending_request: false,
            last_request_ok: false,
        }
    }

    fn buffered(&self) -> usize {
        self.data.len().saturating_sub(self.data_offset)
    }
}

static TRUSTED_ONCE: OnceLock<Mutex<Vec<(String, u16, Vec<u8>)>>> = OnceLock::new();

fn trusted_once() -> &'static Mutex<Vec<(String, u16, Vec<u8>)>> {
    TRUSTED_ONCE.get_or_init(|| Mutex::new(Vec::new()))
}

fn trust_once(host: &str, port: u16, key_blob: &[u8]) {
    if let Ok(mut list) = trusted_once().lock() {
        if !list
            .iter()
            .any(|(h, p, k)| h.eq_ignore_ascii_case(host) && *p == port && k == key_blob)
        {
            list.push((host.to_string(), port, key_blob.to_vec()));
        }
    }
}

fn is_trusted_once(host: &str, port: u16, key_blob: &[u8]) -> bool {
    trusted_once()
        .lock()
        .map(|list| {
            list.iter().any(|(h, p, k)| {
                h.eq_ignore_ascii_case(host) && *p == port && k.as_slice() == key_blob
            })
        })
        .unwrap_or(false)
}

/// The result of a successful SSH connection.
pub struct SshSession {
    transport: Transport,
    client_version: String,
    server_version: String,
    session_id: Vec<u8>,
    negotiated: Negotiated,
    host_key: HostKeySummary,
    user: String,
    auth_method: AuthMethod,
    options: SshOptions,
    channels: HashMap<u32, ChannelState>,
    next_channel_id: u32,
    last_keepalive_sent: Instant,
    disconnected: bool,
    server_banner: Vec<String>,
}

impl SshSession {
    /// Connects, performs KEX + host-key verification + userauth, and returns a ready session.
    #[allow(clippy::too_many_arguments)]
    pub fn connect(
        host: &str,
        port: u16,
        user: &str,
        password: Option<&str>,
        options: SshOptions,
    ) -> Result<Self, String> {
        let mut options = options.sanitized();
        let support = cng::platform_support()?;
        let timeout = Duration::from_secs(options.timeout_secs as u64);

        let key = match options.public_key_path.as_deref() {
            Some(path) => Some(keys::parse_private_key_file(path)?),
            None => None,
        };

        let stream = connect_tcp(host, port, options.ip_version, timeout)?;
        let mut transport = Transport::new(stream, timeout)?;
        let (server_version, banner) = transport.exchange_versions(timeout)?;
        trace(&format!("version exchange: server={}", server_version));

        let advertise_curve25519 = support.curve25519 && options.preferred_kex != 1;
        let client_kex = KexInit::client(advertise_curve25519);
        transport.write_message(MSG_KEXINIT, &client_kex.raw[1..])?;

        let server_kex_raw = read_until_kexinit(&mut transport)?;
        let server_kex = KexInit::parse(&server_kex_raw)?;
        trace(&format!(
            "server kex: kex=[{}] hostkeys=[{}] ciphers=[{}]",
            server_kex.kex_algorithms.join(","),
            server_kex.server_host_key_algorithms.join(","),
            server_kex.encryption_client_to_server.join(",")
        ));
        let negotiated = kex::negotiate(&client_kex, &server_kex)?;
        trace(&format!("negotiated: {}", describe_negotiated(&negotiated)));
        transport.set_strict_kex(negotiated.strict_kex);

        let ephemeral = kex::generate_client_ephemeral(negotiated.kex)?;
        let client_public = ephemeral.public_ssh_bytes()?;
        trace(&format!(
            "sending ECDH_INIT for {} (Q_C {} bytes)",
            negotiated.kex.name(),
            client_public.len()
        ));
        transport.write_message(
            MSG_KEX_ECDH_INIT,
            &kex::ecdh_init_payload(&client_public)[1..],
        )?;

        let reply_payload = read_until_kex_reply(&mut transport)?;
        let reply = kex::parse_ecdh_reply(&reply_payload)?;
        trace(&format!(
            "ECDH_REPLY: hostkey {} bytes, Q_S {} bytes, signature {} bytes",
            reply.host_key_blob.len(),
            reply.server_ephemeral.len(),
            reply.signature_blob.len()
        ));
        let raw_secret = ephemeral.shared_secret_raw(&reply.server_ephemeral)?;
        if negotiated.kex == kex::KexMethod::Curve25519 && cng::is_all_zero(&raw_secret) {
            return Err(
                "Curve25519 共享密鑰全為零，連線已中止 (all-zero X25519 shared secret)"
                    .to_string(),
            );
        }

        // CNG's TRUNCATE output has a curve-specific byte order (design §1.3b). Rather than
        // trusting a note for a security-critical value, try the documented representation and
        // its reverse, and keep only the one whose exchange hash the server's host key actually
        // signed. A wrong candidate cannot pass signature verification.
        let mut candidates = vec![cng::normalize_shared_secret(
            negotiated.kex.curve(),
            &raw_secret,
        )];
        if negotiated.kex == kex::KexMethod::Curve25519 {
            candidates.push(cng::normalize_shared_secret(
                cng::EcCurve::P256,
                &raw_secret,
            ));
        }
        let mut verified: Option<(Vec<u8>, Vec<u8>, HostKeyInfo)> = None;
        let mut last_signature_error = String::new();
        for (index, candidate) in candidates.into_iter().enumerate() {
            let hash = kex::exchange_hash(
                transport::CLIENT_IDENTIFICATION,
                &server_version,
                &client_kex.raw,
                &server_kex_raw,
                &reply.host_key_blob,
                &client_public,
                &reply.server_ephemeral,
                &candidate,
            )?;
            trace("verifying host-key signature");
            match hostkey::verify_host_key_signature(
                &reply.host_key_blob,
                &reply.signature_blob,
                negotiated.host_key,
                &hash,
            ) {
                Ok(info) => {
                    trace(&format!("shared-secret representation #{} verified", index));
                    verified = Some((candidate, hash, info));
                    break;
                }
                Err(error) => last_signature_error = error,
            }
        }
        let Some((shared_secret, exchange_hash, host_key_info)) = verified else {
            return Err(last_signature_error);
        };
        trace("host-key signature ok");

        let (host_key, host_key_line) =
            verify_and_trust_host_key(host, port, &host_key_info, &mut options)?;

        // NEWKEYS: outbound keys apply after sending; inbound after receiving (strict KEX also
        // resets the per-direction sequence numbers at exactly these points).
        transport.write_message(MSG_NEWKEYS, &[])?;
        trace("sent NEWKEYS");
        let (c2s, s2c) =
            kex::derive_direction_keys(&negotiated, &shared_secret, &exchange_hash, &exchange_hash)?;
        transport.install_outbound(c2s)?;
        read_newkeys(&mut transport)?;
        trace("received NEWKEYS");
        transport.install_inbound(s2c)?;

        // The prompter is only needed during the trust decision; the session keeps the rest.
        options.prompter = None;
        let mut session = Self {
            transport,
            client_version: transport::CLIENT_IDENTIFICATION.to_string(),
            server_version,
            session_id: exchange_hash.clone(),
            negotiated,
            host_key: HostKeySummary {
                key_type: host_key.key_type.clone(),
                fingerprint_sha256: host_key.fingerprint.clone(),
                bits: host_key.bits,
                known_hosts_line: host_key_line,
                trusted_once: false,
            },
            user: user.to_string(),
            auth_method: AuthMethod::Password,
            options,
            channels: HashMap::new(),
            next_channel_id: 0,
            last_keepalive_sent: Instant::now(),
            disconnected: false,
            server_banner: banner,
        };

        let auth_method = userauth::authenticate(
            &mut session.transport,
            &session.session_id,
            user,
            password,
            key.as_ref(),
        )?;
        session.auth_method = auth_method;
        Ok(session)
    }

    pub fn server_version(&self) -> &str {
        &self.server_version
    }

    pub fn client_version(&self) -> &str {
        &self.client_version
    }

    pub fn server_banner(&self) -> &[String] {
        &self.server_banner
    }

    pub fn host_key(&self) -> &HostKeySummary {
        &self.host_key
    }

    pub fn auth_method(&self) -> AuthMethod {
        self.auth_method
    }

    pub fn username(&self) -> &str {
        &self.user
    }

    pub fn negotiated(&self) -> &Negotiated {
        &self.negotiated
    }

    pub fn session_id(&self) -> &[u8] {
        &self.session_id
    }

    pub fn is_connected(&self) -> bool {
        !self.disconnected
    }

    /// Opens a `session` channel and returns the local channel id.
    pub fn open_session_channel(&mut self) -> Result<u32, String> {
        let local_id = self.next_channel_id;
        self.next_channel_id = self.next_channel_id.wrapping_add(1);
        let mut body = Vec::new();
        wire::put_str(&mut body, "session");
        wire::put_u32(&mut body, local_id);
        wire::put_u32(&mut body, CHANNEL_INITIAL_WINDOW);
        wire::put_u32(&mut body, CHANNEL_MAX_PACKET);
        self.transport.write_message(MSG_CHANNEL_OPEN, &body)?;

        loop {
            let (id, payload) = self.transport.read_message()?;
            match id {
                MSG_CHANNEL_OPEN_CONFIRMATION => {
                    let mut reader = wire::Reader::new(&payload);
                    let recipient = reader.u32()?;
                    let sender = reader.u32()?;
                    let window = reader.u32()?;
                    let max_packet = reader.u32()?;
                    if recipient != local_id {
                        return Err(format!(
                            "頻道確認對象錯誤：預期 {}，收到 {} (channel confirmation for another channel)",
                            local_id, recipient
                        ));
                    }
                    self.channels
                        .insert(local_id, ChannelState::new(sender, window, max_packet));
                    return Ok(local_id);
                }
                MSG_CHANNEL_OPEN_FAILURE => {
                    let mut reader = wire::Reader::new(&payload);
                    let recipient = reader.u32()?;
                    let reason = reader.u32()?;
                    let description = reader.utf8().unwrap_or_default();
                    if recipient == local_id {
                        return Err(format!(
                            "伺服器拒絕開啟 SSH 頻道 (reason {}): {} (server refused the channel)",
                            reason,
                            description
                        ));
                    }
                }
                MSG_DISCONNECT => return Err(format_disconnect(&payload)),
                MSG_IGNORE | MSG_DEBUG | MSG_EXT_INFO => continue,
                MSG_GLOBAL_REQUEST => self.respond_global_request(&payload)?,
                MSG_KEXINIT => return Err(server_rekey_error()),
                other => {
                    return Err(format!(
                        "開啟頻道時收到非預期訊息 {} (unexpected message while opening a channel)",
                        other
                    ))
                }
            }
        }
    }

    /// Requests a subsystem (e.g. `"sftp"`) on a channel opened by [`Self::open_session_channel`].
    pub fn request_subsystem(&mut self, channel: u32, name: &str) -> Result<(), String> {
        let state = self
            .channels
            .get_mut(&channel)
            .ok_or_else(|| format!("未知的 SSH 頻道 {} (unknown channel)", channel))?;
        state.pending_request = true;
        state.last_request_ok = false;
        let remote_id = state.remote_id;
        let mut body = Vec::new();
        wire::put_u32(&mut body, remote_id);
        wire::put_str(&mut body, "subsystem");
        wire::put_bool(&mut body, true);
        wire::put_str(&mut body, name);
        self.transport.write_message(MSG_CHANNEL_REQUEST, &body)?;

        loop {
            let (id, payload) = self.transport.read_message()?;
            match id {
                MSG_CHANNEL_SUCCESS => {
                    let mut reader = wire::Reader::new(&payload);
                    let recipient = reader.u32()?;
                    if recipient == channel {
                        if let Some(state) = self.channels.get_mut(&channel) {
                            state.pending_request = false;
                        }
                        return Ok(());
                    }
                }
                MSG_CHANNEL_FAILURE => {
                    let mut reader = wire::Reader::new(&payload);
                    let recipient = reader.u32()?;
                    if recipient == channel {
                        return Err(format!(
                            "伺服器拒絕 subsystem '{}' (server rejected the subsystem request)",
                            name
                        ));
                    }
                }
                MSG_CHANNEL_DATA | MSG_CHANNEL_EXTENDED_DATA | MSG_CHANNEL_WINDOW_ADJUST
                | MSG_CHANNEL_EOF | MSG_CHANNEL_CLOSE => {
                    self.dispatch_channel_message(id, &payload)?;
                    if self
                        .channels
                        .get(&channel)
                        .map(|state| state.closed)
                        .unwrap_or(true)
                    {
                        return Err("SSH 頻道在 subsystem 請求期間關閉 (channel closed)".to_string());
                    }
                }
                MSG_GLOBAL_REQUEST => self.respond_global_request(&payload)?,
                MSG_DISCONNECT => return Err(format_disconnect(&payload)),
                MSG_IGNORE | MSG_DEBUG | MSG_EXT_INFO => continue,
                MSG_KEXINIT => return Err(server_rekey_error()),
                other => {
                    return Err(format!(
                        "subsystem 請求收到非預期訊息 {} (unexpected message)",
                        other
                    ))
                }
            }
        }
    }

    /// Writes channel data, honouring the peer window and maximum packet size.
    pub fn write_channel(&mut self, channel: u32, data: &[u8]) -> Result<(), String> {
        let mut offset = 0usize;
        while offset < data.len() {
            let (remote_id, window, max_packet) = {
                let state = self
                    .channels
                    .get(&channel)
                    .ok_or_else(|| format!("未知的 SSH 頻道 {} (unknown channel)", channel))?;
                if state.closed {
                    return Err("SSH 頻道已關閉 (channel is closed)".to_string());
                }
                (state.remote_id, state.remote_window, state.remote_max_packet)
            };
            if max_packet == 0 {
                return Err(
                    "SSH 對端宣告的 max_packet 為 0 (peer advertised zero max packet size)"
                        .to_string(),
                );
            }
            if window == 0 {
                self.pump_for_window(channel)?;
                continue;
            }
            let chunk = (data.len() - offset).min(window as usize).min(max_packet as usize);
            if chunk == 0 {
                self.pump_for_window(channel)?;
                continue;
            }
            let mut body = Vec::with_capacity(8 + chunk);
            wire::put_u32(&mut body, remote_id);
            wire::put_string(&mut body, &data[offset..offset + chunk]);
            self.transport.write_message(MSG_CHANNEL_DATA, &body)?;
            if let Some(state) = self.channels.get_mut(&channel) {
                state.remote_window = state.remote_window.saturating_sub(chunk as u32);
            }
            offset += chunk;
        }
        Ok(())
    }

    /// Reads up to `max` buffered channel bytes; an empty vector means EOF/close.
    pub fn read_channel(&mut self, channel: u32, max: usize) -> Result<Vec<u8>, String> {
        let max = max.max(1);
        loop {
            let buffered = self
                .channels
                .get(&channel)
                .map(|state| state.buffered())
                .ok_or_else(|| format!("未知的 SSH 頻道 {} (unknown channel)", channel))?;
            if buffered > 0 {
                let take = buffered.min(max);
                let (data, remote_id, local_window) = {
                    let state = self
                        .channels
                        .get_mut(&channel)
                        .ok_or_else(|| format!("未知的 SSH 頻道 {} (unknown channel)", channel))?;
                    let data = state.data[state.data_offset..state.data_offset + take].to_vec();
                    state.data_offset += take;
                    if state.data_offset >= state.data.len() {
                        state.data.clear();
                        state.data_offset = 0;
                    }
                    (data, state.remote_id, state.local_window)
                };
                if local_window < CHANNEL_INITIAL_WINDOW / 2 {
                    let refill = CHANNEL_INITIAL_WINDOW.saturating_sub(local_window);
                    if refill > 0 {
                        let mut body = Vec::new();
                        wire::put_u32(&mut body, remote_id);
                        wire::put_u32(&mut body, refill);
                        self.transport.write_message(MSG_CHANNEL_WINDOW_ADJUST, &body)?;
                        if let Some(state) = self.channels.get_mut(&channel) {
                            state.local_window = state.local_window.saturating_add(refill);
                        }
                    }
                }
                return Ok(data);
            }
            let (eof, closed) = self
                .channels
                .get(&channel)
                .map(|state| (state.eof, state.closed))
                .unwrap_or((true, true));
            if eof || closed {
                return Ok(Vec::new());
            }
            let (id, payload) = self.transport.read_message()?;
            match id {
                MSG_CHANNEL_DATA | MSG_CHANNEL_EXTENDED_DATA | MSG_CHANNEL_WINDOW_ADJUST
                | MSG_CHANNEL_EOF | MSG_CHANNEL_CLOSE => {
                    self.dispatch_channel_message(id, &payload)?
                }
                MSG_CHANNEL_REQUEST => self.respond_channel_request(&payload)?,
                MSG_CHANNEL_SUCCESS | MSG_CHANNEL_FAILURE => continue,
                MSG_GLOBAL_REQUEST => self.respond_global_request(&payload)?,
                MSG_DISCONNECT => return Err(format_disconnect(&payload)),
                MSG_IGNORE | MSG_DEBUG | MSG_EXT_INFO => continue,
                MSG_KEXINIT => return Err(server_rekey_error()),
                other => {
                    return Err(format!(
                        "讀取頻道資料時收到非預期訊息 {} (unexpected message)",
                        other
                    ))
                }
            }
        }
    }

    fn close_channel_state(transport: &mut Transport, state: &mut ChannelState) {
        if state.open {
            let mut body = Vec::new();
            wire::put_u32(&mut body, state.remote_id);
            let _ = transport.write_message(MSG_CHANNEL_EOF, &body);
            let _ = transport.write_message(MSG_CHANNEL_CLOSE, &body);
            state.open = false;
            state.closed = true;
        }
    }

    pub fn close_channel(&mut self, channel: u32) {
        if let Some(state) = self.channels.get_mut(&channel) {
            Self::close_channel_state(&mut self.transport, state);
        }
    }

    /// Sends `SSH_MSG_GLOBAL_REQUEST "keepalive@openssh.com"` when the connection has been idle
    /// and reports a dead connection after three missed keepalive periods.
    pub fn maintain_keepalive(&mut self) -> Result<(), String> {
        if !self.options.keepalive_enabled {
            return Ok(());
        }
        let interval = self.options.keepalive_secs as u64;
        if self.transport.seconds_since_inbound() > interval.saturating_mul(3) {
            return Err(format!(
                "SSH 連線已失去回應 {} 秒，判定為中斷 (SSH connection lost: no inbound traffic for {}s)",
                interval.saturating_mul(3),
                interval.saturating_mul(3)
            ));
        }
        if self.last_keepalive_sent.elapsed().as_secs() >= interval
            && self.transport.seconds_since_outbound() >= interval
        {
            let mut body = Vec::new();
            wire::put_str(&mut body, "keepalive@openssh.com");
            wire::put_bool(&mut body, false);
            self.transport.write_message(MSG_GLOBAL_REQUEST, &body)?;
            self.last_keepalive_sent = Instant::now();
        }
        Ok(())
    }

    /// Bytes received/sent on the transport (diagnostics, also used for rekey accounting).
    pub fn bytes_in(&self) -> u64 {
        self.transport.bytes_in
    }

    pub fn bytes_out(&self) -> u64 {
        self.transport.bytes_out
    }

    /// Sends a clean disconnect and closes the socket. Idempotent.
    pub fn disconnect(&mut self, reason: u32, description: &str) {
        if self.disconnected {
            return;
        }
        for state in self.channels.values_mut() {
            Self::close_channel_state(&mut self.transport, state);
        }
        self.transport.disconnect(reason, description);
        self.disconnected = true;
    }

    fn pump_for_window(&mut self, channel: u32) -> Result<(), String> {
        for _ in 0..64 {
            let window = self
                .channels
                .get(&channel)
                .map(|state| state.remote_window)
                .unwrap_or(0);
            if window > 0 {
                return Ok(());
            }
            let (id, payload) = self.transport.read_message()?;
            match id {
                MSG_CHANNEL_DATA | MSG_CHANNEL_EXTENDED_DATA | MSG_CHANNEL_WINDOW_ADJUST
                | MSG_CHANNEL_EOF | MSG_CHANNEL_CLOSE => {
                    self.dispatch_channel_message(id, &payload)?
                }
                MSG_CHANNEL_REQUEST => self.respond_channel_request(&payload)?,
                MSG_CHANNEL_SUCCESS | MSG_CHANNEL_FAILURE => continue,
                MSG_GLOBAL_REQUEST => self.respond_global_request(&payload)?,
                MSG_DISCONNECT => return Err(format_disconnect(&payload)),
                MSG_IGNORE | MSG_DEBUG | MSG_EXT_INFO => continue,
                MSG_KEXINIT => return Err(server_rekey_error()),
                other => {
                    return Err(format!(
                        "等待視窗調整時收到非預期訊息 {} (unexpected message)",
                        other
                    ))
                }
            }
        }
        Err("SSH 遠端視窗長時間未調整，無法繼續傳送 (remote window did not reopen)".to_string())
    }

    fn dispatch_channel_message(&mut self, id: u8, payload: &[u8]) -> Result<(), String> {
        let mut reader = wire::Reader::new(payload);
        let recipient = reader.u32()?;
        let Some(state) = self.channels.get_mut(&recipient) else {
            return Ok(());
        };
        match id {
            MSG_CHANNEL_DATA => {
                let data = reader.string()?;
                state.local_window = state.local_window.saturating_sub(data.len() as u32);
                state.data.extend_from_slice(data);
            }
            MSG_CHANNEL_EXTENDED_DATA => {
                let _data_type = reader.u32()?;
                let data = reader.string()?;
                // stderr from the channel is currently discarded, but the window must be
                // consumed so the peer is not blocked.
                state.local_window = state.local_window.saturating_sub(data.len() as u32);
                if state.local_window < CHANNEL_INITIAL_WINDOW / 2 {
                    let mut body = Vec::new();
                    wire::put_u32(&mut body, state.remote_id);
                    wire::put_u32(&mut body, data.len() as u32);
                    self.transport.write_message(MSG_CHANNEL_WINDOW_ADJUST, &body)?;
                    state.local_window = state.local_window.saturating_add(data.len() as u32);
                }
            }
            MSG_CHANNEL_WINDOW_ADJUST => {
                let bytes = reader.u32()?;
                state.remote_window = state.remote_window.saturating_add(bytes);
            }
            MSG_CHANNEL_EOF => {
                state.eof = true;
            }
            MSG_CHANNEL_CLOSE => {
                state.eof = true;
                state.closed = true;
                if state.open {
                    let mut body = Vec::new();
                    wire::put_u32(&mut body, state.remote_id);
                    let _ = self.transport.write_message(MSG_CHANNEL_CLOSE, &body);
                    state.open = false;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn respond_global_request(&mut self, payload: &[u8]) -> Result<(), String> {
        let mut reader = wire::Reader::new(payload);
        let request_name = reader.utf8()?;
        let want_reply = reader.bool_()?;
        if want_reply {
            let body = Vec::new();
            if request_name == "keepalive@openssh.com" {
                self.transport.write_message(MSG_REQUEST_SUCCESS, &body)?;
            } else {
                self.transport.write_message(MSG_REQUEST_FAILURE, &body)?;
            }
        }
        Ok(())
    }

    fn respond_channel_request(&mut self, payload: &[u8]) -> Result<(), String> {
        let mut reader = wire::Reader::new(payload);
        let recipient = reader.u32()?;
        let request_name = reader.utf8()?;
        let want_reply = reader.bool_()?;
        if want_reply {
            let mut body = Vec::new();
            wire::put_u32(&mut body, recipient);
            // No server-initiated channel requests are accepted (no pty/shell/exec on this
            // transport); exit-status/reply messages are accepted silently.
            if request_name == "exit-status" || request_name == "exit-signal" {
                self.transport.write_message(MSG_CHANNEL_SUCCESS, &body)?;
            } else {
                self.transport.write_message(MSG_CHANNEL_FAILURE, &body)?;
            }
        }
        Ok(())
    }
}

impl Drop for SshSession {
    fn drop(&mut self) {
        self.disconnect(DISCONNECT_BY_APPLICATION, "SuperCopy session closed");
    }
}

fn server_rekey_error() -> String {
    "伺服器要求在連線期間重新協商金鑰 (server-initiated re-key)。\n\
     此版本不支援中途 rekey；請重新連線（已傳輸的資料不受影響）。\n\
     (Server-initiated re-key is not supported in this build; reconnect to continue.)"
        .to_string()
}

/// Opt-in stage tracing (`SUPERCOPY_SSH_TRACE=1`). Never prints key material, passwords or
/// exchange hashes — only stage names and negotiated algorithm names.
fn trace(stage: &str) {
    if std::env::var_os("SUPERCOPY_SSH_TRACE").is_some() {
        eprintln!("SSH-TRACE: {}", stage);
    }
}

fn format_disconnect(payload: &[u8]) -> String {
    let mut reader = wire::Reader::new(payload);
    let reason = reader.u32().unwrap_or(0);
    let description = reader.utf8().unwrap_or_default();
    format!(
        "SSH 伺服器中斷連線 (reason {}): {} (server disconnected)",
        reason,
        description
    )
}

fn connect_tcp(
    host: &str,
    port: u16,
    ip_version: u8,
    timeout: Duration,
) -> Result<TcpStream, String> {
    let addresses: Vec<_> = (host, port)
        .to_socket_addrs()
        .map_err(|error| format!("無法解析主機 {}: {} (DNS resolution failed)", host, error))?
        .filter(|address| match ip_version {
            1 => address.is_ipv4(),
            2 => address.is_ipv6(),
            _ => true,
        })
        .collect();
    if addresses.is_empty() {
        return Err(format!(
            "主機 {} 沒有符合 IP 版本設定的位址 (no address matches ip_version {})",
            host, ip_version
        ));
    }
    let mut last_error = String::new();
    for address in addresses {
        match TcpStream::connect_timeout(&address, timeout) {
            Ok(stream) => return Ok(stream),
            Err(error) => last_error = format!("{}: {}", address, error),
        }
    }
    Err(format!(
        "無法連線到 {}:{} (SSH connection failed): {}",
        host, port, last_error
    ))
}

fn read_until_kexinit(transport: &mut Transport) -> Result<Vec<u8>, String> {
    loop {
        let payload = transport.read_packet()?;
        match payload.first().copied() {
            Some(MSG_KEXINIT) => return Ok(payload),
            Some(MSG_IGNORE) | Some(MSG_DEBUG) => continue,
            Some(MSG_DISCONNECT) => return Err(format_disconnect(&payload[1..])),
            Some(other) => {
                return Err(format!(
                    "預期 SSH_MSG_KEXINIT，收到 {} (unexpected message during KEX)",
                    other
                ))
            }
            None => return Err("空白 SSH 封包 (empty packet during KEX)".to_string()),
        }
    }
}

fn read_until_kex_reply(transport: &mut Transport) -> Result<Vec<u8>, String> {
    loop {
        let payload = transport.read_packet()?;
        match payload.first().copied() {
            Some(MSG_KEX_ECDH_REPLY) => return Ok(payload),
            Some(MSG_IGNORE) | Some(MSG_DEBUG) => continue,
            Some(MSG_DISCONNECT) => return Err(format_disconnect(&payload[1..])),
            Some(other) => {
                return Err(format!(
                    "預期 SSH_MSG_KEX_ECDH_REPLY，收到 {} (unexpected message during KEX)",
                    other
                ))
            }
            None => return Err("空白 SSH 封包 (empty packet during KEX)".to_string()),
        }
    }
}

fn read_newkeys(transport: &mut Transport) -> Result<(), String> {
    loop {
        let payload = transport.read_packet()?;
        match payload.first().copied() {
            Some(MSG_NEWKEYS) => return Ok(()),
            Some(MSG_IGNORE) | Some(MSG_DEBUG) => continue,
            Some(MSG_DISCONNECT) => return Err(format_disconnect(&payload[1..])),
            Some(other) => {
                return Err(format!(
                    "預期 SSH_MSG_NEWKEYS，收到 {} (unexpected message)",
                    other
                ))
            }
            None => return Err("空白 SSH 封包 (empty packet during NEWKEYS)".to_string()),
        }
    }
}

/// Resolves the trust decision for a host key: `known_hosts` match, `@revoked`, changed-key
/// error, or TOFU (`ask` needs a prompter, `accept-new` writes the entry, `strict` refuses).
/// Exposed for the site-manager tests and for t22's connection path.
pub fn verify_and_trust_host_key(
    host: &str,
    port: u16,
    info: &HostKeyInfo,
    options: &mut SshOptions,
) -> Result<(HostKeyInfo, Option<usize>), String> {
    if is_trusted_once(host, port, &info.key_blob) {
        return Ok((info.clone(), None));
    }
    let path = options
        .known_hosts_path
        .clone()
        .unwrap_or_else(known_hosts::default_known_hosts_path);
    let user_file = if options.use_user_known_hosts {
        known_hosts::user_known_hosts_path()
    } else {
        None
    };
    let store = KnownHosts::load_with_user_file(path.clone(), user_file.as_deref());
    let result = store.match_key(host, port, &info.key_blob);
    match result {
        HostKeyMatch::Match { line } => Ok((info.clone(), Some(line))),
        HostKeyMatch::Revoked { line } => Err(format!(
            "主機金鑰已被標記為 @revoked（{} 第 {} 行），連線已中止。\n\
             (The host key is revoked in {} line {}; connection aborted.)",
            path.display(),
            line,
            path.display(),
            line
        )),
        HostKeyMatch::Changed {
            line,
            key_type,
            key_blob,
        } => Err(format!(
            "主機金鑰已變更 — 可能遭到中間人攻擊 (the host key has changed — possible man-in-the-middle)。\n\
             主機: {}:{}\n已儲存金鑰: {} {}\n目前金鑰: {} {}\n檔案: {} 第 {} 行\n\
             請確認伺服器金鑰後，由使用者在站台管理員中更新 known_hosts；SuperCopy 不會自動覆寫。\n\
             (Stored fingerprint {} / presented fingerprint {})",
            host,
            port,
            key_type,
            known_hosts::fingerprint_sha256(&key_blob),
            info.key_type,
            info.fingerprint,
            path.display(),
            line,
            known_hosts::fingerprint_sha256(&key_blob),
            info.fingerprint
        )),
        HostKeyMatch::CertificateAuthorityOnly { line } => Err(format!(
            "known_hosts 只有 @cert-authority 條目（第 {} 行），但此版本不支援 SSH 主機憑證。\n\
             (Only a @cert-authority entry matches; SSH host certificates are not supported.)",
            line
        )),
        HostKeyMatch::NotFound => {
            let prompt = HostKeyPrompt {
                host: host.to_string(),
                port,
                key_type: info.key_type.clone(),
                fingerprint_sha256: info.fingerprint.clone(),
                is_changed: false,
                previous_fingerprint_sha256: None,
                known_hosts_path: path.clone(),
                known_hosts_line: None,
            };
            let decision = match options.host_key_policy {
                HostKeyPolicy::Strict => {
                    return Err(format!(
                        "主機金鑰不在 known_hosts 中（strict 模式拒絕連線）。\n主機: {}:{}\n類型: {}\n指紋: {}\n檔案: {}\n\
                         在主機金鑰政策改選「詢問我」或「接受新金鑰」，或先把此金鑰加入 known_hosts。\n\
                         (Host key not found in known_hosts; strict policy. Choose Ask/Accept-new in the site's Advanced settings, or add the key to known_hosts.)",
                        host,
                        port,
                        info.key_type,
                        info.fingerprint,
                        path.display()
                    ))
                }
                HostKeyPolicy::AcceptNew => HostKeyDecision::TrustAndSave,
                HostKeyPolicy::Ask => match options.prompter.as_mut() {
                    Some(prompter) => match prompter.decide(&prompt) {
                        HostKeyDecision::TrustAndSave => HostKeyDecision::TrustAndSave,
                        HostKeyDecision::TrustOnce => HostKeyDecision::TrustOnce,
                        HostKeyDecision::Abort => {
                            return Err(format!(
                                "使用者拒絕信任主機金鑰 {}:{}（指紋 {}） (host key rejected by user)",
                                host, port, info.fingerprint
                            ))
                        }
                    },
                    None => {
                        return Err(format!(
                            "未知的主機金鑰，且沒有可用的互動提示。\n主機: {}:{}\n類型: {}\n指紋: {}\n\
                             請在主機金鑰政策選擇「接受新金鑰」或先將金鑰加入 {}。\n\
                             (Unknown host key and no prompt available; set host_key_policy=accept-new or add the key to known_hosts.)",
                            host,
                            port,
                            info.key_type,
                            info.fingerprint,
                            path.display()
                        ))
                    }
                },
            };
            match decision {
                HostKeyDecision::TrustAndSave => {
                    let line = known_hosts::append_entry(
                        &path,
                        host,
                        port,
                        &info.key_type,
                        &info.key_blob,
                    )?;
                    Ok((info.clone(), Some(line)))
                }
                HostKeyDecision::TrustOnce => {
                    trust_once(host, port, &info.key_blob);
                    Ok((info.clone(), None))
                }
                HostKeyDecision::Abort => Err("主機金鑰未被信任 (host key not trusted)".to_string()),
            }
        }
    }
}

/// Checks a `known_hosts` file for a stored key without connecting (used by the site manager).
pub fn lookup_known_host(host: &str, port: u16, key_blob: &[u8]) -> HostKeyMatch {
    let store = KnownHosts::load(known_hosts::default_known_hosts_path());
    store.match_key(host, port, key_blob)
}

/// Encodes the SSH public-key blob for a parsed private key (tests/tooling convenience).
pub fn public_key_blob(key: &ParsedPrivateKey) -> &[u8] {
    &key.key_blob
}

/// Human-readable description of the negotiated algorithms (no secrets).
pub fn describe_negotiated(negotiated: &Negotiated) -> String {
    format!(
        "kex={}, hostkey={}, cipher c→s={}, cipher s→c={}, mac c→s={}, mac s→c={}, strict-kex={}",
        negotiated.kex.name(),
        negotiated.host_key.name(),
        negotiated.cipher_client_to_server.name(),
        negotiated.cipher_server_to_client.name(),
        negotiated.mac_client_to_server.name(),
        negotiated.mac_server_to_client.name(),
        negotiated.strict_kex
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::handle::test_support::TestDir;
    use std::io::Write;

    #[test]
    fn policy_and_option_sanitising_are_bounded() {
        assert_eq!(HostKeyPolicy::from_u8(0), HostKeyPolicy::Ask);
        assert_eq!(HostKeyPolicy::from_u8(1), HostKeyPolicy::AcceptNew);
        assert_eq!(HostKeyPolicy::from_u8(2), HostKeyPolicy::Strict);
        assert_eq!(HostKeyPolicy::from_u8(200), HostKeyPolicy::Ask);
        let options = SshOptions {
            timeout_secs: 0,
            keepalive_secs: 0,
            ip_version: 9,
            preferred_kex: 9,
            buffer_size_kb: 1,
            ..Default::default()
        }
        .sanitized();
        assert_eq!(options.timeout_secs, 5);
        assert_eq!(options.keepalive_secs, 5);
        assert_eq!(options.ip_version, 0);
        assert_eq!(options.preferred_kex, 0);
        assert_eq!(options.buffer_size_kb, 16);
        let debug = format!("{options:?}");
        assert!(debug.contains("prompter: false"), "{debug}");
    }

    #[test]
    fn trust_once_is_process_scoped() {
        let host = format!("once-{}.example.com", std::process::id());
        let key = vec![1u8, 2, 3];
        assert!(!is_trusted_once(&host, 22, &key));
        trust_once(&host, 22, &key);
        assert!(is_trusted_once(&host, 22, &key));
        assert!(!is_trusted_once(&host, 22, &[9, 9, 9]));
        assert!(!is_trusted_once(&host, 2222, &key));
    }

    #[test]
    fn host_key_mismatch_error_mentions_mitm_and_fingerprints() {
        // `%TEMP%` fixtures are not reliably writable (locked-down machines, sandboxed test
        // runners); the shared TestDir lives under `target/test-tmp` and cleans itself up.
        let dir = TestDir::new("ssh-mismatch");
        let path = dir.path().join("known_hosts");
        let mut file = std::fs::File::create(&path).unwrap();
        writeln!(
            file,
            "host.example.com ssh-rsa {}",
            base64::encode(b"old-key")
        )
        .unwrap();
        drop(file);
        let mut point = vec![0x04];
        point.extend_from_slice(&[0x11; 64]);
        let info = hostkey::parse_host_key(&hostkey::build_ecdsa_host_key_blob(&point)).unwrap();
        let mut options = SshOptions {
            known_hosts_path: Some(path.clone()),
            ..Default::default()
        };
        let error = verify_and_trust_host_key("host.example.com", 22, &info, &mut options).unwrap_err();
        assert!(error.contains("中間人") || error.to_lowercase().contains("man-in-the-middle"));
        assert!(error.contains(&path.display().to_string()));
    }

    #[test]
    fn strict_unknown_key_is_refused_with_the_fingerprint() {
        let dir = TestDir::new("ssh-strict");
        let path = dir.path().join("known_hosts");
        let mut point = vec![0x04];
        point.extend_from_slice(&[0x22; 64]);
        let info = hostkey::parse_host_key(&hostkey::build_ecdsa_host_key_blob(&point)).unwrap();
        let mut options = SshOptions {
            host_key_policy: HostKeyPolicy::Strict,
            known_hosts_path: Some(path.clone()),
            ..Default::default()
        };
        let error = verify_and_trust_host_key("nokey.example.com", 22, &info, &mut options).unwrap_err();
        assert!(error.contains(&info.fingerprint));
        assert!(error.contains("strict"));
    }

    #[test]
    fn accept_new_writes_the_key_and_then_matches() {
        let dir = TestDir::new("ssh-accept");
        let path = dir.path().join("known_hosts");
        let mut point = vec![0x04];
        point.extend_from_slice(&[0x33; 64]);
        let info = hostkey::parse_host_key(&hostkey::build_ecdsa_host_key_blob(&point)).unwrap();
        let mut options = SshOptions {
            host_key_policy: HostKeyPolicy::AcceptNew,
            known_hosts_path: Some(path.clone()),
            ..Default::default()
        };
        let (_, line) =
            verify_and_trust_host_key("new.example.com", 2222, &info, &mut options).unwrap();
        assert_eq!(line, Some(1));
        let (_, second_line) =
            verify_and_trust_host_key("new.example.com", 2222, &info, &mut options).unwrap();
        assert_eq!(second_line, Some(1), "second connect must match, not append");
    }

    #[test]
    fn platform_gate_reports_a_clear_message_or_none() {
        match platform_gate_message() {
            None => assert!(platform_supported()),
            Some(message) => {
                assert!(message.contains("Windows 8.1"));
                assert!(message.contains("SFTP"));
                assert!(!platform_supported());
            }
        }
    }

    #[test]
    fn known_hosts_lookup_api_is_available() {
        let _ = lookup_known_host("example.invalid", 22, b"key");
    }
}
