//! Multi-Stream P2P LAN Transfer Engine (`src/net_transfer/engine.rs`).
//!
//! Features:
//! - `4..=8` parallel `TcpStream` workers with `TCP_NODELAY` and WinSock `SO_KEEPALIVE`.
//! - Non-locking source file reads (`FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE`).
//! - 4-digit pairing PIN verification + `trusted_peers.json` persistence in `%APPDATA%\SuperCopy`.
//! - `.scpart` partial file resume + automatic retry on transient socket drops.
//! - End-to-end Win32 CNG SHA-256 verification (`FileVerifyEnd` -> `FileVerifyAck`).
//! - RAII `SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED)` sleep guard.
//! - Exponential backoff retry (`10..250 ms`) on `.scpart` rename & `SetFileTime` for AV lock tolerance.

use crate::net_transfer::discovery::{
    create_discovery_udp_socket, decode_discovery_beacon, encode_discovery_beacon_with_mode,
    enumerate_all_local_ipv4_addresses, enumerate_ipv4_interfaces_with_mode,
    join_multicast_on_interfaces, send_discovery_beacon_on_interface, DiscoveredPeer, PeerTable,
    DEFAULT_LAN_PORT,
};
use crate::net_transfer::duplex_session::{
    run_duplex_session, DuplexEvent, DuplexOfferDecision, DuplexTransport,
};
use crate::net_transfer::firewall::{check_inbound_firewall_status_for_port, FirewallStatus};
use crate::net_transfer::protocol::{
    sanitize_relative_path, stream_payload_to_writer, to_manifest_relative_path, CngSha256,
    DuplexStreamHello, ManifestAccept, ManifestFileEntry, ManifestOffer, MsgType, PacketHeader,
    ResumeOffset, MAX_CONTROL_PAYLOAD_LEN, STREAM_CHUNK_SIZE,
};
use crate::net_transfer::udp_transport::{
    probe_udp_reachability, receive_writer_over_rudp, send_reader_over_rudp, LanTransferConfig,
};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream, UdpSocket};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawSocket, AsRawHandle};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use windows::Win32::Foundation::{FILETIME, HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::Networking::WinSock::{
    setsockopt, SOCKET, SOL_SOCKET, SO_KEEPALIVE, SO_RCVBUF, SO_SNDBUF,
};
use windows::Win32::Storage::FileSystem::{
    SetFileTime, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
};
use windows::Win32::System::Power::{
    SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED,
};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

/// Number of parallel TCP data worker connections per transfer session.
pub const DEFAULT_WORKER_STREAMS: u8 = 4;

/// Allocates a UI-only identifier for one LAN transfer (not sent on the wire).
fn next_transfer_id() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Direction of a LAN transfer (used by the UI to label per-file progress).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferDirection {
    Send,
    Receive,
}

/// One file in a transfer plan, shown in the per-file progress list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferFileInfo {
    pub file_id: u32,
    pub relative_path: String,
    pub size: u64,
}

/// Completed-transfer summary shared by the completion card, toasts and WebHooks.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TransferSummary {
    pub success: bool,
    pub files_total: u64,
    pub files_ok: u64,
    pub files_failed: u64,
    pub bytes: u64,
    pub duration_ms: u64,
    pub avg_bps: f64,
    pub sha256_verified: bool,
}

/// Events emitted by [`LanTransferService`] to the UI thread via `mpsc` + `PostMessageW`.
#[derive(Debug, Clone)]
pub enum LanEvent {
    Direct(u32, crate::p2p::State),
    DuplexProgress(crate::net_transfer::duplex_session::DuplexProgress),
    NetworkStatus {
        local_ips: Vec<Ipv4Addr>,
        active_port: u16,
        firewall: FirewallStatus,
    },
    PeersUpdated(Vec<DiscoveredPeer>),
    IncomingOffer {
        session_token: String,
        sender_hostname: String,
        sender_ip: String,
        file_count: usize,
        total_bytes: u64,
        pin: String,
        files: Vec<ManifestFileEntry>,
        receive_dir: std::path::PathBuf,
        expires_in_secs: u32,
        payload_is_dir: bool,
    },
    TransferStarted {
        title: String,
        total_bytes: u64,
        resumed_bytes: u64,
    },
    /// The accepted manifest, emitted before any chunk so the UI can build one row per file.
    TransferPlan {
        transfer_id: u64,
        direction: TransferDirection,
        files: Vec<TransferFileInfo>,
        total_bytes: u64,
    },
    TransferProgress {
        bytes_transferred: u64,
        total_bytes: u64,
        bytes_per_sec: f64,
        eta_seconds: u64,
        current_file: String,
    },
    /// Per-file progress (additive; the aggregate event above stays for older UI code).
    FileProgress {
        transfer_id: u64,
        direction: TransferDirection,
        file_id: u32,
        file_name: String,
        file_bytes: u64,
        file_size: u64,
        files_completed: u32,
        files_failed: u32,
        bytes_per_sec: f64,
    },
    TransferFinished {
        transfer_id: u64,
        success: bool,
        sha256_verified: bool,
        message: String,
    },
    /// Emitted whenever a single file finishes receiving into `receive_dir` over LAN P2P.
    FileReceived {
        relative_path: String,
    },
    /// Live preview of files the connected LAN duplex peer has staged in its send queue.
    PeerStagedFiles {
        files: Vec<crate::net_transfer::duplex_session::StagedFileEntry>,
    },
    /// Authoritative completion with counts/duration/average speed, emitted after the final
    /// acknowledgement (or a terminal failure). The UI uses this for the Completed card.
    TransferCompleted {
        transfer_id: u64,
        direction: TransferDirection,
        summary: TransferSummary,
    },
    /// Progress/status of a serverless share-code session (sender or receiver).
    ///
    /// `role` tells the UI which state machine owns the event: a host session and a receive
    /// session can run at the same time, and their `Failed`/`Stopped` terminal events must not
    /// reset each other (that left a dead session's red "Stop" button showing).
    ShareCodeEvent {
        role: ShareSessionRole,
        event: crate::net_transfer::share_code::ShareCodeEvent,
    },
    /// Connected to a LAN peer over a persistent Single Full-Duplex TCP stream.
    DuplexSessionConnected {
        peer_name: String,
        peer_addr: String,
        transport_mode: String,
    },
    /// The persistent Single Full-Duplex LAN stream disconnected.
    DuplexSessionDisconnected {
        reason: String,
    },
    /// Reports the actual transport mode active on a connected LAN transfer (`"duplex"`, `"udp"`, `"tcp"`).
    SessionModeActive {
        mode: String,
    },
}

/// Direction of a share-code session reported through [`LanEvent::ShareCodeEvent`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShareSessionRole {
    /// This PC hosts the code and sends files.
    Host,
    /// This PC entered the code and receives files.
    Receive,
}

/// Clonable handle that lets share-code workers post [`LanEvent`]s to the UI thread.
#[derive(Clone)]
pub struct UiEventSink {
    tx: mpsc::Sender<LanEvent>,
    hwnd_raw: isize,
    msg: u32,
}

impl UiEventSink {
    pub(crate) fn direct(&self, id: u32, state: crate::p2p::State) {
        send_ui_event(&self.tx, self.hwnd_raw, self.msg, LanEvent::Direct(id, state));
    }

    /// Posts one share-code event and wakes the window so the status line repaints.
    pub fn share_code_event(
        &self,
        role: ShareSessionRole,
        event: crate::net_transfer::share_code::ShareCodeEvent,
    ) {
        send_ui_event(
            &self.tx,
            self.hwnd_raw,
            self.msg,
            LanEvent::ShareCodeEvent { role, event },
        );
    }
}

/// User decision for an incoming untrusted [`ManifestOffer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OfferDecision {
    Accept,
    AcceptAndTrust,
    Decline,
}

/// RAII guard that prevents Windows from entering sleep while a LAN transfer is active.
pub struct ExecutionStateGuard;

impl ExecutionStateGuard {
    pub fn acquire() -> Self {
        unsafe {
            let _ = SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED);
        }
        Self
    }
}

impl Drop for ExecutionStateGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = SetThreadExecutionState(ES_CONTINUOUS);
        }
    }
}

/// Configures a `TcpStream` with `TCP_NODELAY` and WinSock `SO_KEEPALIVE`.
pub fn configure_tcp_stream(stream: &TcpStream, timeout_secs: u64) {
    let _ = stream.set_nodelay(true);
    let to = Some(Duration::from_secs(timeout_secs.max(10)));
    let _ = stream.set_read_timeout(to);
    let _ = stream.set_write_timeout(to);
    unsafe {
        let raw = SOCKET(stream.as_raw_socket() as usize);
        let enable: i32 = 1;
        let bytes = std::slice::from_raw_parts(
            &enable as *const i32 as *const u8,
            std::mem::size_of::<i32>(),
        );
        let _ = setsockopt(raw, SOL_SOCKET, SO_KEEPALIVE, Some(bytes));
        // 8 MB send/recv socket buffers for high-BDP WAN tunnels & multi-gigabit LAN links.
        let buf_size: i32 = 8 * 1024 * 1024;
        let buf_bytes = std::slice::from_raw_parts(
            &buf_size as *const i32 as *const u8,
            std::mem::size_of::<i32>(),
        );
        let _ = setsockopt(raw, SOL_SOCKET, SO_SNDBUF, Some(buf_bytes));
        let _ = setsockopt(raw, SOL_SOCKET, SO_RCVBUF, Some(buf_bytes));
    }
}

/// Opens a source file for reading with `FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE`
/// and automatic `FILE_FLAG_BACKUP_SEMANTICS` retry on `ERROR_SHARING_VIOLATION` / `ERROR_LOCK_VIOLATION`.
pub fn open_shared_read(path: &Path) -> Result<File, String> {
    let share_all = (FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE).0;
    match OpenOptions::new().read(true).share_mode(share_all).open(path) {
        Ok(f) => Ok(f),
        Err(err) => {
            let code = err.raw_os_error().unwrap_or(0) as u32;
            if crate::platform::vss::is_locked_file_error(code) {
                if let Ok(f) = OpenOptions::new()
                    .read(true)
                    .share_mode(share_all)
                    .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
                    .open(path)
                {
                    return Ok(f);
                }
            }
            Err(format!("無法開啟檔案 {:?}: {err}", path))
        }
    }
}

/// Opens a source file with full progressive lock bypass (`FILE_SHARE_*` -> `FILE_FLAG_BACKUP_SEMANTICS`
/// -> Volume Shadow Copy snapshot fallback via [`crate::platform::vss::open_file_with_lock_fallback`]).
pub fn open_shared_read_resilient(
    path: &Path,
) -> Result<crate::platform::vss::LockedFileReader, String> {
    crate::platform::vss::open_file_with_lock_fallback(path)
}

/// Renames `scpart_path` to `final_path` and restores `last_write_time_100ns` with exponential
/// backoff (`10ms..250ms`) to tolerate transient Windows Defender / AV file locks.
pub fn finalize_scpart_file_with_backoff(
    scpart_path: &Path,
    final_path: &Path,
    last_write_time_100ns: u64,
) -> Result<(), String> {
    // Extended backoff (~2.9s total) to tolerate Windows Defender real-time scanning on .exe/.dll/.bin/.rar
    const BACKOFF_MS: [u64; 8] = [25, 50, 100, 200, 350, 500, 750, 1000];
    // Same-directory rename replaces atomically on Windows. A failed commit must
    // leave the previous destination and the resumable sibling intact.
    let mut last_err = String::new();
    let mut renamed = false;
    for (attempt, &delay_ms) in BACKOFF_MS.iter().enumerate() {
        if attempt > 0 {
            thread::sleep(Duration::from_millis(delay_ms));
        }
        match fs::rename(scpart_path, final_path) {
            Ok(()) => {
                renamed = true;
                break;
            }
            Err(e) => {
                last_err = format!("rename {:?} -> {:?} failed: {e}", scpart_path, final_path);
            }
        }
    }
    if !renamed {
        return Err(last_err);
    }

    if last_write_time_100ns > 0 {
        let ft = FILETIME {
            dwLowDateTime: (last_write_time_100ns & 0xFFFF_FFFF) as u32,
            dwHighDateTime: (last_write_time_100ns >> 32) as u32,
        };
        for &delay_ms in &BACKOFF_MS {
            if let Ok(f) = OpenOptions::new().write(true).open(final_path) {
                unsafe {
                    let h = HANDLE(f.as_raw_handle());
                    let _ = SetFileTime(h, None, None, Some(&ft));
                }
                break;
            }
            thread::sleep(Duration::from_millis(delay_ms));
        }
    }
    Ok(())
}

/// Path to `trusted_peers.json` inside `%APPDATA%\SuperCopy`.
pub fn trusted_peers_storage_path() -> PathBuf {
    if let Ok(appdata) = std::env::var("APPDATA") {
        let dir = PathBuf::from(appdata).join("SuperCopy");
        let _ = fs::create_dir_all(&dir);
        dir.join("trusted_peers.json")
    } else {
        PathBuf::from("trusted_peers.json")
    }
}

/// Loads the list of trusted peer IP/hostname keys from `trusted_peers.json`.
pub fn load_trusted_peers() -> Vec<String> {
    let path = trusted_peers_storage_path();
    let Ok(content) = fs::read_to_string(path) else {
        return Vec::new();
    };
    content
        .split('"')
        .enumerate()
        .filter_map(|(i, s)| {
            if i % 2 == 1 && !s.trim().is_empty() && s != "trusted_peers" {
                Some(s.trim().to_string())
            } else {
                None
            }
        })
        .collect()
}

/// Adds `peer_key` to `trusted_peers.json`.
pub fn save_trusted_peer(peer_key: &str) {
    let mut peers = load_trusted_peers();
    if !peers.iter().any(|p| p.eq_ignore_ascii_case(peer_key)) {
        peers.push(peer_key.to_string());
    }
    let items: Vec<String> = peers
        .iter()
        .map(|p| format!("\"{}\"", p.replace('"', "")))
        .collect();
    let json = format!("{{\"trusted_peers\":[{}]}}\n", items.join(","));
    let _ = fs::write(trusted_peers_storage_path(), json);
}

/// Generates a 4-digit pairing PIN (`0000..9999`).
pub fn generate_pairing_pin() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .subsec_nanos();
    let pid = std::process::id();
    let code = ((nanos ^ (pid.wrapping_mul(2654435761))) % 10_000) as u32;
    format!("{code:04}")
}

/// Returns the local machine's hostname.
static DEVICE_NAME: std::sync::OnceLock<std::sync::Mutex<Option<String>>> =
    std::sync::OnceLock::new();

/// Sets the P2P display name chosen in the Welcome Wizard/settings. Empty values fall back to the
/// computer name.
pub fn set_device_name(name: &str) {
    let slot = DEVICE_NAME.get_or_init(|| std::sync::Mutex::new(None));
    if let Ok(mut guard) = slot.lock() {
        let trimmed = name.trim();
        *guard = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        };
    }
}

pub fn local_hostname() -> String {
    if let Some(slot) = DEVICE_NAME.get() {
        if let Ok(guard) = slot.lock() {
            if let Some(name) = guard.as_ref() {
                return name.clone();
            }
        }
    }
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "SuperCopy-PC".to_string())
}

/// Default receive folder: `%USERPROFILE%\Downloads\SuperCopy LAN`.
/// Resolves the user's real Windows Downloads folder via `SHGetKnownFolderPath(FOLDERID_Downloads)`,
/// respecting custom folder redirection (e.g. `D:\Downloads`), with a fallback to `%USERPROFILE%\Downloads`.
pub fn windows_downloads_dir() -> PathBuf {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{FOLDERID_Downloads, SHGetKnownFolderPath, KF_FLAG_DEFAULT};
    unsafe {
        if let Ok(pwstr) = SHGetKnownFolderPath(&FOLDERID_Downloads, KF_FLAG_DEFAULT, None) {
            if !pwstr.is_null() {
                let path_str = pwstr.to_string().unwrap_or_default();
                CoTaskMemFree(Some(pwstr.0 as *const core::ffi::c_void));
                let trimmed = path_str.trim();
                if !trimmed.is_empty() {
                    return PathBuf::from(trimmed);
                }
            }
        }
    }
    let base = std::env::var("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir());
    base.join("Downloads")
}

pub fn default_lan_receive_dir() -> PathBuf {
    windows_downloads_dir().join("SuperCopy LAN")
}

fn file_last_write_100ns(meta: &fs::Metadata) -> u64 {
    use std::os::windows::fs::MetadataExt;
    meta.last_write_time()
}

/// Recursively collects files for a manifest offer from user-selected file/folder paths.
pub fn collect_manifest_files(paths: &[PathBuf]) -> Result<(Vec<(ManifestFileEntry, PathBuf)>, u64), String> {
    let mut out = Vec::new();
    let mut total_bytes = 0u64;
    let mut next_id = 0u32;

    for root in paths {
        if !root.exists() {
            continue;
        }
        let meta = fs::metadata(root).map_err(|e| format!("無法讀取 {:?}: {e}", root))?;
        if meta.is_file() {
            let name = root
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| format!("file_{next_id}"));
            let _ = sanitize_relative_path(&name)?;
            let size = meta.len();
            out.push((
                ManifestFileEntry {
                    file_id: next_id,
                    relative_path: name,
                    size,
                    last_write_time_100ns: file_last_write_100ns(&meta),
                },
                root.clone(),
            ));
            total_bytes += size;
            next_id += 1;
        } else if meta.is_dir() {
            let parent = root.parent().unwrap_or(root.as_path());
            let mut stack = vec![root.clone()];
            while let Some(dir) = stack.pop() {
                let Ok(rd) = fs::read_dir(&dir) else {
                    continue;
                };
                for entry in rd.flatten() {
                    let p = entry.path();
                    let Ok(m) = entry.metadata() else {
                        continue;
                    };
                    if m.is_dir() {
                        stack.push(p);
                    } else if m.is_file() {
                        let rel = to_manifest_relative_path(parent, &p)?;
                        let size = m.len();
                        out.push((
                            ManifestFileEntry {
                                file_id: next_id,
                                relative_path: rel,
                                size,
                                last_write_time_100ns: file_last_write_100ns(&m),
                            },
                            p,
                        ));
                        total_bytes += size;
                        next_id += 1;
                    }
                }
            }
        }
    }
    // Sort lexicographically by relative path for NTFS MFT B-tree insertion locality on receiver.
    out.sort_by(|a, b| a.0.relative_path.cmp(&b.0.relative_path));
    for (idx, (entry, _)) in out.iter_mut().enumerate() {
        entry.file_id = idx as u32;
    }
    Ok((out, total_bytes))
}

struct ActiveIncomingSession {
    offer: ManifestOffer,
    transfer_id: u64,
    dest_dir: PathBuf,
    files_by_id: HashMap<u32, ManifestFileEntry>,
    resume_by_id: HashMap<u32, u64>,
    bytes_done: Arc<AtomicU64>,
    files_verified: Arc<AtomicU64>,
    finished: Arc<AtomicBool>,
    started_at: Instant,
}

/// Background P2P LAN service managing UDP discovery, dynamic TCP listener, and outgoing transfers.
pub struct LanTransferService {
    stop: Arc<AtomicBool>,
    refresh_discovery: Arc<AtomicBool>,
    notify_hwnd_raw: isize,
    notify_msg: u32,
    tx: mpsc::Sender<LanEvent>,
    rx: Mutex<mpsc::Receiver<LanEvent>>,
    active_port: u16,
    local_ips: Arc<Mutex<Vec<Ipv4Addr>>>,
    receive_dir: Arc<Mutex<PathBuf>>,
    config: Arc<Mutex<LanTransferConfig>>,
    pending_decision: Arc<Mutex<Option<(String, OfferDecision)>>>,
    /// Outbound batch channels + cancel tokens for live LAN Single Full-Duplex streams keyed by peer IPv4.
    active_duplex_sessions: Arc<Mutex<HashMap<Ipv4Addr, (mpsc::Sender<Vec<PathBuf>>, Arc<AtomicBool>)>>>,
    threads: Vec<JoinHandle<()>>,
}

impl LanTransferService {
    /// LAN candidate interfaces for discovery/advertisement.
///
/// Honors `lan_filter_virtual_nic`; when the strict scan finds nothing (a VM guest whose only NIC
/// is a virtual adapter, or a Hyper-V-only host) it falls back to including virtual adapters rather
/// than advertising loopback. Never returns a loopback address.
fn lan_candidate_interfaces(
    filter_virtual: bool,
) -> Vec<crate::net_transfer::discovery::PhysicalIpv4Interface> {
    let mut interfaces = enumerate_ipv4_interfaces_with_mode(!filter_virtual);
    if interfaces.is_empty() && filter_virtual {
        interfaces = enumerate_ipv4_interfaces_with_mode(true);
    }
    interfaces.retain(|iface| !iface.ip.is_loopback());
    interfaces
}

pub fn lan_candidate_addresses(filter_virtual: bool) -> Vec<Ipv4Addr> {
    Self::lan_candidate_interfaces(filter_virtual)
        .into_iter()
        .map(|iface| iface.ip)
        .collect()
}

/// Starts the LAN discovery and TCP receiver threads, posting `notify_msg` to `notify_hwnd_raw`.
    pub fn start(notify_hwnd_raw: isize, notify_msg: u32) -> Self {
        Self::start_with_config(notify_hwnd_raw, notify_msg, LanTransferConfig::default())
    }

    /// Starts the LAN discovery and TCP/RUDP receiver threads with explicit [`LanTransferConfig`].
    pub fn start_with_config(
        notify_hwnd_raw: isize,
        notify_msg: u32,
        initial_cfg: LanTransferConfig,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let refresh_discovery = Arc::new(AtomicBool::new(false));
        let local_ips = Arc::new(Mutex::new(Vec::new()));
        let receive_dir = Arc::new(Mutex::new(default_lan_receive_dir()));
        let config = Arc::new(Mutex::new(initial_cfg.clone()));
        let pending_decision = Arc::new(Mutex::new(None));
        let active_sessions = Arc::new(Mutex::new(HashMap::new()));
        let active_duplex_sessions: Arc<
            Mutex<HashMap<Ipv4Addr, (mpsc::Sender<Vec<PathBuf>>, Arc<AtomicBool>)>>,
        > = Arc::new(Mutex::new(HashMap::new()));

        let start_port = initial_cfg.base_port.clamp(1024, 65000);
        let max_port = start_port.saturating_add(32);
        let reserved_share_port = Some(initial_cfg.share_code_port.clamp(1024, 65000));
        let listener_opt =
            crate::net_transfer::discovery::bind_dynamic_tcp_listener_range_excluding(
                start_port,
                max_port,
                reserved_share_port,
            )
            .or_else(|_| {
                crate::net_transfer::discovery::bind_dynamic_tcp_listener_range_excluding(
                    crate::net_transfer::discovery::DEFAULT_LAN_PORT,
                    crate::net_transfer::discovery::MAX_LAN_PORT,
                    reserved_share_port,
                )
            })
            .or_else(|_| {
                TcpListener::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)).map(|l| {
                    let p = l.local_addr().map(|a| a.port()).unwrap_or(DEFAULT_LAN_PORT);
                    (l, p)
                })
            });
        let (listener, active_port) = match listener_opt {
            Ok(pair) => pair,
            Err(err) => {
                crate::platform::console::log_error(
                    "P2P",
                    &format!("LAN TCP listener bind failed ({err}); LAN receive disabled until retry."),
                );
                return Self {
                    stop,
                    refresh_discovery,
                    notify_hwnd_raw,
                    notify_msg,
                    tx,
                    rx: Mutex::new(rx),
                    active_port: start_port,
                    local_ips,
                    receive_dir,
                    config,
                    pending_decision,
                    active_duplex_sessions,
                    threads: Vec::new(),
                };
            }
        };
        let _ = listener.set_nonblocking(true);

        let mut threads = Vec::new();

        // 1. Initial firewall & network status probe thread
        {
            let tx_fw = tx.clone();
            let ips_clone = Arc::clone(&local_ips);
            let auto_fw = initial_cfg.auto_firewall;
            let filter_virtual = initial_cfg.filter_virtual_nic;
            threads.push(thread::spawn(move || {
                let ips = Self::lan_candidate_addresses(filter_virtual);
                if let Ok(mut g) = ips_clone.lock() {
                    *g = ips.clone();
                }
                let fw = if auto_fw {
                    check_inbound_firewall_status_for_port(active_port)
                } else {
                    FirewallStatus {
                        allowed: true,
                        detail: "已略過啟動時自動防火牆檢測".to_string(),
                    }
                };
                send_ui_event(
                    &tx_fw,
                    notify_hwnd_raw,
                    notify_msg,
                    LanEvent::NetworkStatus {
                        local_ips: ips,
                        active_port,
                        firewall: fw,
                    },
                );
            }));
        }

        // 2. UDP Multicast Discovery Beacon & Listener thread
        {
            let stop_udp = Arc::clone(&stop);
            let refresh_udp = Arc::clone(&refresh_discovery);
            let tx_udp = tx.clone();
            let ips_udp = Arc::clone(&local_ips);
            let cfg_udp = Arc::clone(&config);
            let instance_id = format!("sc-{}-{}", std::process::id(), active_port);
            threads.push(thread::spawn(move || {
                let udp_opt = create_discovery_udp_socket().ok();
                // Filter self-machine IPs and collapse multi-instance remote PCs to 1 row per host.
                let mut peer_table = PeerTable::new();
                let mut all_local_ips = enumerate_all_local_ipv4_addresses();
                let mut last_beacon = Instant::now() - Duration::from_secs(10);
                let mut buf = [0u8; 1024];

                while !stop_udp.load(Ordering::Relaxed) {
                    let (multicast_on, beacon_sec, local_mode, filter_virtual) = cfg_udp
                        .lock()
                        .map(|c| {
                            (
                                c.multicast_enable,
                                c.beacon_interval_sec.clamp(1, 60) as u64,
                                c.transport_mode.clone(),
                                c.filter_virtual_nic,
                            )
                        })
                        .unwrap_or_else(|_| (true, 2, "auto".to_string(), true));
                    let refresh = refresh_udp.swap(false, Ordering::AcqRel);
                    if refresh || last_beacon.elapsed() >= Duration::from_secs(beacon_sec) {
                        last_beacon = Instant::now();
                        let hostname = local_hostname();
                        let fresh_ifaces = Self::lan_candidate_interfaces(filter_virtual);
                        let fresh_ips: Vec<Ipv4Addr> = fresh_ifaces.iter().map(|i| i.ip).collect();
                        all_local_ips = enumerate_all_local_ipv4_addresses();
                        let mut ips_changed = false;
                        if let Ok(mut g) = ips_udp.lock() {
                            if *g != fresh_ips {
                                *g = fresh_ips.clone();
                                ips_changed = true;
                            }
                        }
                        if ips_changed {
                            if let Some(ref udp) = udp_opt {
                                join_multicast_on_interfaces(udp, &fresh_ips);
                            }
                            let fw = check_inbound_firewall_status_for_port(active_port);
                            send_ui_event(
                                &tx_udp,
                                notify_hwnd_raw,
                                notify_msg,
                                LanEvent::NetworkStatus {
                                    local_ips: fresh_ips.clone(),
                                    active_port,
                                    firewall: fw,
                                },
                            );
                        }
                        // Prune offline peers not seen for > 15s (and purge any newly acquired local IPs).
                        let now_ms = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_millis() as u64;
                        if let Some(list) = peer_table.prune(now_ms, 15_000, &all_local_ips) {
                            send_ui_event(
                                &tx_udp,
                                notify_hwnd_raw,
                                notify_msg,
                                LanEvent::PeersUpdated(list),
                            );
                        }
                        if multicast_on {
                            if let Some(ref udp) = udp_opt {
                                for iface in &fresh_ifaces {
                                    let beacon = encode_discovery_beacon_with_mode(
                                        &instance_id,
                                        &hostname,
                                        iface.ip,
                                        active_port,
                                        &local_mode,
                                    );
                                    send_discovery_beacon_on_interface(
                                        udp,
                                        iface,
                                        beacon.as_bytes(),
                                    );
                                }
                            }
                        }
                    }

                    if multicast_on {
                        if let Some(ref udp) = udp_opt {
                            if let Ok((n, src)) = udp.recv_from(&mut buf) {
                                if let Ok(text) = std::str::from_utf8(&buf[..n]) {
                                    let now_ms = SystemTime::now()
                                        .duration_since(UNIX_EPOCH)
                                        .unwrap_or_default()
                                        .as_millis() as u64;
                                    if let Some(peer) = decode_discovery_beacon(text, src, now_ms) {
                                        let src_ip = match src {
                                            SocketAddr::V4(v4) => Some(*v4.ip()),
                                            _ => None,
                                        };
                                        if let Some(list) = peer_table.record_beacon(
                                            peer,
                                            src_ip,
                                            &instance_id,
                                            &all_local_ips,
                                        ) {
                                            send_ui_event(
                                                &tx_udp,
                                                notify_hwnd_raw,
                                                notify_msg,
                                                LanEvent::PeersUpdated(list),
                                            );
                                        }
                                    }
                                }
                            }
                        } else {
                            thread::sleep(Duration::from_millis(250));
                        }
                    } else {
                        thread::sleep(Duration::from_millis(250));
                    }
                }
            }));
        }

        // 3. TCP Receiver Accept Loop thread
        {
            let stop_tcp = Arc::clone(&stop);
            let tx_tcp = tx.clone();
            let recv_dir_tcp = Arc::clone(&receive_dir);
            let cfg_tcp = Arc::clone(&config);
            let decision_tcp = Arc::clone(&pending_decision);
            let sessions_tcp = Arc::clone(&active_sessions);
            let duplex_sessions_tcp = Arc::clone(&active_duplex_sessions);
            threads.push(thread::spawn(move || {
                while !stop_tcp.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, peer_addr)) => {
                            let _ = stream.set_nonblocking(false);
                            configure_tcp_stream(&stream, 30);
                            let tx_conn = tx_tcp.clone();
                            let rdir = Arc::clone(&recv_dir_tcp);
                            let cfg_c = Arc::clone(&cfg_tcp);
                            let dec = Arc::clone(&decision_tcp);
                            let sess = Arc::clone(&sessions_tcp);
                            let d_sess = Arc::clone(&duplex_sessions_tcp);
                            let stop_c = Arc::clone(&stop_tcp);
                            thread::spawn(move || {
                                handle_incoming_tcp_stream(
                                    stream,
                                    peer_addr,
                                    tx_conn,
                                    notify_hwnd_raw,
                                    notify_msg,
                                    rdir,
                                    cfg_c,
                                    dec,
                                    sess,
                                    d_sess,
                                    stop_c,
                                );
                            });
                        }
                        Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(80));
                        }
                        Err(_) => {
                            thread::sleep(Duration::from_millis(150));
                        }
                    }
                }
            }));
        }

        Self {
            stop,
            refresh_discovery,
            notify_hwnd_raw,
            notify_msg,
            tx,
            rx: Mutex::new(rx),
            active_port,
            local_ips,
            receive_dir,
            config,
            pending_decision,
            active_duplex_sessions,
            threads,
        }
    }

    /// Updates live P2P LAN & RUDP settings without restarting the listener.
    pub fn update_config(&self, cfg: LanTransferConfig) {
        if let Ok(mut g) = self.config.lock() {
            *g = cfg;
        }
    }

    /// Snapshot of current [`LanTransferConfig`].
    pub fn config(&self) -> LanTransferConfig {
        self.config
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// Drains all pending [`LanEvent`] items queued for the UI thread.
    pub fn drain_events(&self) -> Vec<LanEvent> {
        if self.notify_hwnd_raw != 0 {
            notify_flag_for(self.notify_hwnd_raw).store(false, Ordering::Release);
        }
        let mut out = Vec::new();
        if let Ok(rx) = self.rx.lock() {
            while let Ok(ev) = rx.try_recv() {
                out.push(ev);
            }
        }
        out
    }

    /// Clonable sink for worker threads (share-code sessions) to post events to the UI thread.
    pub fn event_sink(&self) -> UiEventSink {
        UiEventSink {
            tx: self.tx.clone(),
            hwnd_raw: self.notify_hwnd_raw,
            msg: self.notify_msg,
        }
    }

    /// Active TCP listener port bound in `53318..=53350`.
    pub fn active_port(&self) -> u16 {
        self.active_port
    }

    /// Updates the destination directory for incoming LAN transfers.
    pub fn set_receive_dir(&self, dir: PathBuf) {
        if let Ok(mut g) = self.receive_dir.lock() {
            *g = dir;
        }
    }

    /// Current destination directory for incoming LAN transfers.
    pub fn receive_dir(&self) -> PathBuf {
        self.receive_dir
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| default_lan_receive_dir())
    }

    /// Re-enumerates local IPv4 addresses and firewall status on a background thread and notifies
    /// the UI so clicking "Refresh IP" never blocks `WndProc`.
    pub fn refresh_peers(&self) {
        self.refresh_discovery.store(true, Ordering::Release);
    }

    pub fn refresh_network(&self) {
        self.refresh_peers();
        let tx = self.tx.clone();
        let ips_arc = Arc::clone(&self.local_ips);
        let hwnd_raw = self.notify_hwnd_raw;
        let msg = self.notify_msg;
        let port = self.active_port;
        let filter_virtual = self.config().filter_virtual_nic;
        thread::spawn(move || {
            let ips = Self::lan_candidate_addresses(filter_virtual);
            if let Ok(mut g) = ips_arc.lock() {
                *g = ips.clone();
            }
            let firewall = check_inbound_firewall_status_for_port(port);
            send_ui_event(
                &tx,
                hwnd_raw,
                msg,
                LanEvent::NetworkStatus {
                    local_ips: ips,
                    active_port: port,
                    firewall,
                },
            );
        });
    }

    /// Re-checks Windows Defender Firewall inbound rule status on a background thread.
    pub fn refresh_firewall_status(&self) {
        let tx = self.tx.clone();
        let ips_arc = Arc::clone(&self.local_ips);
        let hwnd_raw = self.notify_hwnd_raw;
        let msg = self.notify_msg;
        let port = self.active_port;
        thread::spawn(move || {
            let fw = check_inbound_firewall_status_for_port(port);
            let ips = ips_arc.lock().map(|g| g.clone()).unwrap_or_default();
            send_ui_event(
                &tx,
                hwnd_raw,
                msg,
                LanEvent::NetworkStatus {
                    local_ips: ips,
                    active_port: port,
                    firewall: fw,
                },
            );
        });
    }

    /// Records the user's Accept / Decline / Trust decision for an incoming offer.
    pub fn respond_to_offer(&self, session_token: String, decision: OfferDecision) {
        if let Ok(mut g) = self.pending_decision.lock() {
            *g = Some((session_token, decision));
        }
    }

    /// Returns `true` when at least one persistent LAN Single Full-Duplex stream is connected.
    pub fn has_active_duplex_session(&self) -> bool {
        self.active_duplex_sessions
            .lock()
            .map(|g| !g.is_empty())
            .unwrap_or(false)
    }

    /// Returns `true` when a persistent LAN Single Full-Duplex stream is connected for `peer_ip`.
    pub fn has_active_duplex_session_for(&self, peer_ip: Ipv4Addr) -> bool {
        self.active_duplex_sessions
            .lock()
            .map(|g| g.contains_key(&peer_ip))
            .unwrap_or(false)
    }

    /// Pushes a batch of paths into the live LAN Single Full-Duplex stream for `peer_ip`.
    pub fn enqueue_duplex_batch_for(&self, peer_ip: Ipv4Addr, paths: Vec<PathBuf>) -> Result<(), String> {
        let tx = self
            .active_duplex_sessions
            .lock()
            .ok()
            .and_then(|g| g.get(&peer_ip).map(|(tx, _)| tx.clone()))
            .ok_or_else(|| format!("No active LAN full-duplex session for {peer_ip}"))?;
        tx.send(paths)
            .map_err(|_| "Active LAN full-duplex session closed".to_string())
    }

    /// Pushes a batch of paths into the active LAN Single Full-Duplex stream when one is connected.
    pub fn enqueue_duplex_batch(&self, paths: Vec<PathBuf>) -> Result<(), String> {
        let tx = self
            .active_duplex_sessions
            .lock()
            .ok()
            .and_then(|g| g.values().next().map(|(tx, _)| tx.clone()))
            .ok_or_else(|| "No active LAN full-duplex session".to_string())?;
        tx.send(paths)
            .map_err(|_| "Active LAN full-duplex session closed".to_string())
    }

    /// Cleanly disconnects all active LAN Single Full-Duplex streams.
    pub fn disconnect_duplex_session(&self) {
        if let Ok(mut map) = self.active_duplex_sessions.lock() {
            for (_, (_, tok)) in map.drain() {
                tok.store(true, Ordering::SeqCst);
            }
        }
    }

    /// Launches an outgoing multi-stream P2P transfer to `target` (`IP:Port`).
    /// Returns the transfer id so a multi-target sender can map progress events back to a peer.
    pub fn send_files_to_peer(&self, target: SocketAddrV4, paths: Vec<PathBuf>) -> u64 {
        let transfer_id = next_transfer_id();
        let cfg = self.config();
        // Always reuse a live full-duplex stream for this exact target peer IPv4 (including
        // inbound duplex streams opened by the remote peer, regardless of local mode dropdown).
        if self.enqueue_duplex_batch_for(*target.ip(), paths.clone()).is_ok() {
            return transfer_id;
        }

        let tx = self.tx.clone();
        let hwnd_raw = self.notify_hwnd_raw;
        let msg = self.notify_msg;
        let stop = Arc::clone(&self.stop);
        let recv_dir = Arc::clone(&self.receive_dir);
        let pending_dec = Arc::clone(&self.pending_decision);
        let active_dsess = Arc::clone(&self.active_duplex_sessions);
        let local_ip = self
            .local_ips
            .lock()
            .ok()
            .and_then(|g| g.first().copied())
            .unwrap_or(Ipv4Addr::LOCALHOST);

        thread::spawn(move || {
            let _sleep_guard = if cfg.prevent_sleep {
                Some(ExecutionStateGuard::acquire())
            } else {
                None
            };
            if matches!(cfg.transport_mode.as_str(), "duplex" | "auto") {
                match try_open_lan_duplex_session(
                    target,
                    paths.clone(),
                    &cfg,
                    &tx,
                    hwnd_raw,
                    msg,
                    &recv_dir,
                    &pending_dec,
                    &active_dsess,
                    &stop,
                ) {
                    Ok(true) => return,
                    Ok(false) => {
                        // Legacy peer without DuplexStreamOpen support: fall back transparently.
                        crate::platform::console::log_event(
                            "P2P",
                            &format!("Peer {target} does not support DuplexStreamOpen; falling back to legacy TCP"),
                        );
                    }
                    Err(err) => {
                        send_ui_event(
                            &tx,
                            hwnd_raw,
                            msg,
                            LanEvent::TransferFinished {
                                transfer_id,
                                success: false,
                                sha256_verified: false,
                                message: err,
                            },
                        );
                        return;
                    }
                }
            }
            if let Err(err) = run_outgoing_transfer(
                target,
                local_ip,
                &paths,
                &cfg,
                &tx,
                hwnd_raw,
                msg,
                &stop,
                transfer_id,
            ) {
                send_ui_event(
                    &tx,
                    hwnd_raw,
                    msg,
                    LanEvent::TransferFinished {
                        transfer_id,
                        success: false,
                        sha256_verified: false,
                        message: err,
                    },
                );
            }
        });
        transfer_id
    }

    /// Starts the same payload to several peers concurrently. Returns `(peer, transfer_id)` so the
    /// UI can show one row per destination.
    pub fn send_files_to_peers(
        &self,
        targets: &[SocketAddrV4],
        paths: Vec<PathBuf>,
    ) -> Vec<(SocketAddrV4, u64)> {
        targets
            .iter()
            .map(|target| (*target, self.send_files_to_peer(*target, paths.clone())))
            .collect()
    }
}

impl Drop for LanTransferService {
    fn drop(&mut self) {
        self.disconnect_duplex_session();
        self.stop.store(true, Ordering::Relaxed);
        if self.notify_hwnd_raw != 0 {
            notify_flag_for(self.notify_hwnd_raw).store(false, Ordering::Release);
        }
        let deadline = Instant::now() + Duration::from_millis(400);
        for handle in self.threads.drain(..) {
            while !handle.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
            if handle.is_finished() {
                let _ = handle.join();
            }
        }
    }
}

fn notify_flag_for(hwnd_raw: isize) -> Arc<AtomicBool> {
    static FLAGS: std::sync::OnceLock<Mutex<HashMap<isize, Arc<AtomicBool>>>> =
        std::sync::OnceLock::new();
    let map = FLAGS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    Arc::clone(
        guard
            .entry(hwnd_raw)
            .or_insert_with(|| Arc::new(AtomicBool::new(false))),
    )
}

fn send_ui_event(
    tx: &mpsc::Sender<LanEvent>,
    notify_hwnd_raw: isize,
    notify_msg: u32,
    event: LanEvent,
) {
    match &event {
        LanEvent::TransferFinished {
            transfer_id,
            success,
            sha256_verified,
            message,
        } => {
            crate::platform::console::log_event(
                "P2P",
                &format!(
                    "Transfer #{transfer_id} finished: success={success}, verified={sha256_verified}, msg={message}"
                ),
            );
        }
        LanEvent::TransferCompleted {
            transfer_id,
            direction,
            summary,
        } => {
            crate::platform::console::log_event(
                "P2P",
                &format!("Transfer #{transfer_id} ({direction:?}) completed: {summary:?}"),
            );
        }
        LanEvent::ShareCodeEvent {
            event: crate::net_transfer::share_code::ShareCodeEvent::DuplexProgress(_)
                | crate::net_transfer::share_code::ShareCodeEvent::FileDone { .. }, ..
        } => {}
        LanEvent::ShareCodeEvent { role, event } => {
            crate::platform::console::log_event(
                "SHARE",
                &format!("{role:?} {event:?}"),
            );
        }
        _ => {}
    }
    let _ = tx.send(event);
    if notify_hwnd_raw != 0 {
        let flag = notify_flag_for(notify_hwnd_raw);
        if !flag.swap(true, Ordering::AcqRel) {
            let posted = unsafe {
                PostMessageW(
                    Some(&HWND(notify_hwnd_raw as *mut core::ffi::c_void)),
                    notify_msg,
                    WPARAM(0),
                    LPARAM(0),
                )
            };
            if posted.is_err() {
                flag.store(false, Ordering::Release);
            }
        }
    }
}

fn read_bounded_control_payload<R: Read>(reader: &mut R, len: u64) -> Result<String, String> {
    if len > MAX_CONTROL_PAYLOAD_LEN {
        return Err(format!("Control payload too large: {len} bytes"));
    }
    let mut buf = vec![0u8; len as usize];
    reader
        .read_exact(&mut buf)
        .map_err(|e| format!("Failed to read control payload: {e}"))?;
    String::from_utf8(buf).map_err(|e| format!("Invalid UTF-8 in control payload: {e}"))
}

#[allow(clippy::too_many_arguments)]
fn handle_incoming_tcp_stream(
    mut stream: TcpStream,
    peer_addr: SocketAddr,
    tx: mpsc::Sender<LanEvent>,
    notify_hwnd_raw: isize,
    notify_msg: u32,
    receive_dir: Arc<Mutex<PathBuf>>,
    config_arc: Arc<Mutex<LanTransferConfig>>,
    pending_decision: Arc<Mutex<Option<(String, OfferDecision)>>>,
    active_sessions: Arc<Mutex<HashMap<String, Arc<ActiveIncomingSession>>>>,
    active_duplex_sessions: Arc<
        Mutex<HashMap<Ipv4Addr, (mpsc::Sender<Vec<PathBuf>>, Arc<AtomicBool>)>>,
    >,
    stop: Arc<AtomicBool>,
) {
    let Ok(first_hdr) = PacketHeader::read_from(&mut stream) else {
        return;
    };
    let cfg = config_arc
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();

    match first_hdr.msg_type {
        MsgType::ManifestOffer => {
            let Ok(json) = read_bounded_control_payload(&mut stream, first_hdr.payload_len) else {
                return;
            };
            let Ok(mut offer) = ManifestOffer::from_json(&json) else {
                return;
            };
            let transfer_id = next_transfer_id();
            if offer.sender_ip.is_empty() {
                offer.sender_ip = peer_addr.ip().to_string();
            }

            let trusted_list = load_trusted_peers();
            let is_trusted = trusted_list
                .iter()
                .any(|p| p.eq_ignore_ascii_case(&offer.sender_ip));
            let should_ask = match cfg.receive_confirm.as_str() {
                "auto" => false,
                "trusted" => !is_trusted,
                _ => true,
            };

            if should_ask {
                send_ui_event(
                    &tx,
                    notify_hwnd_raw,
                    notify_msg,
                    LanEvent::IncomingOffer {
                        session_token: offer.session_token.clone(),
                        sender_hostname: offer.sender_hostname.clone(),
                        sender_ip: offer.sender_ip.clone(),
                        file_count: offer.files.len(),
                        total_bytes: offer.total_bytes,
                        pin: offer.pin.clone(),
                        files: offer.files.clone(),
                        receive_dir: receive_dir
                            .lock()
                            .map(|g| g.clone())
                            .unwrap_or_else(|_| default_lan_receive_dir()),
                        expires_in_secs: 60,
                        payload_is_dir: offer.payload_is_dir,
                    },
                );

                let wait_start = Instant::now();
                let mut accepted = false;
                while wait_start.elapsed() < Duration::from_secs(60)
                    && !stop.load(Ordering::Relaxed)
                {
                    if let Ok(mut guard) = pending_decision.lock() {
                        if let Some((ref tok, decision)) = *guard {
                            if tok == &offer.session_token {
                                let dec = decision;
                                *guard = None;
                                match dec {
                                    OfferDecision::Accept => {
                                        accepted = true;
                                        break;
                                    }
                                    OfferDecision::AcceptAndTrust => {
                                        save_trusted_peer(&offer.sender_ip);
                                        accepted = true;
                                        break;
                                    }
                                    OfferDecision::Decline => {
                                        accepted = false;
                                        break;
                                    }
                                }
                            }
                        }
                    }
                    thread::sleep(Duration::from_millis(80));
                }

                if !accepted {
                    let rej = PacketHeader::new(MsgType::ManifestReject, 0, 0);
                    let _ = rej.write_to(&mut stream);
                    return;
                }
            }

            let dest_root = receive_dir
                .lock()
                .map(|g| g.clone())
                .unwrap_or_else(|_| default_lan_receive_dir());
            let _ = fs::create_dir_all(&dest_root);

            let mut resume_offsets = Vec::new();
            let mut resume_by_id = HashMap::new();
            let mut files_by_id = HashMap::new();
            let mut resumed_bytes = 0u64;

            for f in &offer.files {
                files_by_id.insert(f.file_id, f.clone());
                if cfg.resume_scpart {
                    if let Ok(rel) = sanitize_relative_path(&f.relative_path) {
                        let scpart = dest_root.join(format!("{}.scpart", rel.display()));
                        if let Ok(meta) = fs::metadata(&scpart) {
                            let existing = meta.len();
                            if existing > 0 && existing < f.size {
                                resume_offsets.push(ResumeOffset {
                                    file_id: f.file_id,
                                    offset: existing,
                                });
                                resume_by_id.insert(f.file_id, existing);
                                resumed_bytes += existing;
                            }
                        }
                    }
                }
            }

            let session = Arc::new(ActiveIncomingSession {
                offer: offer.clone(),
                transfer_id,
                dest_dir: dest_root,
                files_by_id,
                resume_by_id,
                bytes_done: Arc::new(AtomicU64::new(resumed_bytes)),
                files_verified: Arc::new(AtomicU64::new(0)),
                finished: Arc::new(AtomicBool::new(false)),
                started_at: Instant::now(),
            });
            if let Ok(mut map) = active_sessions.lock() {
                map.insert(offer.session_token.clone(), Arc::clone(&session));
            }

            let accept = ManifestAccept {
                session_token: offer.session_token.clone(),
                worker_streams: (cfg
                    .parallel_streams
                    .clamp(1, crate::net_transfer::udp_transport::MAX_PARALLEL_STREAMS))
                    as u8,
                resume_offsets,
            };
            let acc_bytes = accept.to_json().into_bytes();
            let acc_hdr =
                PacketHeader::new(MsgType::ManifestAccept, 0, acc_bytes.len() as u64);
            if acc_hdr.write_to(&mut stream).is_err() || stream.write_all(&acc_bytes).is_err() {
                return;
            }

            let incoming_mode = if offer.transport_mode.eq_ignore_ascii_case("hybrid") {
                "hybrid"
            } else if offer.transport_mode.eq_ignore_ascii_case("udp") {
                "udp"
            } else {
                "tcp"
            };
            send_ui_event(
                &tx,
                notify_hwnd_raw,
                notify_msg,
                LanEvent::SessionModeActive {
                    mode: incoming_mode.to_string(),
                },
            );
            send_ui_event(
                &tx,
                notify_hwnd_raw,
                notify_msg,
                LanEvent::TransferStarted {
                    title: crate::ui::i18n::fill_template(
                        crate::ui::i18n::tf("lan.status.receiving_from"),
                        &[&offer.sender_hostname],
                    ),
                    total_bytes: offer.total_bytes,
                    resumed_bytes,
                },
            );
            send_ui_event(
                &tx,
                notify_hwnd_raw,
                notify_msg,
                LanEvent::TransferPlan {
                    transfer_id,
                    direction: TransferDirection::Receive,
                    files: offer
                        .files
                        .iter()
                        .map(|file| TransferFileInfo {
                            file_id: file.file_id,
                            relative_path: file.relative_path.clone(),
                            size: file.size,
                        })
                        .collect(),
                    total_bytes: offer.total_bytes,
                },
            );

                    // Keep the sender's control connection alive and confirm only after every
                    // worker has finalized its files. The sender waits on this connection.
                    let ack_session = Arc::clone(&session);
                    let ack_stop = Arc::clone(&stop);
                    let ack_sessions = Arc::clone(&active_sessions);
                    let ack_tok = offer.session_token.clone();
                    let mut ack_stream = stream;
                    let _ = thread::spawn(move || {
                        while !ack_session.finished.load(Ordering::Acquire)
                            && !ack_stop.load(Ordering::Relaxed)
                        {
                            thread::sleep(Duration::from_millis(20));
                        }
                        if ack_session.finished.load(Ordering::Acquire)
                            && ack_session.files_verified.load(Ordering::Relaxed)
                                >= ack_session.offer.files.len() as u64
                        {
                            let ack = PacketHeader::new(MsgType::TransferCompleteAck, 0, 0);
                            let _ = ack.write_to(&mut ack_stream);
                            let _ = ack_stream.flush();
                        }
                        if let Ok(mut map) = ack_sessions.lock() {
                            map.remove(&ack_tok);
                        }
                    });

            // Receiver idle watchdog: prevents UI from hanging forever if firewall blocks data
            // channels or sender aborts mid-transfer.
            let wd_sess = Arc::clone(&session);
            let wd_stop = Arc::clone(&stop);
            let wd_tx = tx.clone();
            let wd_sessions = Arc::clone(&active_sessions);
            let wd_tok = offer.session_token.clone();
            let _ = thread::spawn(move || {
                let mut last_bytes = wd_sess.bytes_done.load(Ordering::Relaxed);
                let mut last_files = wd_sess.files_verified.load(Ordering::Relaxed);
                let mut idle_secs = 0u32;
                while !wd_stop.load(Ordering::Relaxed)
                    && !wd_sess.finished.load(Ordering::Acquire)
                {
                    thread::sleep(Duration::from_secs(1));
                    let cur_b = wd_sess.bytes_done.load(Ordering::Relaxed);
                    let cur_f = wd_sess.files_verified.load(Ordering::Relaxed);
                    if cur_b != last_bytes || cur_f != last_files {
                        last_bytes = cur_b;
                        last_files = cur_f;
                        idle_secs = 0;
                    } else {
                        idle_secs += 1;
                        if idle_secs >= 15 {
                            if wd_sess
                                .finished
                                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                                .is_ok()
                            {
                                if let Ok(mut map) = wd_sessions.lock() {
                                    map.remove(&wd_tok);
                                }
                                send_ui_event(
                                    &wd_tx,
                                    notify_hwnd_raw,
                                    notify_msg,
                                    LanEvent::TransferFinished {
                                        transfer_id: wd_sess.transfer_id,
                                        success: false,
                                        sha256_verified: false,
                                        message: "接收逾時：連線中斷或被防火牆阻擋（請點「一鍵修復防火牆」或切換 TCP 模式）".to_string(),
                                    },
                                );
                            }
                            break;
                        }
                    }
                }
            });
        }
        MsgType::HelloHandshake => {
            let _sleep_guard = if cfg.prevent_sleep {
                Some(ExecutionStateGuard::acquire())
            } else {
                None
            };
            let Ok(token) = read_bounded_control_payload(&mut stream, first_hdr.payload_len) else {
                return;
            };
            let session = active_sessions
                .lock()
                .ok()
                .and_then(|m| m.get(token.trim()).cloned());
            let Some(session) = session else {
                return;
            };
            receive_worker_loop(
                &mut stream,
                &session,
                &cfg,
                &tx,
                notify_hwnd_raw,
                notify_msg,
                &stop,
            );
        }
        MsgType::DuplexStreamOpen => {
            let _sleep_guard = if cfg.prevent_sleep {
                Some(ExecutionStateGuard::acquire())
            } else {
                None
            };
            let Ok(json) = read_bounded_control_payload(&mut stream, first_hdr.payload_len) else {
                return;
            };
            let Ok(peer_hello) = DuplexStreamHello::from_json(&json) else {
                return;
            };
            let reply = DuplexStreamHello {
                session_token: peer_hello.session_token.clone(),
                hostname: local_hostname(),
                pin: peer_hello.pin.clone(),
                duplex: true,
                transport_mode: "duplex".to_string(),
            };
            let reply_bytes = reply.to_json().into_bytes();
            let reply_hdr = PacketHeader::new(MsgType::DuplexStreamReady, 0, reply_bytes.len() as u64);
            if reply_hdr.write_to(&mut stream).is_err()
                || stream.write_all(&reply_bytes).is_err()
                || stream.flush().is_err()
            {
                return;
            }
            let peer_name = if peer_hello.hostname.is_empty() {
                peer_addr.ip().to_string()
            } else {
                peer_hello.hostname
            };
            let peer_ip_v4 = match peer_addr {
                SocketAddr::V4(v4) => *v4.ip(),
                SocketAddr::V6(_) => Ipv4Addr::LOCALHOST,
            };
            run_lan_duplex_session(
                stream,
                peer_ip_v4,
                peer_name,
                peer_addr.to_string(),
                None,
                &cfg,
                &tx,
                notify_hwnd_raw,
                notify_msg,
                &receive_dir,
                &pending_decision,
                &active_duplex_sessions,
                &stop,
            );
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn try_open_lan_duplex_session(
    target: SocketAddrV4,
    initial_paths: Vec<PathBuf>,
    cfg: &LanTransferConfig,
    tx: &mpsc::Sender<LanEvent>,
    notify_hwnd_raw: isize,
    notify_msg: u32,
    receive_dir: &Arc<Mutex<PathBuf>>,
    pending_decision: &Arc<Mutex<Option<(String, OfferDecision)>>>,
    active_duplex_sessions: &Arc<
        Mutex<HashMap<Ipv4Addr, (mpsc::Sender<Vec<PathBuf>>, Arc<AtomicBool>)>>,
    >,
    stop: &Arc<AtomicBool>,
) -> Result<bool, String> {
    let mut stream = crate::net_transfer::duplex_session::connect_on_interface(target, None, Duration::from_secs(3))
        .map_err(|e| {
            format!("無法連線至 {target}：請確認對方已啟動 SuperCopy 並已放行防火牆 ({e})")
        })?;
    configure_tcp_stream(&stream, 6);

    let session_token = format!(
        "dpx-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
    );
    let hello = DuplexStreamHello {
        session_token,
        hostname: local_hostname(),
        pin: generate_pairing_pin(),
        duplex: true,
        transport_mode: "duplex".to_string(),
    };
    let body = hello.to_json().into_bytes();
    let hdr = PacketHeader::new(MsgType::DuplexStreamOpen, 0, body.len() as u64);
    hdr.write_to(&mut stream)?;
    stream
        .write_all(&body)
        .map_err(|e| format!("Failed sending DuplexStreamOpen: {e}"))?;
    let _ = stream.flush();

    let resp_hdr = match PacketHeader::read_from(&mut stream) {
        Ok(h) if h.msg_type == MsgType::DuplexStreamReady => h,
        _ => return Ok(false),
    };
    let resp_json = match read_bounded_control_payload(&mut stream, resp_hdr.payload_len) {
        Ok(j) => j,
        Err(_) => return Ok(false),
    };
    let peer_hello = match DuplexStreamHello::from_json(&resp_json) {
        Ok(h) if h.duplex => h,
        _ => return Ok(false),
    };
    let peer_name = if peer_hello.hostname.is_empty() {
        target.ip().to_string()
    } else {
        peer_hello.hostname
    };
    run_lan_duplex_session(
        stream,
        *target.ip(),
        peer_name,
        target.to_string(),
        Some(initial_paths),
        cfg,
        tx,
        notify_hwnd_raw,
        notify_msg,
        receive_dir,
        pending_decision,
        active_duplex_sessions,
        stop,
    );
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
fn run_lan_duplex_session(
    stream: TcpStream,
    peer_ip_v4: Ipv4Addr,
    peer_name: String,
    peer_addr: String,
    initial_paths: Option<Vec<PathBuf>>,
    cfg: &LanTransferConfig,
    tx: &mpsc::Sender<LanEvent>,
    notify_hwnd_raw: isize,
    notify_msg: u32,
    receive_dir: &Arc<Mutex<PathBuf>>,
    pending_decision: &Arc<Mutex<Option<(String, OfferDecision)>>>,
    active_duplex_sessions: &Arc<
        Mutex<HashMap<Ipv4Addr, (mpsc::Sender<Vec<PathBuf>>, Arc<AtomicBool>)>>,
    >,
    stop: &Arc<AtomicBool>,
) {
    let session_cancel = Arc::new(AtomicBool::new(false));
    let (batch_tx, batch_rx) = mpsc::channel::<Vec<PathBuf>>();
    if let Some(paths) = initial_paths {
        if !paths.is_empty() {
            let _ = batch_tx.send(paths);
        }
    }
    if let Ok(mut map) = active_duplex_sessions.lock() {
        if let Some((_, old_tok)) = map.insert(peer_ip_v4, (batch_tx, Arc::clone(&session_cancel))) {
            old_tok.store(true, Ordering::SeqCst);
        }
    }

    // Bridge service-level stop flag to session_cancel.
    let stop_watcher = Arc::clone(stop);
    let cancel_watcher = Arc::clone(&session_cancel);
    let watcher_done = Arc::new(AtomicBool::new(false));
    let watcher_done_bg = Arc::clone(&watcher_done);
    let _ = thread::Builder::new()
        .name("sc-lan-dpx-stop".into())
        .spawn(move || {
            while !watcher_done_bg.load(Ordering::Relaxed)
                && !cancel_watcher.load(Ordering::Relaxed)
            {
                if stop_watcher.load(Ordering::Relaxed) {
                    cancel_watcher.store(true, Ordering::SeqCst);
                    break;
                }
                thread::sleep(Duration::from_millis(80));
            }
        });

    send_ui_event(
        tx,
        notify_hwnd_raw,
        notify_msg,
        LanEvent::DuplexSessionConnected {
            peer_name: peer_name.clone(),
            peer_addr: peer_addr.clone(),
            transport_mode: "duplex".to_string(),
        },
    );

    let dest_root = receive_dir
        .lock()
        .map(|g| g.clone())
        .unwrap_or_else(|_| default_lan_receive_dir());
    let _ = fs::create_dir_all(&dest_root);

    let receive_confirm = cfg.receive_confirm.clone();
    let sha256_verify = cfg.sha256_verify;
    let resume_scpart = cfg.resume_scpart;
    let peer_ip_only = peer_addr
        .split(':')
        .next()
        .unwrap_or(&peer_addr)
        .to_string();
    let tx_confirm = tx.clone();
    let dec_confirm = Arc::clone(pending_decision);
    let recv_dir_confirm = Arc::clone(receive_dir);
    let cancel_confirm = Arc::clone(&session_cancel);

    let confirm_cb: Arc<dyn Fn(&ManifestOffer) -> DuplexOfferDecision + Send + Sync> =
        Arc::new(move |offer: &ManifestOffer| {
            let sender_ip = if offer.sender_ip.is_empty() {
                peer_ip_only.clone()
            } else {
                offer.sender_ip.clone()
            };
            let trusted_list = load_trusted_peers();
            let is_trusted = trusted_list
                .iter()
                .any(|p| p.eq_ignore_ascii_case(&sender_ip));
            let should_ask = match receive_confirm.as_str() {
                "auto" => false,
                "trusted" => !is_trusted,
                _ => true,
            };
            if !should_ask {
                return DuplexOfferDecision::Accept;
            }
            send_ui_event(
                &tx_confirm,
                notify_hwnd_raw,
                notify_msg,
                LanEvent::IncomingOffer {
                    session_token: offer.session_token.clone(),
                    sender_hostname: offer.sender_hostname.clone(),
                    sender_ip: sender_ip.clone(),
                    file_count: offer.files.len(),
                    total_bytes: offer.total_bytes,
                    pin: offer.pin.clone(),
                    files: offer.files.clone(),
                    receive_dir: recv_dir_confirm
                        .lock()
                        .map(|g| g.clone())
                        .unwrap_or_else(|_| default_lan_receive_dir()),
                    expires_in_secs: 60,
                    payload_is_dir: offer.payload_is_dir,
                },
            );
            let wait_start = Instant::now();
            while wait_start.elapsed() < Duration::from_secs(60)
                && !cancel_confirm.load(Ordering::Relaxed)
            {
                if let Ok(mut guard) = dec_confirm.lock() {
                    if let Some((ref tok, decision)) = *guard {
                        if tok == &offer.session_token {
                            let dec = decision;
                            *guard = None;
                            return match dec {
                                OfferDecision::Accept => DuplexOfferDecision::Accept,
                                OfferDecision::AcceptAndTrust => {
                                    save_trusted_peer(&sender_ip);
                                    DuplexOfferDecision::Accept
                                }
                                OfferDecision::Decline => {
                                    DuplexOfferDecision::Decline("對方已拒絕此傳送請求".to_string())
                                }
                            };
                        }
                    }
                }
                thread::sleep(Duration::from_millis(80));
            }
            DuplexOfferDecision::Decline("等待確認逾時".to_string())
        });

    let tx_ev = tx.clone();
    let event_cb: Arc<dyn Fn(DuplexEvent) + Send + Sync> = Arc::new(move |ev: DuplexEvent| match ev {
        DuplexEvent::DuplexProgress(snapshot) => {
            send_ui_event(&tx_ev, notify_hwnd_raw, notify_msg, LanEvent::DuplexProgress(snapshot));
        }
        DuplexEvent::BatchStarted {
            title,
            total_bytes,
            resumed_bytes,
            ..
        } => {
            send_ui_event(
                &tx_ev,
                notify_hwnd_raw,
                notify_msg,
                LanEvent::TransferStarted {
                    title,
                    total_bytes,
                    resumed_bytes,
                },
            );
        }
        DuplexEvent::Progress {
            current_file,
            bytes_transferred,
            total_bytes,
            bytes_per_sec,
            eta_seconds,
            ..
        } => {
            send_ui_event(
                &tx_ev,
                notify_hwnd_raw,
                notify_msg,
                LanEvent::TransferProgress {
                    bytes_transferred,
                    total_bytes,
                    bytes_per_sec: bytes_per_sec as f64,
                    eta_seconds,
                    current_file,
                },
            );
        }
        DuplexEvent::BatchDone {
            sending, bytes, first_item, files, elapsed_ms, all_verified,
        } => {
            let tid = next_transfer_id();
            let dir = if sending {
                TransferDirection::Send
            } else {
                TransferDirection::Receive
            };
            send_ui_event(
                &tx_ev,
                notify_hwnd_raw,
                notify_msg,
                LanEvent::TransferCompleted {
                    transfer_id: tid,
                    direction: dir,
                    summary: TransferSummary {
                        success: true,
                        files_total: files,
                        files_ok: files,
                        files_failed: 0,
                        bytes,
                        duration_ms: elapsed_ms,
                        avg_bps: bytes as f64 * 1000.0 / elapsed_ms.max(1) as f64,
                        sha256_verified: all_verified,
                    },
                },
            );
            send_ui_event(
                &tx_ev,
                notify_hwnd_raw,
                notify_msg,
                LanEvent::TransferFinished {
                    transfer_id: tid,
                    success: true,
                    sha256_verified: all_verified,
                    message: if first_item.is_empty() {
                        format!("{} B", bytes)
                    } else {
                        first_item
                    },
                },
            );
        }
        DuplexEvent::BatchFailed { detail, .. } => {
            let tid = next_transfer_id();
            send_ui_event(
                &tx_ev,
                notify_hwnd_raw,
                notify_msg,
                LanEvent::TransferFinished {
                    transfer_id: tid,
                    success: false,
                    sha256_verified: false,
                    message: detail,
                },
            );
        }
        DuplexEvent::FileDone { sending, name, .. } => {
            if !sending && !name.is_empty() {
                send_ui_event(
                    &tx_ev,
                    notify_hwnd_raw,
                    notify_msg,
                    LanEvent::FileReceived {
                        relative_path: name,
                    },
                );
            }
        }
        DuplexEvent::PeerStagedFiles { files } => {
            send_ui_event(
                &tx_ev,
                notify_hwnd_raw,
                notify_msg,
                LanEvent::PeerStagedFiles { files },
            );
        }
        DuplexEvent::ClipboardReceived { .. }
        | DuplexEvent::ClipboardSent { .. }
        | DuplexEvent::Disconnected { .. } => {}
    });

    let res = run_duplex_session(
        stream,
        DuplexTransport::Plain,
        local_hostname(),
        peer_name,
        dest_root,
        sha256_verify,
        resume_scpart,
        batch_rx,
        None,
        Arc::clone(&session_cancel),
        None,
        None,
        confirm_cb,
        event_cb,
    );

    watcher_done.store(true, Ordering::SeqCst);
    if let Ok(mut map) = active_duplex_sessions.lock() {
        let is_ours = map
            .get(&peer_ip_v4)
            .map(|(_, tok)| Arc::ptr_eq(tok, &session_cancel))
            .unwrap_or(false);
        if is_ours {
            map.remove(&peer_ip_v4);
        }
    }
    let reason = match res {
        Ok(()) => "Disconnected".to_string(),
        Err(e) => e,
    };
    send_ui_event(
        tx,
        notify_hwnd_raw,
        notify_msg,
        LanEvent::DuplexSessionDisconnected { reason },
    );
}

fn receive_worker_loop(
    stream: &mut TcpStream,
    session: &Arc<ActiveIncomingSession>,
    cfg: &LanTransferConfig,
    tx: &mpsc::Sender<LanEvent>,
    notify_hwnd_raw: isize,
    notify_msg: u32,
    stop: &AtomicBool,
) {
    let mut current_writer: Option<BufWriter<File>> = None;
    let mut current_hasher: Option<CngSha256> = None;
    let mut current_scpart: Option<PathBuf> = None;
    let mut current_final: Option<PathBuf> = None;
    let mut current_entry: Option<ManifestFileEntry> = None;
    let mut current_start_offset: u64 = 0;
    let mut current_file_bytes: u64 = 0;
    let mut last_progress_emit = Instant::now() - Duration::from_secs(1);

    while !stop.load(Ordering::Relaxed) {
        let Ok(hdr) = PacketHeader::read_from(stream) else {
            break;
        };
        match hdr.msg_type {
            MsgType::FileSeekStart => {
                if hdr.payload_len != 8 {
                    break;
                }
                let mut off_buf = [0u8; 8];
                if stream.read_exact(&mut off_buf).is_err() {
                    break;
                }
                let start_offset = u64::from_le_bytes(off_buf);
                let Some(entry) = session.files_by_id.get(&hdr.file_id).cloned() else {
                    break;
                };
                if start_offset > entry.size {
                    break;
                }
                let Ok(final_path) =
                    crate::net_transfer::protocol::resolve_safe_destination_path(
                        &session.dest_dir,
                        &entry.relative_path,
                    )
                else {
                    break;
                };
                if let Some(parent) = final_path.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                let scpart_path = PathBuf::from(format!("{}.scpart", final_path.display()));
                if start_offset > 0 {
                    let existing_len = fs::metadata(&scpart_path).map(|m| m.len()).unwrap_or(0);
                    if start_offset > existing_len {
                        break;
                    }
                }

                let Ok(mut hasher) = CngSha256::new() else {
                    break;
                };
                let file_res = if start_offset > 0 && scpart_path.exists() {
                    if let Ok(mut existing_f) = open_shared_read(&scpart_path) {
                        let mut hbuf = [0u8; STREAM_CHUNK_SIZE];
                        let mut rem = start_offset;
                        while rem > 0 {
                            let n = (rem.min(STREAM_CHUNK_SIZE as u64)) as usize;
                            if existing_f.read_exact(&mut hbuf[..n]).is_err() {
                                break;
                            }
                            let _ = hasher.update(&hbuf[..n]);
                            rem -= n as u64;
                        }
                    }
                    OpenOptions::new().write(true).open(&scpart_path).and_then(|mut f| {
                        f.seek(SeekFrom::Start(start_offset))?;
                        Ok(f)
                    })
                } else {
                    File::create(&scpart_path).map(|f| {
                        if cfg.preallocate_file && entry.size > 0 {
                            let _ = f.set_len(entry.size);
                        }
                        f
                    })
                };

                let Ok(file) = file_res else {
                    break;
                };
                let _ = session.resume_by_id.get(&hdr.file_id);
                current_writer = Some(BufWriter::with_capacity(STREAM_CHUNK_SIZE, file));
                current_hasher = Some(hasher);
                current_scpart = Some(scpart_path);
                current_final = Some(final_path);
                current_entry = Some(entry);
                current_start_offset = start_offset;
                current_file_bytes = start_offset;
            }
            MsgType::UdpStreamOffer => {
                let (Some(writer), Some(hasher)) =
                    (current_writer.as_mut(), current_hasher.as_mut())
                else {
                    break;
                };
                let Ok(udp_sock) = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)) else {
                    let ack_hdr = PacketHeader::new(MsgType::UdpStreamPortAck, hdr.file_id, 2);
                    let _ = ack_hdr.write_to(stream);
                    let _ = stream.write_all(&0u16.to_le_bytes());
                    continue;
                };
                let udp_port = udp_sock.local_addr().map(|a| a.port()).unwrap_or(0);
                let ack_hdr = PacketHeader::new(MsgType::UdpStreamPortAck, hdr.file_id, 2);
                if ack_hdr.write_to(stream).is_err()
                    || stream.write_all(&udp_port.to_le_bytes()).is_err()
                    || stream.flush().is_err()
                {
                    break;
                }
                let fname = current_entry
                    .as_ref()
                    .map(|e| format!("{} [RUDP]", e.relative_path))
                    .unwrap_or_default();
                let rudp_res = receive_writer_over_rudp(
                    &udp_sock,
                    hdr.file_id,
                    writer,
                    Some(hasher),
                    cfg,
                    stop,
                    None,
                    |chunk_len| {
                        let done =
                            session.bytes_done.fetch_add(chunk_len, Ordering::Relaxed) + chunk_len;
                        let elapsed = session.started_at.elapsed().as_secs_f64().max(0.05);
                        let bps = (done as f64) / elapsed;
                        let rem_bytes = session.offer.total_bytes.saturating_sub(done);
                        let eta = if bps > 1.0 {
                            (rem_bytes as f64 / bps) as u64
                        } else {
                            0
                        };
                        send_ui_event(
                            tx,
                            notify_hwnd_raw,
                            notify_msg,
                            LanEvent::TransferProgress {
                                bytes_transferred: done,
                                total_bytes: session.offer.total_bytes,
                                bytes_per_sec: bps,
                                eta_seconds: eta,
                                current_file: fname.clone(),
                            },
                        );
                    },
                );
                // If RUDP failed/timed out (e.g., UDP blocked by firewall), rewind writer & reset
                // SHA-256 hasher to `current_start_offset` so the sender's TCP fallback aligns 100%!
                if rudp_res.is_err() {
                    if let Some(ref mut w) = current_writer {
                        let _ = w.flush();
                        let _ = w.get_mut().seek(SeekFrom::Start(current_start_offset));
                        let _ = w.get_mut().set_len(current_start_offset);
                    }
                    if let Ok(mut fresh_hasher) = CngSha256::new() {
                        if current_start_offset > 0 {
                            if let Some(ref sc) = current_scpart {
                                if let Ok(mut f) = open_shared_read(sc) {
                                    let mut hbuf = [0u8; STREAM_CHUNK_SIZE];
                                    let mut rem = current_start_offset;
                                    while rem > 0 {
                                        let n = (rem.min(STREAM_CHUNK_SIZE as u64)) as usize;
                                        if f.read_exact(&mut hbuf[..n]).is_err() {
                                            break;
                                        }
                                        let _ = fresh_hasher.update(&hbuf[..n]);
                                        rem -= n as u64;
                                    }
                                }
                            }
                        }
                        current_hasher = Some(fresh_hasher);
                    }
                }
            }
            MsgType::FileDataChunk => {
                let (Some(writer), Some(hasher)) =
                    (current_writer.as_mut(), current_hasher.as_mut())
                else {
                    break;
                };
                let Ok(written) =
                    stream_payload_to_writer(stream, writer, hdr.payload_len, Some(hasher))
                else {
                    break;
                };
                let done = session.bytes_done.fetch_add(written, Ordering::Relaxed) + written;
                current_file_bytes = current_file_bytes.saturating_add(written);
                let elapsed = session.started_at.elapsed().as_secs_f64().max(0.05);
                let bps = (done as f64) / elapsed;
                let rem_bytes = session.offer.total_bytes.saturating_sub(done);
                let eta = if bps > 1.0 {
                    (rem_bytes as f64 / bps) as u64
                } else {
                    0
                };
                let fname = current_entry
                    .as_ref()
                    .map(|e| e.relative_path.clone())
                    .unwrap_or_default();
                let file_id = current_entry.as_ref().map(|e| e.file_id).unwrap_or(0);
                let file_size = current_entry.as_ref().map(|e| e.size).unwrap_or(0);
                if last_progress_emit.elapsed() >= Duration::from_millis(80) {
                    last_progress_emit = Instant::now();
                    send_ui_event(
                        tx,
                        notify_hwnd_raw,
                        notify_msg,
                        LanEvent::FileProgress {
                            transfer_id: session.transfer_id,
                            direction: TransferDirection::Receive,
                            file_id,
                            file_name: fname.clone(),
                            file_bytes: current_file_bytes,
                            file_size,
                            files_completed: session.files_verified.load(Ordering::Relaxed) as u32,
                            files_failed: 0,
                            bytes_per_sec: bps,
                        },
                    );
                    send_ui_event(
                        tx,
                        notify_hwnd_raw,
                        notify_msg,
                        LanEvent::TransferProgress {
                            bytes_transferred: done,
                            total_bytes: session.offer.total_bytes,
                            bytes_per_sec: bps,
                            eta_seconds: eta,
                            current_file: fname,
                        },
                    );
                }
            }
            MsgType::FileVerifyEnd => {
                if hdr.payload_len != 32 {
                    break;
                }
                let mut expected_sha = [0u8; 32];
                if stream.read_exact(&mut expected_sha).is_err() {
                    break;
                }
                if let Some(mut w) = current_writer.take() {
                    let _ = w.flush();
                }
                let local_sha = current_hasher
                    .take()
                    .and_then(|h| h.finalize().ok())
                    .unwrap_or([0u8; 32]);
                let mut ok = !cfg.sha256_verify || local_sha == expected_sha;
                if ok {
                    if let (Some(scpart), Some(final_p), Some(entry)) = (
                        current_scpart.take(),
                        current_final.take(),
                        current_entry.take(),
                    ) {
                        if finalize_scpart_file_with_backoff(
                            &scpart,
                            &final_p,
                            entry.last_write_time_100ns,
                        )
                        .is_err()
                        {
                            ok = false;
                        }
                    }
                }
                let ack_hdr = PacketHeader::new(MsgType::FileVerifyAck, hdr.file_id, 1);
                let _ = ack_hdr.write_to(stream);
                let _ = stream.write_all(&[u8::from(ok)]);
                let _ = stream.flush();

                if ok {
                    let verified_count =
                        session.files_verified.fetch_add(1, Ordering::Relaxed) + 1;
                    if verified_count as usize >= session.offer.files.len()
                        && session
                            .finished
                            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                            .is_ok()
                    {
                        let completed_bytes = session.bytes_done.load(Ordering::Relaxed);
                        let elapsed = session.started_at.elapsed();
                        let files_total = session.offer.files.len() as u64;
                        send_ui_event(
                            tx,
                            notify_hwnd_raw,
                            notify_msg,
                            LanEvent::TransferCompleted {
                                transfer_id: session.transfer_id,
                                direction: TransferDirection::Receive,
                                summary: TransferSummary {
                                    success: true,
                                    files_total,
                                    files_ok: files_total,
                                    files_failed: 0,
                                    bytes: completed_bytes,
                                    duration_ms: elapsed.as_millis() as u64,
                                    avg_bps: completed_bytes as f64
                                        / elapsed.as_secs_f64().max(0.05),
                                    sha256_verified: cfg.sha256_verify,
                                },
                            },
                        );
                        send_ui_event(
                            tx,
                            notify_hwnd_raw,
                            notify_msg,
                            LanEvent::TransferFinished {
                                transfer_id: session.transfer_id,
                                success: true,
                                sha256_verified: cfg.sha256_verify,
                                message: format!(
                                    "已完成接收 {} 個檔案 · CNG SHA-256 驗證通過",
                                    session.offer.files.len()
                                ),
                            },
                        );
                    }
                }
            }
            _ => break,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_outgoing_transfer(
    target: SocketAddrV4,
    local_ip: Ipv4Addr,
    paths: &[PathBuf],
    cfg: &LanTransferConfig,
    tx: &mpsc::Sender<LanEvent>,
    notify_hwnd_raw: isize,
    notify_msg: u32,
    stop: &Arc<AtomicBool>,
    transfer_id: u64,
) -> Result<(), String> {
    let (files_with_paths, total_bytes) = collect_manifest_files(paths)?;
    if files_with_paths.is_empty() {
        return Err("請先選擇要傳送的檔案或資料夾".to_string());
    }
    let files_len = files_with_paths.len() as u64;

    let session_token = format!(
        "sess-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
    );
    let pin = generate_pairing_pin();
    let manifest_entries: Vec<ManifestFileEntry> =
        files_with_paths.iter().map(|(e, _)| e.clone()).collect();
    let offer = ManifestOffer {
        session_token: session_token.clone(),
        sender_hostname: local_hostname(),
        sender_ip: local_ip.to_string(),
        pin: pin.clone(),
        total_bytes,
        files: manifest_entries,
        payload_is_dir: paths.iter().any(|path| path.is_dir()),
        transport_mode: cfg.transport_mode.clone(),
    };

    // Fast 3-second pre-connection check so unreachable/firewalled peers fail cleanly right away
    let mut ctrl_stream = TcpStream::connect_timeout(
        &SocketAddr::V4(target),
        Duration::from_secs(3),
    )
    .map_err(|e| {
        format!(
            "無法連線至 {target}：請確認對方已啟動 SuperCopy 並已放行防火牆 ({e})"
        )
    })?;
    configure_tcp_stream(&ctrl_stream, 65);

    let offer_bytes = offer.to_json().into_bytes();
    let offer_hdr = PacketHeader::new(MsgType::ManifestOffer, 0, offer_bytes.len() as u64);
    offer_hdr.write_to(&mut ctrl_stream)?;
    ctrl_stream
        .write_all(&offer_bytes)
        .map_err(|e| format!("傳送 Manifest 失敗: {e}"))?;
    let _ = ctrl_stream.flush();

    let target_s = target.to_string();
    send_ui_event(
        tx,
        notify_hwnd_raw,
        notify_msg,
        LanEvent::TransferStarted {
            title: crate::ui::i18n::fill_template(
                crate::ui::i18n::tf("lan.status.waiting_pin"),
                &[&pin, &target_s],
            ),
            total_bytes,
            resumed_bytes: 0,
        },
    );

    let resp_hdr = PacketHeader::read_from(&mut ctrl_stream)?;
    if resp_hdr.msg_type == MsgType::ManifestReject {
        return Err("Peer rejected this transfer".to_string());
    }
    if resp_hdr.msg_type != MsgType::ManifestAccept {
        return Err("Unexpected protocol response from peer".to_string());
    }
    let accept_json = read_bounded_control_payload(&mut ctrl_stream, resp_hdr.payload_len)?;
    let accept = ManifestAccept::from_json(&accept_json)?;

    let mut resume_map = HashMap::new();
    let mut resumed_bytes = 0u64;
    if cfg.resume_scpart {
        for r in accept.resume_offsets {
            resume_map.insert(r.file_id, r.offset);
            resumed_bytes += r.offset;
        }
    }

    // Peer accepted (manually or via Trusted auto-accept): report actual transport mode & replace banner.
    let initial_mode = if cfg.is_hybrid() {
        "hybrid"
    } else if cfg.transport_mode.eq_ignore_ascii_case("udp") {
        "udp"
    } else {
        "tcp"
    };
    send_ui_event(
        tx,
        notify_hwnd_raw,
        notify_msg,
        LanEvent::SessionModeActive {
            mode: initial_mode.to_string(),
        },
    );
    send_ui_event(
        tx,
        notify_hwnd_raw,
        notify_msg,
        LanEvent::TransferStarted {
            title: crate::ui::i18n::fill_template(
                crate::ui::i18n::tf("lan.status.sending_to"),
                &[&target_s],
            ),
            total_bytes,
            resumed_bytes,
        },
    );

    send_ui_event(
        tx,
        notify_hwnd_raw,
        notify_msg,
        LanEvent::TransferPlan {
            transfer_id,
            direction: TransferDirection::Send,
            files: offer
                .files
                .iter()
                .map(|file| TransferFileInfo {
                    file_id: file.file_id,
                    relative_path: file.relative_path.clone(),
                    size: file.size,
                })
                .collect(),
            total_bytes,
        },
    );

    let max_streams = crate::net_transfer::udp_transport::MAX_PARALLEL_STREAMS;
    let desired_workers = (cfg.parallel_streams.clamp(1, max_streams) as usize)
        .min((accept.worker_streams as u32).clamp(1, max_streams) as usize);
    let worker_count = desired_workers.min(files_with_paths.len().max(1));
    let queue = Arc::new(Mutex::new(files_with_paths));
    let resume_arc = Arc::new(resume_map);
    let bytes_sent = Arc::new(AtomicU64::new(resumed_bytes));
    let started_at = Instant::now();
    let first_err: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

    let mut handles = Vec::with_capacity(worker_count);
    for worker_idx in 0..worker_count {
        let q = Arc::clone(&queue);
        let rmap = Arc::clone(&resume_arc);
        let bsent = Arc::clone(&bytes_sent);
        let err_slot = Arc::clone(&first_err);
        let tok = session_token.clone();
        let tx_w = tx.clone();
        let stop_w = Arc::clone(stop);
        let cfg_w = cfg.clone();

        handles.push(thread::spawn(move || {
            let mut stream_opt: Option<TcpStream> = None;
            let mut lane_prefers_udp = cfg_w.prefers_udp_for_worker(worker_idx);
            loop {
                if stop_w.load(Ordering::Relaxed) {
                    break;
                }
                let next_item = q.lock().ok().and_then(|mut g| g.pop());
                let Some((entry, full_path)) = next_item else {
                    break;
                };
                let start_offset = rmap.get(&entry.file_id).copied().unwrap_or(0);

                let mut sent_ok = false;
                let mut last_reason = String::new();
                for attempt in 0..3 {
                    if attempt > 0 {
                        stream_opt = None;
                        thread::sleep(Duration::from_millis(250 * (1 << attempt)));
                    }
                    if stream_opt.is_none() {
                        match TcpStream::connect_timeout(
                            &SocketAddr::V4(target),
                            Duration::from_secs(6),
                        ) {
                            Ok(mut s) => {
                                configure_tcp_stream(&s, 30);
                                let tok_bytes = tok.as_bytes();
                                let h = PacketHeader::new(
                                    MsgType::HelloHandshake,
                                    0,
                                    tok_bytes.len() as u64,
                                );
                                if h.write_to(&mut s).is_ok() && s.write_all(tok_bytes).is_ok() {
                                    stream_opt = Some(s);
                                }
                            }
                            Err(e) => {
                                last_reason = format!("連線失敗: {e}");
                                continue;
                            }
                        }
                    }
                    let Some(stream) = stream_opt.as_mut() else {
                        continue;
                    };
                    match send_single_file_over_stream(
                        stream,
                        target.ip(),
                        &entry,
                        &full_path,
                        start_offset,
                        total_bytes,
                        transfer_id,
                        &cfg_w,
                        &mut lane_prefers_udp,
                        &bsent,
                        started_at,
                        &tx_w,
                        notify_hwnd_raw,
                        notify_msg,
                        &stop_w,
                    ) {
                        Ok(()) => {
                            sent_ok = true;
                            break;
                        }
                        Err(reason) => {
                            last_reason = reason;
                        }
                    }
                }

                if !sent_ok {
                    if let Ok(mut e) = err_slot.lock() {
                        if e.is_none() {
                            *e = Some(if last_reason.is_empty() {
                                format!("傳送檔案失敗: {}", entry.relative_path)
                            } else {
                                format!("傳送檔案失敗 ({}): {}", entry.relative_path, last_reason)
                            });
                        }
                    }
                    break;
                }
            }
        }));
    }

    for h in handles {
        let _ = h.join();
    }

    if let Some(err) = first_err.lock().ok().and_then(|mut g| g.take()) {
        return Err(err);
    }

    // Completion ACK: the receiver writes this only after every file was written and renamed.
    // Without it the sender must not claim a successful completion.
    let _ = ctrl_stream.set_read_timeout(Some(Duration::from_secs(10)));
    let ack_hdr = PacketHeader::read_from(&mut ctrl_stream)
        .map_err(|e| format!("等待完成確認失敗: {e}"))?;
    if ack_hdr.msg_type != MsgType::TransferCompleteAck {
        return Err("對端未回傳完成確認".to_string());
    }

    let mode_tag = if cfg.prefers_udp() { "RUDP 極速" } else { "TCP 多通道" };
    let completed_bytes = bytes_sent.load(Ordering::Relaxed);
    let elapsed_ms = started_at.elapsed().as_millis() as u64;
    let avg_bps = completed_bytes as f64 / started_at.elapsed().as_secs_f64().max(0.05);
    send_ui_event(
        tx,
        notify_hwnd_raw,
        notify_msg,
        LanEvent::TransferCompleted {
            transfer_id,
            direction: TransferDirection::Send,
            summary: TransferSummary {
                success: true,
                files_total: files_len,
                files_ok: files_len,
                files_failed: 0,
                bytes: completed_bytes,
                duration_ms: elapsed_ms,
                avg_bps,
                sha256_verified: cfg.sha256_verify,
            },
        },
    );
    send_ui_event(
        tx,
        notify_hwnd_raw,
        notify_msg,
        LanEvent::TransferFinished {
            transfer_id,
            success: true,
            sha256_verified: cfg.sha256_verify,
            message: format!("已完成傳送 ({mode_tag}) · 對端 CNG SHA-256 驗證通過 ({target})"),
        },
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn send_single_file_over_stream(
    stream: &mut TcpStream,
    peer_ip: &Ipv4Addr,
    entry: &ManifestFileEntry,
    full_path: &Path,
    start_offset: u64,
    total_bytes: u64,
    transfer_id: u64,
    cfg: &LanTransferConfig,
    lane_prefers_udp: &mut bool,
    bytes_sent: &AtomicU64,
    started_at: Instant,
    tx: &mpsc::Sender<LanEvent>,
    notify_hwnd_raw: isize,
    notify_msg: u32,
    stop: &AtomicBool,
) -> Result<(), String> {
    let mut file = crate::net_transfer::mmap_cache::OutgoingFileReader::open(full_path, entry.size)?;
    let mut hasher = CngSha256::new()?;
    let mut buf = [0u8; STREAM_CHUNK_SIZE];

    if start_offset > 0 {
        let mut rem = start_offset;
        while rem > 0 {
            let n = (rem.min(STREAM_CHUNK_SIZE as u64)) as usize;
            file.read_exact(&mut buf[..n])
                .map_err(|e| format!("讀取續傳前綴失敗: {e}"))?;
            hasher.update(&buf[..n])?;
            rem -= n as u64;
        }
    }

    let seek_hdr = PacketHeader::new(MsgType::FileSeekStart, entry.file_id, 8);
    seek_hdr.write_to(stream)?;
    stream
        .write_all(&start_offset.to_le_bytes())
        .map_err(|e| format!("寫入 FileSeekStart 失敗: {e}"))?;

    let mut remaining = entry.size.saturating_sub(start_offset);

    // Attempt RUDP high-speed transport if this worker lane prefers UDP and remaining > 0
    let mut sent_via_udp = false;
    if *lane_prefers_udp && remaining > 0 {
        let udp_offer = PacketHeader::new(MsgType::UdpStreamOffer, entry.file_id, 0);
        if udp_offer.write_to(stream).is_ok() && stream.flush().is_ok() {
            if let Ok(port_hdr) = PacketHeader::read_from(stream) {
                if port_hdr.msg_type == MsgType::UdpStreamPortAck && port_hdr.payload_len == 2 {
                    let mut port_buf = [0u8; 2];
                    if stream.read_exact(&mut port_buf).is_ok() {
                        let udp_port = u16::from_le_bytes(port_buf);
                        if udp_port > 0 {
                            if let Ok(udp_sock) =
                                UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0))
                            {
                                let udp_target =
                                    SocketAddr::V4(SocketAddrV4::new(*peer_ip, udp_port));
                                if probe_udp_reachability(&udp_sock, udp_target, entry.file_id, 45)
                                {
                                    let fname = format!("{} [RUDP]", entry.relative_path);
                                    let mut last_rudp_emit = Instant::now() - Duration::from_millis(100);
                                    let mut rudp_bytes_added = 0u64;
                                    if send_reader_over_rudp(
                                        &udp_sock,
                                        udp_target,
                                        entry.file_id,
                                        &mut file,
                                        remaining,
                                        &mut hasher,
                                        cfg,
                                        stop,
                                        |chunk_len| {
                                            rudp_bytes_added += chunk_len;
                                            let done = bytes_sent
                                                .fetch_add(chunk_len, Ordering::Relaxed)
                                                + chunk_len;
                                            if last_rudp_emit.elapsed() < Duration::from_millis(80) {
                                                return;
                                            }
                                            last_rudp_emit = Instant::now();
                                            let elapsed =
                                                started_at.elapsed().as_secs_f64().max(0.05);
                                            let bps = (done as f64) / elapsed;
                                            let rem_total = total_bytes.saturating_sub(done);
                                            let eta = if bps > 1.0 {
                                                (rem_total as f64 / bps) as u64
                                            } else {
                                                0
                                            };
                                            send_ui_event(
                                                tx,
                                                notify_hwnd_raw,
                                                notify_msg,
                                                LanEvent::TransferProgress {
                                                    bytes_transferred: done,
                                                    total_bytes,
                                                    bytes_per_sec: bps,
                                                    eta_seconds: eta,
                                                    current_file: fname.clone(),
                                                },
                                            );
                                        },
                                    )
                                    .is_ok()
                                    {
                                        sent_via_udp = true;
                                        remaining = 0;
                                    } else {
                                        // RUDP aborted mid-file: rewind reader, rebuild SHA-256 over
                                        // 0..start_offset, and roll back progress so TCP fallback
                                        // streams the exact bytes from start_offset cleanly.
                                        if rudp_bytes_added > 0 {
                                            bytes_sent.fetch_sub(rudp_bytes_added, Ordering::Relaxed);
                                        }
                                        file = crate::net_transfer::mmap_cache::OutgoingFileReader::open(
                                            full_path,
                                            entry.size,
                                        )?;
                                        hasher = CngSha256::new()?;
                                        if start_offset > 0 {
                                            let mut rem = start_offset;
                                            while rem > 0 {
                                                let n = (rem.min(STREAM_CHUNK_SIZE as u64)) as usize;
                                                file.read_exact(&mut buf[..n])
                                                    .map_err(|e| format!("讀取續傳前綴失敗: {e}"))?;
                                                hasher.update(&buf[..n])?;
                                                rem -= n as u64;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        if !sent_via_udp && !cfg.is_hybrid() && !cfg.udp_fallback_tcp && cfg.transport_mode == "udp"
        {
            return Err("UDP (RUDP) 通道無法連通，且已停用自動降級回 TCP".to_string());
        }
        if !sent_via_udp {
            // In Hybrid mode, if a UDP lane is blocked by firewall, seamlessly promote this lane
            // to TCP for subsequent work-stealing items so all N connections stay at full speed.
            if cfg.is_hybrid() {
                *lane_prefers_udp = false;
            } else {
                send_ui_event(
                    tx,
                    notify_hwnd_raw,
                    notify_msg,
                    LanEvent::SessionModeActive {
                        mode: "tcp".to_string(),
                    },
                );
            }
        }
    }

    let mut last_progress_emit = Instant::now() - Duration::from_secs(1);
    while remaining > 0 {
        let to_read = (remaining.min(STREAM_CHUNK_SIZE as u64)) as usize;
        file.read_exact(&mut buf[..to_read])
            .map_err(|e| format!("讀取檔案失敗: {e}"))?;
        hasher.update(&buf[..to_read])?;

        let chunk_hdr =
            PacketHeader::new(MsgType::FileDataChunk, entry.file_id, to_read as u64);
        chunk_hdr.write_to(stream)?;
        stream
            .write_all(&buf[..to_read])
            .map_err(|e| format!("傳送資料區塊失敗: {e}"))?;

        remaining -= to_read as u64;
        let done = bytes_sent.fetch_add(to_read as u64, Ordering::Relaxed) + to_read as u64;
        if last_progress_emit.elapsed() >= Duration::from_millis(80) {
            last_progress_emit = Instant::now();
            let file_done = entry.size.saturating_sub(remaining);
            let elapsed = started_at.elapsed().as_secs_f64().max(0.05);
            let bps = (done as f64) / elapsed;
            let rem_total = total_bytes.saturating_sub(done);
            let eta = if bps > 1.0 {
                (rem_total as f64 / bps) as u64
            } else {
                0
            };
            send_ui_event(
                tx,
                notify_hwnd_raw,
                notify_msg,
                LanEvent::FileProgress {
                    transfer_id,
                    direction: TransferDirection::Send,
                    file_id: entry.file_id,
                    file_name: entry.relative_path.clone(),
                    file_bytes: file_done,
                    file_size: entry.size,
                    files_completed: 0,
                    files_failed: 0,
                    bytes_per_sec: bps,
                },
            );
            send_ui_event(
                tx,
                notify_hwnd_raw,
                notify_msg,
                LanEvent::TransferProgress {
                    bytes_transferred: done,
                    total_bytes,
                    bytes_per_sec: bps,
                    eta_seconds: eta,
                    current_file: entry.relative_path.clone(),
                },
            );
        }
    }

    let digest = hasher.finalize()?;
    let end_hdr = PacketHeader::new(MsgType::FileVerifyEnd, entry.file_id, 32);
    end_hdr.write_to(stream)?;
    stream
        .write_all(&digest)
        .map_err(|e| format!("傳送 SHA-256 摘要失敗: {e}"))?;
    let _ = stream.flush();

    let ack_hdr = PacketHeader::read_from(stream)?;
    if ack_hdr.msg_type != MsgType::FileVerifyAck || ack_hdr.payload_len != 1 {
        return Err("未收到對端 SHA-256 驗證回應".to_string());
    }
    let mut ack_byte = [0u8; 1];
    stream
        .read_exact(&mut ack_byte)
        .map_err(|e| format!("讀取驗證結果失敗: {e}"))?;
    if ack_byte[0] != 1 {
        return Err("對端回報 SHA-256 雜湊驗證不符".to_string());
    }
    Ok(())
}
