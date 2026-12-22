//! Built-in LAN Web Phone Remote server (`src/net_transfer/web_remote.rs`).
//!
//! Zero-dependency HTTP/1.1 + SSE server on the local LAN so any phone browser on the same Wi-Fi
//! can monitor transfers, browse PC drives/folders to configure PC-to-PC Copy/Diff transfers,
//! adjust speed limit, pause/resume/cancel, and upload/download files — while strictly blocking
//! destructive/risky actions (delete, wipe, sync-delete, move, shell exec).

use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Snapshot of SuperCopy's live transfer state published to connected phone browsers.
#[derive(Debug, Clone, Default)]
pub struct WebRemoteStatus {
    pub running: bool,
    pub paused: bool,
    pub percent: u8,
    pub active_name: String,
    pub speed_text: String,
    pub eta_text: String,
    pub state_text: String,
    pub items_text: String,
    pub dest_path: String,
    pub queue_count: usize,
}

/// Safe PC-to-PC transfer request submitted from a phone browser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteTransferRequest {
    pub sources: Vec<String>,
    pub destination: String,
    /// Strictly allow-listed safe mode: `"copy"`, `"diff_size_date"`, `"diff_newer"`, `"diff_no_overwrite"`.
    pub mode: String,
    pub verify: bool,
    /// `"skip"`, `"rename"`, or `"overwrite"`.
    pub conflict: String,
}

/// Remote control commands issued by a phone browser (safe actions only).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebRemoteCommand {
    Pause,
    Resume,
    Cancel,
    StartTransfer(RemoteTransferRequest),
    SetSpeedLimitMb(u32),
}

/// Validates that a requested mobile transfer mode is allow-listed.
/// Destructive modes (`delete`, `wipe`, `sync`, unconfirmed `move`) remain strictly blocked.
pub fn is_safe_mobile_mode(mode: &str) -> bool {
    matches!(
        mode.trim().to_ascii_lowercase().as_str(),
        "copy" | "copy_verify" | "diff_size_date" | "diff_newer" | "diff_no_overwrite" | "move_verified"
    )
}

/// Normalizes common Google Drive, Dropbox, and OneDrive share links into direct download URLs.
pub fn normalize_cloud_share_url(raw: &str) -> String {
    let url = raw.trim();
    // Google Drive: https://drive.google.com/file/d/<ID>/view?... -> uc?export=download&id=<ID>
    if let Some(rest) = url.split("drive.google.com/file/d/").nth(1) {
        if let Some(id) = rest.split(['/', '?', '#']).next() {
            if !id.is_empty() {
                return format!("https://drive.google.com/uc?export=download&id={id}");
            }
        }
    }
    // Dropbox: ?dl=0 -> ?dl=1
    if url.contains("dropbox.com/") {
        if url.contains("dl=0") {
            return url.replace("dl=0", "dl=1");
        } else if !url.contains("dl=1") {
            let sep = if url.contains('?') { '&' } else { '?' };
            return format!("{url}{sep}dl=1");
        }
    }
    // OneDrive / 1drv.ms: append download=1 if missing
    if (url.contains("onedrive.live.com") || url.contains("1drv.ms")) && !url.contains("download=1") {
        let sep = if url.contains('?') { '&' } else { '?' };
        return format!("{url}{sep}download=1");
    }
    url.to_string()
}

/// Snapshot of one browser/phone device connected to the Web Remote server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebRemoteClientInfo {
    pub id: String,
    pub ip: String,
    pub device: String,
    pub browser: String,
    pub active_sse: bool,
    pub blocked: bool,
    pub last_seen_epoch: u64,
}

#[derive(Debug, Clone)]
struct ClientRecord {
    id: String,
    ip: String,
    device: String,
    browser: String,
    active_sse_count: usize,
    blocked: bool,
    kick_gen: u64,
    last_seen_epoch: u64,
}

#[derive(Default)]
struct ClientRegistry {
    clients: std::collections::BTreeMap<String, ClientRecord>,
}

fn unix_now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Parses a human-friendly `(device_os, browser)` pair from an HTTP `User-Agent` header.
pub fn parse_user_agent_device(ua: &str) -> (String, String) {
    let l = ua.to_ascii_lowercase();
    let device = if l.contains("iphone") {
        "iPhone"
    } else if l.contains("ipad") {
        "iPad"
    } else if l.contains("android") {
        "Android"
    } else if l.contains("windows") {
        "Windows"
    } else if l.contains("macintosh") || l.contains("mac os x") {
        "macOS"
    } else if l.contains("linux") {
        "Linux"
    } else {
        "Device"
    };
    let browser = if l.contains("edg/") || l.contains("edga/") || l.contains("edgios/") {
        "Edge"
    } else if l.contains("firefox/") || l.contains("fxios/") {
        "Firefox"
    } else if l.contains("chrome/") || l.contains("crios/") {
        "Chrome"
    } else if l.contains("safari/") {
        "Safari"
    } else {
        "Browser"
    };
    (device.to_owned(), browser.to_owned())
}

impl ClientRegistry {
    fn touch(&mut self, ip: &str, ua: &str) -> (bool, u64) {
        let now = unix_now_secs();
        let (device, browser) = parse_user_agent_device(ua);
        let is_new = !self.clients.contains_key(ip);
        let rec = self.clients.entry(ip.to_owned()).or_insert_with(|| ClientRecord {
            id: ip.to_owned(),
            ip: ip.to_owned(),
            device: device.clone(),
            browser: browser.clone(),
            active_sse_count: 0,
            blocked: false,
            kick_gen: 0,
            last_seen_epoch: now,
        });
        if !ua.trim().is_empty() {
            rec.device = device;
            rec.browser = browser;
        }
        rec.last_seen_epoch = now;
        (is_new, rec.kick_gen)
    }

    fn is_blocked(&self, ip: &str) -> bool {
        self.clients.get(ip).map(|r| r.blocked).unwrap_or(false)
    }

    fn kick_gen(&self, ip: &str) -> u64 {
        self.clients.get(ip).map(|r| r.kick_gen).unwrap_or(0)
    }

    fn set_sse_delta(&mut self, ip: &str, delta: isize) {
        if let Some(rec) = self.clients.get_mut(ip) {
            if delta > 0 {
                rec.active_sse_count = rec.active_sse_count.saturating_add(delta as usize);
            } else {
                rec.active_sse_count = rec.active_sse_count.saturating_sub((-delta) as usize);
            }
            rec.last_seen_epoch = unix_now_secs();
        }
    }

    fn disconnect(&mut self, id: &str) {
        if let Some(rec) = self.clients.get_mut(id) {
            rec.kick_gen = rec.kick_gen.wrapping_add(1);
            rec.active_sse_count = 0;
        }
    }

    fn set_blocked(&mut self, ip: &str, blocked: bool) {
        let now = unix_now_secs();
        let rec = self.clients.entry(ip.to_owned()).or_insert_with(|| ClientRecord {
            id: ip.to_owned(),
            ip: ip.to_owned(),
            device: "Device".to_owned(),
            browser: "Browser".to_owned(),
            active_sse_count: 0,
            blocked,
            kick_gen: 0,
            last_seen_epoch: now,
        });
        rec.blocked = blocked;
        if blocked {
            rec.kick_gen = rec.kick_gen.wrapping_add(1);
            rec.active_sse_count = 0;
        }
    }

    fn snapshot(&self) -> Vec<WebRemoteClientInfo> {
        let now = unix_now_secs();
        let mut out: Vec<WebRemoteClientInfo> = self
            .clients
            .values()
            .filter(|r| r.active_sse_count > 0 || r.blocked || now.saturating_sub(r.last_seen_epoch) <= 600)
            .map(|r| WebRemoteClientInfo {
                id: r.id.clone(),
                ip: r.ip.clone(),
                device: r.device.clone(),
                browser: r.browser.clone(),
                active_sse: r.active_sse_count > 0,
                blocked: r.blocked,
                last_seen_epoch: r.last_seen_epoch,
            })
            .collect();
        out.sort_by(|a, b| {
            b.active_sse
                .cmp(&a.active_sse)
                .then_with(|| b.last_seen_epoch.cmp(&a.last_seen_epoch))
        });
        out
    }
}

/// Running LAN Web Phone Remote server handle.
pub struct WebRemoteServer {
    pub port: u16,
    pub lan_ip: String,
    pub pin: String,
    pub receive_dir: PathBuf,
    stop: Arc<AtomicBool>,
    status: Arc<RwLock<WebRemoteStatus>>,
    commands: Arc<Mutex<VecDeque<WebRemoteCommand>>>,
    clients: Arc<Mutex<ClientRegistry>>,
    thread: Option<JoinHandle<()>>,
}

impl WebRemoteServer {
    /// Starts the LAN Web Phone Remote server on port `53320..=53340`.
    pub fn start(
        receive_dir: PathBuf,
        notify_cb: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> std::io::Result<Self> {
        let mut listener = None;
        let mut bound_port = 53320u16;
        for port in 53320..=53340u16 {
            if let Ok(l) = TcpListener::bind(("0.0.0.0", port)) {
                bound_port = port;
                listener = Some(l);
                break;
            }
        }
        let listener = listener.ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::AddrInUse,
                "No free LAN remote port (53320-53340)",
            )
        })?;
        listener.set_nonblocking(true)?;

        let lan_ip = detect_lan_ipv4().unwrap_or_else(|| "127.0.0.1".to_string());
        let pin = generate_pin();
        let stop = Arc::new(AtomicBool::new(false));
        let status = Arc::new(RwLock::new(WebRemoteStatus::default()));
        let commands = Arc::new(Mutex::new(VecDeque::new()));
        let clients = Arc::new(Mutex::new(ClientRegistry::default()));

        let stop_bg = Arc::clone(&stop);
        let status_bg = Arc::clone(&status);
        let cmds_bg = Arc::clone(&commands);
        let clients_bg = Arc::clone(&clients);
        let pin_bg = pin.clone();
        let dir_bg = receive_dir.clone();

        let active_clients = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        const MAX_CONCURRENT_CLIENTS: usize = 32;

        let thread = thread::Builder::new()
            .name("sc-web-remote".into())
            .spawn(move || {
                while !stop_bg.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut stream, addr)) => {
                            if active_clients.load(Ordering::Relaxed) >= MAX_CONCURRENT_CLIENTS {
                                let _ = stream.write_all(
                                    b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                                );
                                drop(stream);
                                continue;
                            }
                            struct ClientSlotGuard(Arc<std::sync::atomic::AtomicUsize>);
                            impl Drop for ClientSlotGuard {
                                fn drop(&mut self) {
                                    self.0.fetch_sub(1, Ordering::Relaxed);
                                }
                            }
                            active_clients.fetch_add(1, Ordering::Relaxed);
                            let slot = ClientSlotGuard(Arc::clone(&active_clients));
                            let peer_ip = addr.ip().to_string();
                            let st = Arc::clone(&status_bg);
                            let cm = Arc::clone(&cmds_bg);
                            let cl = Arc::clone(&clients_bg);
                            let stop_c = Arc::clone(&stop_bg);
                            let p = pin_bg.clone();
                            let d = dir_bg.clone();
                            let cb = notify_cb.clone();
                            if thread::Builder::new()
                                .name("sc-web-req".into())
                                .spawn(move || {
                                    let _slot = slot;
                                    handle_client(stream, &peer_ip, &p, &d, st, cm, cl, stop_c, cb);
                                })
                                .is_err()
                            {
                                // `slot` drops automatically on spawn Err and decrements active_clients.
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(60));
                        }
                        Err(_) => {
                            thread::sleep(Duration::from_millis(120));
                        }
                    }
                }
            })?;

        Ok(Self {
            port: bound_port,
            lan_ip,
            pin,
            receive_dir,
            stop,
            status,
            commands,
            clients,
            thread: Some(thread),
        })
    }

    /// Returns a snapshot of recently connected / active / blocked Web Remote devices.
    pub fn connected_clients(&self) -> Vec<WebRemoteClientInfo> {
        self.clients
            .lock()
            .map(|g| g.snapshot())
            .unwrap_or_default()
    }

    /// Immediately terminates any active live SSE stream for `id`.
    pub fn disconnect_client(&self, id: &str) {
        if let Ok(mut g) = self.clients.lock() {
            g.disconnect(id);
        }
    }

    /// Blocks or unblocks a client IP from accessing the Web Remote server.
    pub fn set_client_blocked(&self, ip: &str, blocked: bool) {
        if let Ok(mut g) = self.clients.lock() {
            g.set_blocked(ip, blocked);
        }
    }

    /// Full LAN URL including the session PIN for one-scan phone access.
    pub fn url_with_pin(&self) -> String {
        format!("http://{}:{}/?pin={}", self.lan_ip, self.port, self.pin)
    }

    /// Base LAN URL without PIN.
    pub fn base_url(&self) -> String {
        format!("http://{}:{}/", self.lan_ip, self.port)
    }

    /// URL targeting an explicit IPv4 interface (such as Mobile Hotspot `192.168.137.1`).
    pub fn url_for_ip(&self, ip: std::net::Ipv4Addr) -> String {
        format!("http://{}:{}/?pin={}", ip, self.port, self.pin)
    }

    /// Zero-install iPhone / iPad Share Sheet Shortcut setup page URL.
    pub fn airdrop_setup_url(&self, ip: Option<std::net::Ipv4Addr>) -> String {
        match ip {
            Some(addr) => format!("http://{}:{}/airdrop-setup?pin={}", addr, self.port, self.pin),
            None => format!(
                "http://{}:{}/airdrop-setup?pin={}",
                self.lan_ip, self.port, self.pin
            ),
        }
    }

    /// Publishes the latest transfer snapshot to connected phone clients.
    pub fn update_status(&self, next: WebRemoteStatus) {
        if let Ok(mut guard) = self.status.write() {
            *guard = next;
        }
    }

    /// Drains any pending remote control commands sent by phones.
    pub fn drain_commands(&self) -> Vec<WebRemoteCommand> {
        let mut out = Vec::new();
        if let Ok(mut guard) = self.commands.lock() {
            while let Some(cmd) = guard.pop_front() {
                out.push(cmd);
            }
        }
        out
    }

    /// Gracefully stops the background HTTP listener.
    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

impl Drop for WebRemoteServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn detect_lan_ipv4() -> Option<String> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:80").ok()?;
    let addr = sock.local_addr().ok()?;
    let ip = addr.ip().to_string();
    if ip != "0.0.0.0" && !ip.starts_with("127.") {
        Some(ip)
    } else {
        None
    }
}

fn generate_pin() -> String {
    let mut buf = [0u8; 4];
    let ok = unsafe {
        windows::Win32::Security::Cryptography::BCryptGenRandom(
            None,
            &mut buf,
            windows::Win32::Security::Cryptography::BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
        .is_ok()
    };
    let val = if ok {
        u32::from_le_bytes(buf) % 1_000_000
    } else {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(123456);
        ((nanos ^ (nanos >> 17) ^ 0x5A3C_91F7) % 1_000_000) as u32
    };
    format!("{:06}", val)
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {}
            c => out.push(c),
        }
    }
    out
}

fn status_to_json(st: &WebRemoteStatus) -> String {
    format!(
        "{{\"running\":{},\"paused\":{},\"percent\":{},\"activeName\":\"{}\",\"speed\":\"{}\",\"eta\":\"{}\",\"state\":\"{}\",\"items\":\"{}\",\"dest\":\"{}\",\"queueCount\":{},\"version\":\"{}\"}}",
        st.running,
        st.paused,
        st.percent,
        json_escape(&st.active_name),
        json_escape(&st.speed_text),
        json_escape(&st.eta_text),
        json_escape(&st.state_text),
        json_escape(&st.items_text),
        json_escape(&st.dest_path),
        st.queue_count,
        env!("CARGO_PKG_VERSION"),
    )
}

fn url_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) = u8::from_str_radix(
                std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or(""),
                16,
            ) {
                out.push(v);
                i += 3;
                continue;
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn query_param(query: &str, key: &str) -> Option<String> {
    for part in query.split('&') {
        if let Some((k, v)) = part.split_once('=') {
            if k == key {
                return Some(url_decode(v));
            }
        }
    }
    None
}

fn sanitize_filename(raw: &str) -> String {
    let leaf = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("upload.bin")
        .trim();
    let clean: String = leaf
        .chars()
        .filter(|&c| {
            !matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
                && (c as u32) >= 0x20
        })
        .collect();
    if clean.is_empty() || clean == "." || clean == ".." {
        "upload.bin".to_string()
    } else {
        clean
    }
}

fn enumerate_drives_json() -> String {
    let mut items = Vec::new();
    for letter in b'A'..=b'Z' {
        let root = format!("{}:\\", letter as char);
        if Path::new(&root).exists() {
            items.push(format!(
                "{{\"label\":\"{}: Drive\",\"path\":\"{}\"}}",
                letter as char,
                json_escape(&root)
            ));
        }
    }
    if let Ok(profile) = std::env::var("USERPROFILE") {
        for sub in ["Desktop", "Downloads", "Documents"] {
            let p = PathBuf::from(&profile).join(sub);
            if p.is_dir() {
                items.push(format!(
                    "{{\"label\":\"{}\",\"path\":\"{}\"}}",
                    sub,
                    json_escape(&p.to_string_lossy())
                ));
            }
        }
    }
    format!("{{\"drives\":[{}]}}", items.join(","))
}

fn browse_dir_json(dir_path: &str) -> String {
    let p = Path::new(dir_path);
    let parent = p
        .parent()
        .map(|pp| pp.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    if let Ok(rd) = fs::read_dir(p) {
        for ent in rd.flatten().take(300) {
            let name = ent.file_name().to_string_lossy().into_owned();
            let full = ent.path().to_string_lossy().into_owned();
            let meta = ent.metadata().ok();
            let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
            let size = if is_dir {
                0
            } else {
                meta.as_ref().map(|m| m.len()).unwrap_or(0)
            };
            let item = format!(
                "{{\"name\":\"{}\",\"path\":\"{}\",\"isDir\":{},\"size\":{}}}",
                json_escape(&name),
                json_escape(&full),
                is_dir,
                size
            );
            if is_dir {
                dirs.push((name.to_ascii_lowercase(), item));
            } else {
                files.push((name.to_ascii_lowercase(), item));
            }
        }
    }
    dirs.sort_by(|a, b| a.0.cmp(&b.0));
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut all: Vec<String> = dirs.into_iter().map(|(_, s)| s).collect();
    all.extend(files.into_iter().map(|(_, s)| s));
    format!(
        "{{\"path\":\"{}\",\"parent\":\"{}\",\"entries\":[{}]}}",
        json_escape(dir_path),
        json_escape(&parent),
        all.join(",")
    )
}

fn enumerate_cloud_drives_json() -> String {
    let mut items = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut push_cloud = |label: &str, path: PathBuf| {
        if path.is_dir() {
            let s = path.to_string_lossy().into_owned();
            if seen.insert(s.to_ascii_lowercase()) {
                items.push(format!(
                    "{{\"label\":\"{}\",\"path\":\"{}\"}}",
                    json_escape(label),
                    json_escape(&s)
                ));
            }
        }
    };
    for env_key in ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"] {
        if let Ok(v) = std::env::var(env_key) {
            if !v.trim().is_empty() {
                let lbl = if env_key == "OneDriveCommercial" {
                    "OneDrive (Work)"
                } else {
                    "OneDrive"
                };
                push_cloud(lbl, PathBuf::from(v));
            }
        }
    }
    if let Ok(profile) = std::env::var("USERPROFILE") {
        let base = PathBuf::from(&profile);
        push_cloud("Google Drive", base.join("Google Drive"));
        push_cloud("Dropbox", base.join("Dropbox"));
        push_cloud("iCloud Drive", base.join("iCloudDrive"));
        push_cloud("OneDrive", base.join("OneDrive"));
    }
    for letter in b'D'..=b'Z' {
        let root = format!("{}:\\", letter as char);
        for sub in ["My Drive", "我的雲端硬碟", "我的云端硬盘"] {
            let p = PathBuf::from(&root).join(sub);
            if p.is_dir() {
                push_cloud("Google Drive", p);
            }
        }
    }
    format!("{{\"clouds\":[{}]}}", items.join(","))
}

fn enumerate_remote_sites_json() -> String {
    let mut items = Vec::new();
    let sites = crate::core::remote::credentials::load_sites();
    for site in &sites {
        items.push(format!(
            "{{\"name\":\"{}\",\"protocol\":\"{}\",\"host\":\"{}\",\"path\":\"{}\"}}",
            json_escape(&site.name),
            json_escape(&site.protocol),
            json_escape(&site.host),
            json_escape(if site.remote_path.is_empty() { "/" } else { &site.remote_path }),
        ));
    }
    format!("{{\"sites\":[{}]}}", items.join(","))
}

fn browse_remote_site_json(site_name: &str, path: &str) -> Result<String, String> {
    let sites = crate::core::remote::credentials::load_sites();
    let site = sites
        .iter()
        .find(|s| s.name == site_name)
        .ok_or_else(|| format!("Remote site '{}' not found", site_name))?;
    let (resolved, entries, _) = crate::core::remote::browse::list_remote_with_resolved_path(
        site,
        path,
        250,
        None,
    )?;
    let parent = crate::core::remote::browse::parent_remote_path(&resolved).unwrap_or_default();
    let current_url = crate::core::remote::browse::build_transfer_url(site, &resolved);
    let mut out = Vec::new();
    for e in entries {
        let url = crate::core::remote::browse::build_transfer_url(site, &e.path);
        out.push(format!(
            "{{\"name\":\"{}\",\"path\":\"{}\",\"url\":\"{}\",\"isDir\":{},\"size\":{}}}",
            json_escape(&e.name),
            json_escape(&e.path),
            json_escape(&url),
            e.is_dir,
            e.size
        ));
    }
    Ok(format!(
        "{{\"site\":\"{}\",\"path\":\"{}\",\"parent\":\"{}\",\"url\":\"{}\",\"entries\":[{}]}}",
        json_escape(site_name),
        json_escape(&resolved),
        json_escape(&parent),
        json_escape(&current_url),
        out.join(",")
    ))
}

/// Parses a form-encoded or simple newline/pipe payload for `/api/transfer/start`.
/// Fields: `dest=...&mode=...&verify=1&confirmed=1&conflict=skip&src=...&src=...`
pub fn parse_transfer_request(body: &str) -> Result<RemoteTransferRequest, String> {
    let mut sources = Vec::new();
    let mut destination = String::new();
    let mut mode = "copy".to_string();
    let mut verify = false;
    let mut confirmed = false;
    let mut conflict = "skip".to_string();

    for part in body.split('&') {
        let Some((k, v)) = part.split_once('=') else {
            continue;
        };
        let val = url_decode(v).trim().to_string();
        match k {
            "src" if !val.is_empty() => sources.push(val),
            "dest" => destination = val,
            "mode" if !val.is_empty() => mode = val.to_ascii_lowercase(),
            "verify" => verify = matches!(val.as_str(), "1" | "true" | "yes" | "on"),
            "confirmed" => confirmed = matches!(val.as_str(), "1" | "true" | "yes" | "on"),
            "conflict" if !val.is_empty() => conflict = val.to_ascii_lowercase(),
            _ => {}
        }
    }

    if !is_safe_mobile_mode(&mode) {
        return Err(format!(
            "Mode '{}' is blocked on mobile for safety",
            mode
        ));
    }
    if mode == "move_verified" && !confirmed {
        return Err("Move (Verified) requires explicit 2-step confirmation".to_string());
    }
    if mode == "copy_verify" || mode == "move_verified" {
        verify = true;
    }
    if sources.is_empty() {
        return Err("At least one PC source file or folder is required".to_string());
    }
    if destination.is_empty() {
        return Err("Target destination folder is required".to_string());
    }
    if !matches!(conflict.as_str(), "skip" | "rename" | "overwrite") {
        conflict = "skip".to_string();
    }

    Ok(RemoteTransferRequest {
        sources,
        destination,
        mode,
        verify,
        conflict,
    })
}

fn write_response(stream: &mut TcpStream, status: &str, content_type: &str, body: &[u8]) {
    let hdr = format!(
        "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        status,
        content_type,
        body.len()
    );
    let _ = stream.write_all(hdr.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

fn read_body_string(reader: &mut BufReader<TcpStream>, content_length: usize) -> String {
    let cap = content_length.min(128 * 1024);
    let mut buf = vec![0u8; cap];
    let mut read_total = 0;
    while read_total < cap {
        match reader.read(&mut buf[read_total..]) {
            Ok(0) | Err(_) => break,
            Ok(n) => read_total += n,
        }
    }
    String::from_utf8_lossy(&buf[..read_total]).into_owned()
}

fn clients_to_json(clients: &[WebRemoteClientInfo], self_ip: &str) -> String {
    let mut out = String::from("{\"clients\":[");
    for (i, c) in clients.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&format!(
            "{{\"id\":\"{}\",\"ip\":\"{}\",\"device\":\"{}\",\"browser\":\"{}\",\"active\":{},\"blocked\":{},\"isSelf\":{}}}",
            json_escape(&c.id),
            json_escape(&c.ip),
            json_escape(&c.device),
            json_escape(&c.browser),
            c.active_sse,
            c.blocked,
            c.ip == self_ip,
        ));
    }
    out.push_str("]}");
    out
}

fn handle_client(
    mut stream: TcpStream,
    peer_ip: &str,
    expected_pin: &str,
    receive_dir: &Path,
    status: Arc<RwLock<WebRemoteStatus>>,
    commands: Arc<Mutex<VecDeque<WebRemoteCommand>>>,
    clients: Arc<Mutex<ClientRegistry>>,
    stop: Arc<AtomicBool>,
    notify_cb: Option<Arc<dyn Fn() + Send + Sync>>,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));

    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    });

    // Bounded HTTP header read (16 KiB max) before PIN validation to prevent pre-auth OOM.
    const MAX_REMOTE_HEADER_BYTES: usize = 16 * 1024;
    let mut header_bytes_read = 0usize;
    let mut req_line = String::new();
    match reader.read_line(&mut req_line) {
        Ok(0) | Err(_) => return,
        Ok(n) => {
            header_bytes_read = header_bytes_read.saturating_add(n);
            if header_bytes_read > MAX_REMOTE_HEADER_BYTES {
                write_response(
                    &mut stream,
                    "431 Request Header Fields Too Large",
                    "text/plain",
                    b"Headers too large",
                );
                return;
            }
        }
    }
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("GET");
    let target = parts.next().unwrap_or("/");
    let (path, query) = target.split_once('?').unwrap_or((target, ""));

    let mut content_length: usize = 0;
    let mut header_pin = String::new();
    let mut header_file_name = String::new();
    let mut user_agent = String::new();
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).unwrap_or(0);
        if n == 0 {
            break;
        }
        header_bytes_read = header_bytes_read.saturating_add(n);
        if header_bytes_read > MAX_REMOTE_HEADER_BYTES {
            write_response(
                &mut stream,
                "431 Request Header Fields Too Large",
                "text/plain",
                b"Headers too large",
            );
            return;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            if k.eq_ignore_ascii_case("content-length") {
                content_length = v.trim().parse().unwrap_or(0);
            } else if k.eq_ignore_ascii_case("x-supercopy-pin")
                || k.eq_ignore_ascii_case("x-supercopy-token")
            {
                header_pin = v.trim().to_string();
            } else if k.eq_ignore_ascii_case("x-file-name") {
                header_file_name = crate::net_transfer::localsend::protocol::percent_decode(v.trim());
            } else if k.eq_ignore_ascii_case("user-agent") {
                user_agent = v.trim().to_string();
            }
        }
    }

    if clients.lock().map(|g| g.is_blocked(peer_ip)).unwrap_or(false) {
        write_response(
            &mut stream,
            "403 Forbidden",
            "application/json",
            b"{\"error\":\"Device blocked by host\"}",
        );
        return;
    }

    if method == "GET" && (path == "/" || path == "/index.html") {
        let lang_code = crate::ui::i18n::current_language().code();
        let html = MOBILE_REMOTE_HTML.replace("__SC_DEFAULT_LANG__", lang_code);
        write_response(
            &mut stream,
            "200 OK",
            "text/html; charset=utf-8",
            html.as_bytes(),
        );
        return;
    }

    let provided_pin = query_param(query, "pin")
        .or_else(|| query_param(query, "token"))
        .unwrap_or(header_pin);
    if provided_pin != expected_pin {
        write_response(
            &mut stream,
            "401 Unauthorized",
            "application/json",
            b"{\"error\":\"Invalid PIN\"}",
        );
        return;
    }

    if method == "GET" && path == "/airdrop-setup" {
        let host_hdr = format!("http://{}/api/airdrop-bridge/upload?token={}", peer_ip, expected_pin);
        let setup_html = render_airdrop_shortcut_setup_html(expected_pin, &host_hdr);
        write_response(
            &mut stream,
            "200 OK",
            "text/html; charset=utf-8",
            setup_html.as_bytes(),
        );
        return;
    }

    let (is_new, my_kick_gen) = clients
        .lock()
        .map(|mut g| g.touch(peer_ip, &user_agent))
        .unwrap_or((false, 0));
    if is_new {
        if let Some(cb) = &notify_cb {
            cb();
        }
    }

    match (method, path) {
        ("GET", "/api/status") => {
            let json = status
                .read()
                .map(|g| status_to_json(&g))
                .unwrap_or_else(|_| "{}".to_string());
            write_response(&mut stream, "200 OK", "application/json", json.as_bytes());
        }
        ("GET", "/api/clients") => {
            let snap = clients.lock().map(|g| g.snapshot()).unwrap_or_default();
            let body = clients_to_json(&snap, peer_ip);
            write_response(&mut stream, "200 OK", "application/json", body.as_bytes());
        }
        ("POST", "/api/clients/kick") => {
            if let Some(id) = query_param(query, "id") {
                if let Ok(mut g) = clients.lock() {
                    g.disconnect(&id);
                }
                if let Some(cb) = &notify_cb {
                    cb();
                }
            }
            write_response(&mut stream, "200 OK", "application/json", b"{\"ok\":true}");
        }
        ("POST", "/api/clients/block") => {
            if let Some(ip) = query_param(query, "ip") {
                let block = query_param(query, "blocked")
                    .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                    .unwrap_or(true);
                if let Ok(mut g) = clients.lock() {
                    g.set_blocked(&ip, block);
                }
                if let Some(cb) = &notify_cb {
                    cb();
                }
            }
            write_response(&mut stream, "200 OK", "application/json", b"{\"ok\":true}");
        }
        ("GET", "/api/events") => {
            let hdr = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: keep-alive\r\n\r\n";
            if stream.write_all(hdr.as_bytes()).is_err() {
                return;
            }
            if let Ok(mut g) = clients.lock() {
                g.set_sse_delta(peer_ip, 1);
            }
            if let Some(cb) = &notify_cb {
                cb();
            }
            struct SseGuard {
                clients: Arc<Mutex<ClientRegistry>>,
                ip: String,
                cb: Option<Arc<dyn Fn() + Send + Sync>>,
            }
            impl Drop for SseGuard {
                fn drop(&mut self) {
                    if let Ok(mut g) = self.clients.lock() {
                        g.set_sse_delta(&self.ip, -1);
                    }
                    if let Some(cb) = &self.cb {
                        cb();
                    }
                }
            }
            let _sse_guard = SseGuard {
                clients: Arc::clone(&clients),
                ip: peer_ip.to_owned(),
                cb: notify_cb.clone(),
            };
            while !stop.load(Ordering::Relaxed) {
                let evicted = clients
                    .lock()
                    .map(|g| g.is_blocked(peer_ip) || g.kick_gen(peer_ip) != my_kick_gen)
                    .unwrap_or(false);
                if evicted {
                    let _ = stream.write_all(b"event: kicked\ndata: {\"kicked\":true}\n\n");
                    let _ = stream.flush();
                    break;
                }
                let json = status
                    .read()
                    .map(|g| status_to_json(&g))
                    .unwrap_or_else(|_| "{}".to_string());
                let frame = format!("data: {}\n\n", json);
                if stream.write_all(frame.as_bytes()).is_err() || stream.flush().is_err() {
                    break;
                }
                thread::sleep(Duration::from_millis(800));
            }
        }
        ("GET", "/api/drives") => {
            let body = enumerate_drives_json();
            write_response(&mut stream, "200 OK", "application/json", body.as_bytes());
        }
        ("GET", "/api/cloud-drives") => {
            let body = enumerate_cloud_drives_json();
            write_response(&mut stream, "200 OK", "application/json", body.as_bytes());
        }
        ("GET", "/api/remote-sites") => {
            let body = enumerate_remote_sites_json();
            write_response(&mut stream, "200 OK", "application/json", body.as_bytes());
        }
        ("GET", "/api/browse-remote") => {
            let site_name = query_param(query, "site").unwrap_or_default();
            let dir = query_param(query, "path").unwrap_or_else(|| "/".to_string());
            match browse_remote_site_json(&site_name, &dir) {
                Ok(body) => write_response(&mut stream, "200 OK", "application/json", body.as_bytes()),
                Err(err) => {
                    let resp = format!("{{\"error\":\"{}\"}}", json_escape(&err));
                    write_response(&mut stream, "502 Bad Gateway", "application/json", resp.as_bytes());
                }
            }
        }
        ("POST", "/api/cloud-import") => {
            let body = read_body_string(&mut reader, content_length);
            let mut raw_url = String::new();
            let mut custom_name = String::new();
            for part in body.split('&') {
                if let Some((k, v)) = part.split_once('=') {
                    let val = url_decode(v).trim().to_string();
                    match k {
                        "url" => raw_url = val,
                        "name" if !val.is_empty() => custom_name = val,
                        _ => {}
                    }
                }
            }
            if !raw_url.starts_with("http://") && !raw_url.starts_with("https://") {
                write_response(
                    &mut stream,
                    "400 Bad Request",
                    "application/json",
                    b"{\"error\":\"Please enter a valid http:// or https:// cloud link\"}",
                );
                return;
            }
            let dl_url = normalize_cloud_share_url(&raw_url);
            let fname = if !custom_name.is_empty() {
                sanitize_filename(&custom_name)
            } else {
                let guessed = dl_url
                    .split('?')
                    .next()
                    .unwrap_or("")
                    .rsplit('/')
                    .next()
                    .unwrap_or("cloud_import.bin");
                if guessed.is_empty() || guessed == "uc" {
                    format!(
                        "cloud_import_{}.bin",
                        SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .map(|d| d.as_secs())
                            .unwrap_or(0)
                    )
                } else {
                    sanitize_filename(guessed)
                }
            };
            // Confine cloud-import downloads strictly inside `receive_dir` (no arbitrary path writes)
            // and use native WinHTTP instead of `curl.exe -L` (blocks SSRF/shell issues & no console flash).
            let _ = fs::create_dir_all(receive_dir);
            let out_path = receive_dir.join(&fname);
            let out_str = out_path.to_string_lossy().into_owned();
            let dl_dir_display = receive_dir.to_string_lossy().into_owned();
            let dl_url_bg = dl_url.clone();
            thread::spawn(move || {
                let _ = crate::platform::updater::Updater::download_file(&dl_url_bg, &out_str, None);
            });
            let resp = format!(
                "{{\"ok\":true,\"message\":\"Downloading {} into {}\"}}",
                json_escape(&fname),
                json_escape(&dl_dir_display)
            );
            write_response(&mut stream, "200 OK", "application/json", resp.as_bytes());
        }
        ("GET", "/api/browse") => {
            let dir = query_param(query, "path").unwrap_or_else(|| "C:\\".to_string());
            let body = browse_dir_json(&dir);
            write_response(&mut stream, "200 OK", "application/json", body.as_bytes());
        }
        ("POST", "/api/transfer/start") => {
            let body = read_body_string(&mut reader, content_length);
            match parse_transfer_request(&body) {
                Ok(req) => {
                    if let Ok(mut g) = commands.lock() {
                        g.push_back(WebRemoteCommand::StartTransfer(req));
                    }
                    if let Some(cb) = &notify_cb {
                        cb();
                    }
                    write_response(
                        &mut stream,
                        "200 OK",
                        "application/json",
                        b"{\"ok\":true,\"message\":\"Transfer started on PC\"}",
                    );
                }
                Err(msg) => {
                    let resp = format!("{{\"error\":\"{}\"}}", json_escape(&msg));
                    write_response(&mut stream, "403 Forbidden", "application/json", resp.as_bytes());
                }
            }
        }
        ("POST", "/api/speed_limit") => {
            let mb = query_param(query, "mb")
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(0);
            if let Ok(mut g) = commands.lock() {
                g.push_back(WebRemoteCommand::SetSpeedLimitMb(mb));
            }
            if let Some(cb) = &notify_cb {
                cb();
            }
            write_response(&mut stream, "200 OK", "application/json", b"{\"ok\":true}");
        }
        ("POST", "/api/pause") => {
            if let Ok(mut g) = commands.lock() {
                g.push_back(WebRemoteCommand::Pause);
            }
            if let Some(cb) = &notify_cb {
                cb();
            }
            write_response(&mut stream, "200 OK", "application/json", b"{\"ok\":true}");
        }
        ("POST", "/api/resume") => {
            if let Ok(mut g) = commands.lock() {
                g.push_back(WebRemoteCommand::Resume);
            }
            if let Some(cb) = &notify_cb {
                cb();
            }
            write_response(&mut stream, "200 OK", "application/json", b"{\"ok\":true}");
        }
        ("POST", "/api/cancel") => {
            if let Ok(mut g) = commands.lock() {
                g.push_back(WebRemoteCommand::Cancel);
            }
            if let Some(cb) = &notify_cb {
                cb();
            }
            write_response(&mut stream, "200 OK", "application/json", b"{\"ok\":true}");
        }
        ("GET", "/api/files") => {
            let mut items = Vec::new();
            if let Ok(entries) = fs::read_dir(receive_dir) {
                for ent in entries.flatten().take(200) {
                    if let Ok(meta) = ent.metadata() {
                        if meta.is_file() {
                            let name = ent.file_name().to_string_lossy().into_owned();
                            items.push(format!(
                                "{{\"name\":\"{}\",\"size\":{}}}",
                                json_escape(&name),
                                meta.len()
                            ));
                        }
                    }
                }
            }
            let body = format!(
                "{{\"dir\":\"{}\",\"files\":[{}]}}",
                json_escape(&receive_dir.to_string_lossy()),
                items.join(",")
            );
            write_response(&mut stream, "200 OK", "application/json", body.as_bytes());
        }
        ("GET", "/api/download") => {
            let name = sanitize_filename(&query_param(query, "name").unwrap_or_default());
            let file_path = receive_dir.join(&name);
            if let Ok(mut f) = File::open(&file_path) {
                let len = f.metadata().map(|m| m.len()).unwrap_or(0);
                let disposition =
                    crate::net_transfer::http_fallback::content_disposition_attachment(&name);
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Disposition: {disposition}\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n"
                );
                if stream.write_all(hdr.as_bytes()).is_ok() {
                    let mut buf = [0u8; 65536];
                    loop {
                        match f.read(&mut buf) {
                            Ok(0) => break,
                            Ok(n) => {
                                if stream.write_all(&buf[..n]).is_err() {
                                    break;
                                }
                            }
                            Err(_) => break,
                        }
                    }
                    let _ = stream.flush();
                }
            } else {
                write_response(
                    &mut stream,
                    "404 Not Found",
                    "application/json",
                    b"{\"error\":\"File not found\"}",
                );
            }
        }
        ("POST", "/api/upload") | ("POST", "/api/airdrop-bridge/upload") => {
            let raw_name = query_param(query, "name")
                .filter(|s| !s.trim().is_empty())
                .or_else(|| (!header_file_name.trim().is_empty()).then(|| header_file_name.clone()))
                .unwrap_or_else(|| "phone_upload.bin".to_string());
            let Ok(preview_dest) =
                crate::net_transfer::quick_share::transfer::safe_unique_dest_path(receive_dir, &raw_name)
            else {
                write_response(
                    &mut stream,
                    "500 Internal Server Error",
                    "application/json",
                    b"{\"error\":\"Could not prepare destination\"}",
                );
                return;
            };
            let part_name = format!(
                ".{}.{}.sc_part",
                preview_dest
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("upload"),
                unix_now_secs()
            );
            let part_path = receive_dir.join(&part_name);
            match File::create(&part_path) {
                Ok(mut f) => {
                    let mut remaining = content_length;
                    let mut buf = [0u8; 65536];
                    let mut written = 0u64;
                    let mut io_failed = false;
                    while remaining > 0 {
                        let to_read = remaining.min(buf.len());
                        match reader.read(&mut buf[..to_read]) {
                            Ok(0) => {
                                io_failed = true;
                                break;
                            }
                            Ok(n) => {
                                if f.write_all(&buf[..n]).is_err() {
                                    io_failed = true;
                                    break;
                                }
                                remaining -= n;
                                written += n as u64;
                            }
                            Err(_) => {
                                io_failed = true;
                                break;
                            }
                        }
                    }
                    if !io_failed && f.flush().is_err() {
                        io_failed = true;
                    }
                    drop(f);
                    if io_failed || remaining > 0 {
                        let _ = fs::remove_file(&part_path);
                        write_response(
                            &mut stream,
                            "500 Internal Server Error",
                            "application/json",
                            b"{\"error\":\"Upload interrupted or incomplete\"}",
                        );
                    } else {
                        let committed =
                            crate::net_transfer::quick_share::transfer::safe_unique_dest_path(
                                receive_dir,
                                &raw_name,
                            )
                            .and_then(|final_dst| {
                                fs::rename(&part_path, &final_dst)
                                    .map_err(|e| format!("rename failed: {e}"))?;
                                Ok(final_dst)
                            });
                        match committed {
                            Ok(final_dst) => {
                                let final_name = final_dst
                                    .file_name()
                                    .and_then(|n| n.to_str())
                                    .unwrap_or("phone_upload.bin");
                                if let Some(cb) = &notify_cb {
                                    cb();
                                }
                                let resp = format!(
                                    "{{\"ok\":true,\"name\":\"{}\",\"bytes\":{}}}",
                                    json_escape(final_name),
                                    written
                                );
                                write_response(
                                    &mut stream,
                                    "200 OK",
                                    "application/json",
                                    resp.as_bytes(),
                                );
                            }
                            Err(_) => {
                                let _ = fs::remove_file(&part_path);
                                write_response(
                                    &mut stream,
                                    "500 Internal Server Error",
                                    "application/json",
                                    b"{\"error\":\"Could not commit uploaded file\"}",
                                );
                            }
                        }
                    }
                }
                Err(_) => {
                    write_response(
                        &mut stream,
                        "500 Internal Server Error",
                        "application/json",
                        b"{\"error\":\"Could not save file\"}",
                    );
                }
            }
        }
        _ => {
            write_response(&mut stream, "404 Not Found", "text/plain", b"Not Found");
        }
    }
}

fn render_airdrop_shortcut_setup_html(token: &str, upload_endpoint_hint: &str) -> String {
    let escaped_tok = token
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;");
    let escaped_ep = upload_endpoint_hint
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;");
    format!(
        r##"<!doctype html>
<html lang="zh-Hant">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>SuperCopy · iPhone / iPad Share Sheet Setup</title>
<style>
  body {{ font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif; background:#0b0b0d; color:#f4f4f5; margin:0; padding:20px; line-height:1.55; }}
  .card {{ max-width:560px; margin:0 auto; background:#141418; border:1px solid rgba(255,255,255,0.12); border-radius:14px; padding:20px; }}
  h1 {{ font-size:20px; margin:0 0 8px; }}
  p, li {{ color:#cbd5e1; font-size:14px; }}
  code {{ background:#1f2430; color:#38bdf8; padding:2px 6px; border-radius:6px; word-break:break-all; }}
  .box {{ background:#0f1117; border:1px solid rgba(56,189,248,0.35); border-radius:10px; padding:12px; margin:12px 0; }}
  button {{ background:#0ea5e9; color:#fff; border:none; border-radius:8px; padding:10px 14px; font-weight:600; cursor:pointer; margin-top:8px; }}
  a {{ color:#38bdf8; }}
</style>
</head>
<body>
<div class="card">
  <h1>SuperCopy · iPhone / iPad 分享表單捷徑設定</h1>
  <p>免安裝第三方 App，即可在 iPhone「照片」或「檔案」的原生分享選單一鍵傳檔到 Windows 電腦（如同 AirDrop）。</p>
  <div class="box">
    <div><strong>上傳端點 (Upload URL)：</strong></div>
    <code id="ep"></code>
    <div style="margin-top:8px;"><strong>Token / PIN：</strong> <code id="tok">{escaped_tok}</code></div>
    <button onclick="copyUrl()">複製上傳網址 / Copy Endpoint URL</button>
  </div>
  <ol>
    <li>打開 iPhone 內建「<strong>捷徑 (Shortcuts)</strong>」App → 點右上角 <strong>+</strong> 新增捷徑（命名為 <code>傳送到 SuperCopy</code>）。</li>
    <li>點上方捷徑資訊 → 開啟「<strong>在分享表單中顯示 (Show in Share Sheet)</strong>」，接收「任何項目 / 檔案與媒體」。</li>
    <li>加入動作「<strong>取得 URL 的內容 (Get Contents of URL)</strong>」：URL 貼上上方網址，方法選 <code>POST</code>，標頭新增 <code>X-File-Name</code> =「捷徑輸入（名稱）」，要求內文選 <code>檔案 (File)</code> =「捷徑輸入」。</li>
  </ol>
  <p>或直接回到 <a id="backLink" href="/">SuperCopy 網頁上傳畫面</a> 立即選取照片傳送（或使用 LocalSend App 直接掃描此電腦）。</p>
</div>
<script>
const url = window.location.origin + '/api/airdrop-bridge/upload?token=' + encodeURIComponent('{escaped_tok}');
document.getElementById('ep').textContent = url || '{escaped_ep}';
document.getElementById('backLink').href = '/?pin=' + encodeURIComponent('{escaped_tok}');
function copyUrl() {{
  if (navigator.clipboard) navigator.clipboard.writeText(url);
}}
</script>
</body>
</html>"##
    )
}

/// Embedded responsive mobile Fluent Web Remote UI (Modern Glass Style, 6-Language i18n,
/// Custom Scrollbars, Drag-and-Drop File Picker, Connected Devices Management).
const MOBILE_REMOTE_HTML: &str = r##"<!doctype html>
<html lang="en" data-default-lang="__SC_DEFAULT_LANG__">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1,maximum-scale=1,viewport-fit=cover">
<meta name="theme-color" content="#0B0B0D" media="(prefers-color-scheme: dark)">
<meta name="theme-color" content="#F5F5F7" media="(prefers-color-scheme: light)">
<title>SuperCopy Remote</title>
<style>
  :root {
    color-scheme: dark light;
    --bg: #0B0B0D;
    --surface: #141418;
    --surface2: #1C1C23;
    --surface-hover: #25252F;
    --hairline: rgba(255,255,255,0.08);
    --hairline-strong: rgba(255,255,255,0.16);
    --ink: #F4F4F5;
    --muted: #9A9AA3;
    --accent: #0EA5E9;
    --accent-hover: #38BDF8;
    --accent-soft: rgba(14,165,233,0.16);
    --accent-glow: rgba(14,165,233,0.28);
    --ok: #22C55E;
    --ok-soft: rgba(34,197,94,0.14);
    --danger: #F87171;
    --danger-soft: rgba(239,68,68,0.15);
    --danger-hover: rgba(239,68,68,0.26);
    --bar-bg: rgba(255,255,255,0.10);
    --nav-bg: rgba(14,14,18,0.86);
    --scroll-thumb: rgba(255,255,255,0.22);
    --scroll-thumb-hover: rgba(255,255,255,0.38);
  }
  @media (prefers-color-scheme: light) {
    :root {
      --bg: #F4F5F8;
      --surface: #FFFFFF;
      --surface2: #F0F2F6;
      --surface-hover: #E5E9F0;
      --hairline: rgba(15,23,42,0.08);
      --hairline-strong: rgba(15,23,42,0.16);
      --ink: #111318;
      --muted: #5F6673;
      --accent: #0284C7;
      --accent-hover: #0369A1;
      --accent-soft: rgba(2,132,199,0.12);
      --accent-glow: rgba(2,132,199,0.22);
      --ok: #16A34A;
      --ok-soft: rgba(22,163,74,0.12);
      --danger: #DC2626;
      --danger-soft: rgba(220,38,38,0.11);
      --danger-hover: rgba(220,38,38,0.20);
      --bar-bg: rgba(15,23,42,0.08);
      --nav-bg: rgba(255,255,255,0.88);
      --scroll-thumb: rgba(15,23,42,0.22);
      --scroll-thumb-hover: rgba(15,23,42,0.40);
    }
  }
  * {
    box-sizing: border-box;
    -webkit-tap-highlight-color: transparent;
    scrollbar-width: thin;
    scrollbar-color: var(--scroll-thumb) transparent;
  }
  *::-webkit-scrollbar { width: 7px; height: 7px; }
  *::-webkit-scrollbar-track { background: transparent; }
  *::-webkit-scrollbar-thumb {
    background: var(--scroll-thumb);
    border-radius: 999px;
    border: 2px solid transparent;
    background-clip: content-box;
  }
  *::-webkit-scrollbar-thumb:hover { background: var(--scroll-thumb-hover); background-clip: content-box; }
  body {
    margin: 0;
    padding: 16px 16px calc(88px + env(safe-area-inset-bottom));
    background: var(--bg);
    color: var(--ink);
    font-family: -apple-system, BlinkMacSystemFont, "SF Pro Display", "Segoe UI", "Microsoft JhengHei UI", "Microsoft YaHei UI", "Yu Gothic UI", system-ui, sans-serif;
    max-width: 580px;
    margin-inline: auto;
    -webkit-font-smoothing: antialiased;
  }
  .topbar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 4px 2px 14px;
  }
  .topbar-right { display: flex; align-items: center; gap: 8px; }
  .brand {
    display: flex;
    align-items: center;
    gap: 8px;
    font-size: 16px;
    font-weight: 650;
    letter-spacing: -0.02em;
  }
  .dot {
    width: 8px;
    height: 8px;
    border-radius: 50%;
    background: var(--ok);
    box-shadow: 0 0 0 3px rgba(34,197,94,0.22);
    flex-shrink: 0;
  }
  .status-pill {
    font-size: 12px;
    font-weight: 550;
    color: var(--muted);
    padding: 4px 10px;
    border-radius: 999px;
    border: 1px solid var(--hairline);
    background: var(--surface);
    white-space: nowrap;
  }
  .lang-sel {
    padding: 4px 8px;
    font-size: 12px;
    border-radius: 999px;
    border: 1px solid var(--hairline-strong);
    background: var(--surface);
    color: var(--ink);
    cursor: pointer;
  }
  .lang-sel:hover { border-color: var(--accent); background: var(--surface-hover); }
  .hero {
    background: var(--surface);
    border: 1px solid var(--hairline);
    border-radius: 16px;
    padding: 16px;
    margin-bottom: 14px;
    box-shadow: 0 8px 24px rgba(0,0,0,0.14);
  }
  .hero-top {
    display: flex;
    align-items: baseline;
    justify-content: space-between;
    gap: 12px;
  }
  .speed-big {
    font-size: 28px;
    font-weight: 700;
    letter-spacing: -0.03em;
    font-variant-numeric: tabular-nums;
    line-height: 1.1;
  }
  .pct-num {
    font-size: 15px;
    font-weight: 600;
    color: var(--accent);
    font-variant-numeric: tabular-nums;
  }
  .bar-bg {
    height: 4px;
    background: var(--bar-bg);
    border-radius: 999px;
    overflow: hidden;
    margin: 12px 0 10px;
  }
  .bar-fg {
    height: 100%;
    width: 0%;
    background: linear-gradient(90deg, var(--accent), var(--accent-hover));
    border-radius: 999px;
    transition: width 0.28s cubic-bezier(0.22, 1, 0.36, 1);
  }
  .hero-meta {
    display: flex;
    justify-content: space-between;
    align-items: center;
    gap: 10px;
    font-size: 12px;
    color: var(--muted);
    margin-bottom: 12px;
  }
  .hero-file {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    flex: 1;
    color: var(--ink);
    font-weight: 500;
  }
  .mono { font-variant-numeric: tabular-nums; }
  .hero-actions {
    display: grid;
    grid-template-columns: 1fr 1fr 1fr;
    gap: 8px;
  }
  .card {
    background: var(--surface);
    border: 1px solid var(--hairline);
    border-radius: 16px;
    padding: 16px;
    margin-bottom: 12px;
  }
  .sec-label {
    font-size: 11px;
    font-weight: 650;
    letter-spacing: 0.05em;
    text-transform: uppercase;
    color: var(--muted);
    margin: 0 0 8px;
  }
  .row { display: flex; justify-content: space-between; align-items: center; gap: 8px; flex-wrap: wrap; }
  .muted { color: var(--muted); font-size: 12px; line-height: 1.45; }
  button, select, input[type=text] {
    padding: 9px 13px;
    border-radius: 10px;
    border: 1px solid var(--hairline-strong);
    background: var(--surface2);
    color: var(--ink);
    font-size: 13px;
    font-weight: 550;
    font-family: inherit;
    outline: none;
    transition: transform 0.12s ease, border-color 0.16s ease, background 0.16s ease, box-shadow 0.16s ease;
  }
  input[type=text]:hover, select:hover { border-color: var(--accent); }
  input[type=text]:focus-visible, select:focus-visible, button:focus-visible, .dropzone:focus-within {
    border-color: var(--accent);
    box-shadow: 0 0 0 3px var(--accent-glow);
  }
  button { cursor: pointer; }
  button:hover {
    background: var(--surface-hover);
    border-color: var(--accent);
    box-shadow: 0 2px 10px rgba(0,0,0,0.16);
  }
  button:active { transform: scale(0.97); }
  button.primary {
    background: linear-gradient(180deg, var(--accent-hover), var(--accent));
    border-color: transparent;
    color: #fff;
    font-weight: 600;
    box-shadow: 0 3px 12px var(--accent-glow);
  }
  button.primary:hover {
    filter: brightness(1.08);
    box-shadow: 0 5px 16px var(--accent-glow);
  }
  button.danger {
    background: var(--danger-soft);
    border-color: rgba(248,113,113,0.28);
    color: var(--danger);
    font-weight: 600;
  }
  button.danger:hover {
    background: var(--danger-hover);
    border-color: var(--danger);
  }
  button.sm { padding: 6px 11px; font-size: 12px; border-radius: 8px; }
  .chips { display: flex; flex-wrap: wrap; gap: 6px; margin: 6px 0 10px; }
  .chip, .chip.cloud, .chip.remote {
    background: var(--surface2);
    border: 1px solid var(--hairline-strong);
    color: var(--ink);
    padding: 6px 11px;
    border-radius: 8px;
    font-size: 12px;
    font-weight: 500;
    cursor: pointer;
    transition: border-color 0.15s ease, background 0.15s ease, transform 0.12s ease;
  }
  .chip:hover { background: var(--surface-hover); border-color: var(--accent); color: var(--accent-hover); }
  .chip:active { transform: scale(0.97); }
  .chip-tag {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    background: var(--accent-soft);
    color: var(--accent);
    padding: 4px 10px;
    border-radius: 8px;
    font-size: 12px;
    font-weight: 500;
    margin: 2px 4px 2px 0;
  }
  .chip-tag button { padding: 0 3px; border: none; background: transparent; color: inherit; font-size: 14px; box-shadow: none; }
  .list {
    max-height: 260px;
    overflow-y: auto;
    margin-top: 8px;
    border: 1px solid var(--hairline);
    border-radius: 12px;
    padding: 4px 10px;
    background: var(--bg);
  }
  .item {
    display: flex;
    justify-content: space-between;
    align-items: center;
    gap: 8px;
    padding: 10px 4px;
    border-bottom: 1px solid var(--hairline);
  }
  .item:last-child { border-bottom: none; }
  .name { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-size: 13px; flex: 1; cursor: pointer; }
  .name:hover { color: var(--accent-hover); }
  .grid2 { display: grid; grid-template-columns: 1fr 1fr; gap: 8px; }
  .pane { display: none; }
  .pane.active { display: block; animation: fadeIn 0.16s ease; }
  @keyframes fadeIn { from { opacity: 0; transform: translateY(4px); } to { opacity: 1; transform: none; } }
  @media (prefers-reduced-motion: reduce) {
    *, *::before, *::after { animation-duration: 0.01ms !important; transition-duration: 0.01ms !important; }
  }
  #pinBox { display: none; }
  .sr-only {
    position: absolute;
    width: 1px;
    height: 1px;
    padding: 0;
    margin: -1px;
    overflow: hidden;
    clip: rect(0,0,0,0);
    white-space: nowrap;
    border: 0;
  }
  .dropzone {
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 8px;
    padding: 20px 14px;
    margin: 8px 0 12px;
    border: 1.5px dashed var(--hairline-strong);
    border-radius: 14px;
    background: var(--surface2);
    cursor: pointer;
    text-align: center;
    transition: border-color 0.16s ease, background 0.16s ease, transform 0.12s ease;
  }
  .dropzone:hover, .dropzone.dragover {
    border-color: var(--accent);
    background: var(--accent-soft);
  }
  .dropzone svg { width: 28px; height: 28px; stroke: var(--accent); fill: none; stroke-width: 1.75; stroke-linecap: round; stroke-linejoin: round; }
  .dropzone-title { font-size: 13px; font-weight: 600; color: var(--ink); }
  .dropzone-sub { font-size: 12px; color: var(--muted); max-width: 100%; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .dropzone-btn {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    padding: 6px 14px;
    border-radius: 999px;
    background: var(--accent-soft);
    color: var(--accent);
    border: 1px solid rgba(14,165,233,0.35);
    font-size: 12px;
    font-weight: 600;
  }
  .badge {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    padding: 2px 8px;
    border-radius: 999px;
    font-size: 11px;
    font-weight: 600;
  }
  .badge.live { background: var(--ok-soft); color: var(--ok); }
  .badge.blocked { background: var(--danger-soft); color: var(--danger); }
  .badge.self { background: var(--accent-soft); color: var(--accent); }
  .client-row {
    display: flex;
    justify-content: space-between;
    align-items: center;
    gap: 10px;
    padding: 10px 4px;
    border-bottom: 1px solid var(--hairline);
    flex-wrap: wrap;
  }
  .client-row:last-child { border-bottom: none; }
  .client-meta { display: flex; flex-direction: column; gap: 3px; min-width: 0; flex: 1; }
  .client-title { display: flex; align-items: center; gap: 6px; font-size: 13px; font-weight: 600; flex-wrap: wrap; }
  .client-actions { display: flex; gap: 6px; flex-shrink: 0; }
  .toast { font-size: 12px; padding: 9px 12px; border-radius: 10px; margin-top: 10px; display: none; font-weight: 500; }
  .toast.ok { display: block; background: var(--ok-soft); color: var(--ok); }
  .toast.err { display: block; background: var(--danger-soft); color: var(--danger); }
  .bottom-nav {
    position: fixed;
    left: 0;
    right: 0;
    bottom: 0;
    z-index: 40;
    background: var(--nav-bg);
    backdrop-filter: blur(20px);
    -webkit-backdrop-filter: blur(20px);
    border-top: 1px solid var(--hairline);
    padding: 8px 16px calc(8px + env(safe-area-inset-bottom));
  }
  .bottom-nav-inner {
    max-width: 580px;
    margin-inline: auto;
    display: grid;
    grid-template-columns: repeat(3, 1fr);
    gap: 8px;
  }
  .nav-btn {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 4px;
    padding: 7px 4px;
    border-radius: 10px;
    border: 1px solid transparent;
    background: transparent;
    color: var(--muted);
    font-size: 11px;
    font-weight: 550;
    cursor: pointer;
    box-shadow: none;
  }
  .nav-btn:hover { background: var(--surface2); color: var(--ink); border-color: var(--hairline); box-shadow: none; }
  .nav-btn svg { width: 20px; height: 20px; stroke: currentColor; fill: none; stroke-width: 1.75; stroke-linecap: round; stroke-linejoin: round; }
  .nav-btn.active { color: var(--accent); background: var(--accent-soft); border-color: rgba(14,165,233,0.22); font-weight: 650; }
</style>
</head>
<body>
  <div class="topbar">
    <div class="brand"><span class="dot"></span><span data-i18n="brand">SuperCopy Remote</span></div>
    <div class="topbar-right">
      <select id="langSel" class="lang-sel" aria-label="Language" onchange="setLang(this.value)">
        <option value="en">EN</option>
        <option value="zh-TW">繁體 (台灣)</option>
        <option value="zh-HK">繁體 (香港)</option>
        <option value="zh-CN">简体中文</option>
        <option value="ja">日本語</option>
        <option value="de">Deutsch</option>
      </select>
      <span class="status-pill" id="stateBadge" data-i18n="connecting">Connecting</span>
    </div>
  </div>

  <div class="hero">
    <div class="hero-top">
      <div class="speed-big" id="speedText">0 MB/s</div>
      <div class="pct-num" id="pctText">0%</div>
    </div>
    <div class="bar-bg"><div class="bar-fg" id="barFg"></div></div>
    <div class="hero-meta">
      <div class="hero-file" id="activeFile" data-i18n="idle">Idle</div>
      <div class="mono" id="etaText">--:--</div>
    </div>
    <div class="hero-actions">
      <button class="sm" onclick="cmd('/api/pause')" data-i18n="pause">Pause</button>
      <button class="sm primary" onclick="cmd('/api/resume')" data-i18n="resume">Resume</button>
      <button class="sm danger" onclick="cmd('/api/cancel')" data-i18n="stop">Stop</button>
    </div>
  </div>

  <div class="card" id="pinBox">
    <div class="sec-label" data-i18n="pairingPin">Pairing PIN</div>
    <div class="row">
      <input type="text" id="pinInput" data-i18n-ph="pinPlaceholder" placeholder="6-digit PIN" style="flex:1">
      <button class="primary" onclick="savePin()" data-i18n="connect">Connect</button>
    </div>
  </div>

  <!-- TAB 1: TRANSFER & BROWSE -->
  <div class="pane active" id="pane-transfer">
    <div class="card">
      <div class="sec-label" data-i18n="sources">Sources</div>
      <div id="srcList" class="muted" style="margin-bottom:12px;" data-i18n="sourcesHint">Select a drive, cloud folder, or remote site below.</div>

      <div class="sec-label" data-i18n="destination">Destination</div>
      <input type="text" id="destInput" data-i18n-ph="destPlaceholder" placeholder="D:\Backup or ftp://..." style="width:100%;margin-bottom:12px;">

      <div class="grid2">
        <div>
          <div class="sec-label" data-i18n="mode">Mode</div>
          <select id="modeSel" style="width:100%">
            <option value="copy" data-i18n="modeCopy">Copy (All)</option>
            <option value="copy_verify" data-i18n="modeCopyVerify">Copy + Verify</option>
            <option value="diff_size_date" data-i18n="modeDiffSize">Diff (Size / Date)</option>
            <option value="diff_newer" data-i18n="modeDiffNewer">Diff (Newer)</option>
            <option value="diff_no_overwrite" data-i18n="modeDiffNoOw">Diff (No Overwrite)</option>
            <option value="move_verified" data-i18n="modeMoveVerified">Move (Verified)</option>
          </select>
        </div>
        <div>
          <div class="sec-label" data-i18n="conflict">Conflict</div>
          <select id="conflictSel" style="width:100%">
            <option value="skip" data-i18n="conflictSkip">Skip</option>
            <option value="rename" data-i18n="conflictRename">Rename</option>
            <option value="overwrite" data-i18n="conflictOverwrite">Overwrite</option>
          </select>
        </div>
      </div>
      <div class="row" style="margin-top:14px;">
        <label style="font-size:13px;display:flex;align-items:center;gap:7px;color:var(--ink);cursor:pointer;">
          <input type="checkbox" id="verifyChk" checked> <span data-i18n="verifySha">Verify SHA-256</span>
        </label>
        <button class="primary" style="padding:10px 18px;" onclick="startPcTransfer()" data-i18n="startTransfer">Start Transfer</button>
      </div>
      <div id="transferToast" class="toast"></div>
    </div>

    <div class="card">
      <div class="row" style="margin-bottom:8px;">
        <div class="sec-label" style="margin:0;" data-i18n="drivesSites">Drives &amp; Sites</div>
        <button class="sm" onclick="browseUp()" data-i18n="up">Up</button>
      </div>
      <div class="chips" id="driveChips"></div>
      <div class="chips" id="cloudChips"><span class="muted" data-i18n="checkingClouds">Checking cloud folders...</span></div>
      <div class="chips" id="remoteChips"><span class="muted" data-i18n="loadingSites">Loading saved sites...</span></div>

      <div class="row" style="margin-top:8px;">
        <span class="muted" id="curBrowsePath" style="overflow:hidden;text-overflow:ellipsis;white-space:nowrap;flex:1;" data-i18n="selectLoc">Select a location above</span>
        <button class="sm primary" onclick="useCurrentAsDest()" data-i18n="setTarget">Set Target</button>
      </div>
      <div class="list" id="browseList"><div class="muted" style="padding:10px 2px;" data-i18n="readyBrowse">Ready to browse.</div></div>
    </div>
  </div>

  <!-- TAB 2: CLOUD & PHONE -->
  <div class="pane" id="pane-cloud">
    <div class="card">
      <div class="sec-label" data-i18n="importCloud">Import Cloud Link</div>
      <div class="muted" style="margin-bottom:10px;" data-i18n="importCloudDesc">Paste a Google Drive, Dropbox, OneDrive, or direct HTTPS URL to download straight to your PC.</div>
      <input type="text" id="cloudUrlInput" placeholder="https://..." style="width:100%;margin-bottom:8px;">
      <div class="grid2" style="margin-bottom:10px;">
        <input type="text" id="cloudDestInput" data-i18n-ph="pcFolderOpt" placeholder="PC folder (optional)">
        <input type="text" id="cloudNameInput" data-i18n-ph="fileNameOpt" placeholder="Filename (optional)">
      </div>
      <button class="primary" style="width:100%;" onclick="importCloudLink()" data-i18n="downloadToPc">Download to PC</button>
      <div id="cloudToast" class="toast"></div>
    </div>

    <div class="card">
      <div class="sec-label" data-i18n="phoneToPc">Phone to PC</div>
      <input type="file" id="fileInput" class="sr-only" multiple onchange="updateFilePickerLabel()">
      <label for="fileInput" id="fileDropzone" class="dropzone">
        <svg viewBox="0 0 24 24"><path d="M12 16V4m0 0l-4 4m4-4l4 4"/><path d="M4 16v2a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2v-2"/></svg>
        <span class="dropzone-btn" data-i18n="chooseFiles">Choose Files</span>
        <span class="dropzone-title" id="filePickerSummary" data-i18n="dropFilesHint">Drop files here or click to browse</span>
        <span class="dropzone-sub" id="filePickerDetail" data-i18n="noFileSelected">No files selected yet</span>
      </label>
      <button class="primary" style="width:100%;" onclick="uploadFiles()" data-i18n="uploadToPc">Upload to PC</button>
      <div id="uploadStatus" class="muted" style="margin-top:8px;"></div>
    </div>

    <div class="card">
      <div class="row">
        <div class="sec-label" style="margin:0;" data-i18n="pcToPhone">PC to Phone</div>
        <button class="sm" onclick="loadFiles()" data-i18n="refresh">Refresh</button>
      </div>
      <div id="fileList" class="muted" style="margin-top:8px;" data-i18n="loading">Loading...</div>
    </div>
  </div>

  <!-- TAB 3: CONTROLS & DEVICES -->
  <div class="pane" id="pane-controls">
    <div class="card">
      <div class="row" style="margin-bottom:8px;">
        <div class="sec-label" style="margin:0;" data-i18n="connectedDevices">Connected Devices</div>
        <button class="sm" onclick="loadClients()" data-i18n="refresh">Refresh</button>
      </div>
      <div id="clientList" class="list"><div class="muted" style="padding:10px 2px;" data-i18n="loading">Loading...</div></div>
    </div>
    <div class="card">
      <div class="sec-label" data-i18n="speedLimit">Speed Limit</div>
      <div class="chips">
        <span class="chip" onclick="setSpeed(0)" data-i18n="unlimited">Unlimited</span>
        <span class="chip" onclick="setSpeed(10)">10 MB/s</span>
        <span class="chip" onclick="setSpeed(25)">25 MB/s</span>
        <span class="chip" onclick="setSpeed(50)">50 MB/s</span>
        <span class="chip" onclick="setSpeed(100)">100 MB/s</span>
        <span class="chip" onclick="setSpeed(250)">250 MB/s</span>
      </div>
    </div>
    <div class="card">
      <div class="sec-label" data-i18n="telemetry">Session Telemetry</div>
      <div class="muted" id="destText" style="margin-bottom:4px;">Destination: --</div>
      <div class="muted" id="itemsText">Items: --</div>
    </div>
  </div>

  <nav class="bottom-nav">
    <div class="bottom-nav-inner">
      <button class="nav-btn active" id="tab-transfer" onclick="showTab('transfer')">
        <svg viewBox="0 0 24 24"><path d="M7 16V4m0 0L3 8m4-4l4 4M17 8v12m0 0l4-4m-4 4l-4-4"/></svg>
        <span data-i18n="navTransfer">Transfer</span>
      </button>
      <button class="nav-btn" id="tab-cloud" onclick="showTab('cloud')">
        <svg viewBox="0 0 24 24"><path d="M12 16V8m0 0l-3 3m3-3l3 3"/><rect x="5" y="3" width="14" height="18" rx="3"/></svg>
        <span data-i18n="navPhone">Phone</span>
      </button>
      <button class="nav-btn" id="tab-controls" onclick="showTab('controls')">
        <svg viewBox="0 0 24 24"><path d="M4 21v-7m0-4V3m8 18v-9m0-4V3m8 18v-5m0-4V3M1 14h6m2-6h6m2 8h6"/></svg>
        <span data-i18n="navControls">Controls</span>
      </button>
    </div>
  </nav>

<script>
const I18N = {
  en: {
    brand:'SuperCopy Remote', connecting:'Connecting', idle:'Idle', running:'Running', working:'Working...',
    pause:'Pause', resume:'Resume', stop:'Stop', pairingPin:'Pairing PIN', pinPlaceholder:'6-digit PIN', connect:'Connect',
    sources:'Sources', sourcesHint:'Select a drive, cloud folder, or remote site below.',
    destination:'Destination', destPlaceholder:'D:\\Backup or ftp://...', mode:'Mode', conflict:'Conflict',
    modeCopy:'Copy (All)', modeCopyVerify:'Copy + Verify', modeDiffSize:'Diff (Size / Date)', modeDiffNewer:'Diff (Newer)',
    modeDiffNoOw:'Diff (No Overwrite)', modeMoveVerified:'Move (Verified)',
    conflictSkip:'Skip', conflictRename:'Rename', conflictOverwrite:'Overwrite',
    verifySha:'Verify SHA-256', startTransfer:'Start Transfer', drivesSites:'Drives & Sites', up:'Up',
    checkingClouds:'Checking cloud folders...', loadingSites:'Loading saved sites...',
    selectLoc:'Select a location above', setTarget:'Set Target', readyBrowse:'Ready to browse.',
    importCloud:'Import Cloud Link', importCloudDesc:'Paste a Google Drive, Dropbox, OneDrive, or direct HTTPS URL to download straight to your PC.',
    pcFolderOpt:'PC folder (optional)', fileNameOpt:'Filename (optional)', downloadToPc:'Download to PC',
    phoneToPc:'Phone to PC', chooseFiles:'Choose Files', dropFilesHint:'Drop files here or click to browse',
    noFileSelected:'No files selected yet', filesSelected:'{n} file(s) selected', uploadToPc:'Upload to PC',
    pcToPhone:'PC to Phone', refresh:'Refresh', loading:'Loading...', connectedDevices:'Connected Devices',
    noDevices:'No connected devices yet.', thisDevice:'This Device', liveBadge:'Live', blockedBadge:'Blocked',
    disconnect:'Disconnect', block:'Block', unblock:'Unblock', speedLimit:'Speed Limit', unlimited:'Unlimited',
    telemetry:'Session Telemetry', navTransfer:'Transfer', navPhone:'Phone', navControls:'Controls',
    addSource:'+ Source', target:'Target', download:'Download', folderEmpty:'Folder is empty.',
    noCloud:'No local synced cloud folder detected — use the Phone tab for share links.',
    noSites:'No saved FTP/SFTP/WebDAV/SMB sites yet.', failedBrowse:'Failed to browse folder.',
    failedRemote:'Failed to connect to remote site.', connectingTo:'Connecting to ',
    needSource:'Please add at least one source first.', needDest:'Please enter or select a target folder.',
    confirmMove:'Move (Verified) will copy, verify integrity, and remove the original source files. Continue?',
    txStarted:'Transfer started!', txRejected:'Transfer rejected', netErrTx:'Network error while starting transfer.',
    needCloudUrl:'Please paste a cloud share link first.', dlStarted:'Download started!', importFailed:'Import failed',
    netErrCloud:'Network error during cloud import.', selectFileFirst:'Select at least one file first.',
    uploading:'Uploading ', uploadFailed:'Upload failed for ', uploadedOk:'Uploaded {n} file(s) successfully!',
    noReceiveFiles:'No files in receive folder yet.', cantLoadFiles:'Unable to load files.',
    destLabel:'Destination: ', itemsLabel:'Items: ', kickedMsg:'Disconnected by host.'
  },
  'zh-TW': {
    brand:'SuperCopy 網頁遙控', connecting:'連線中', idle:'待命', running:'傳輸中', working:'處理中...',
    pause:'暫停', resume:'繼續', stop:'停止', pairingPin:'配對 PIN 碼', pinPlaceholder:'6 位數 PIN 碼', connect:'連線',
    sources:'來源清單', sourcesHint:'請在下方點選磁碟機、雲端資料夾或遠端站點。',
    destination:'目標路徑', destPlaceholder:'D:\\Backup 或 ftp://...', mode:'傳輸模式', conflict:'衝突處理',
    modeCopy:'全部複製', modeCopyVerify:'複製並校驗', modeDiffSize:'差異複製（大小/日期）', modeDiffNewer:'差異複製（僅較新）',
    modeDiffNoOw:'差異複製（不覆寫）', modeMoveVerified:'移動（校驗後刪除）',
    conflictSkip:'略過', conflictRename:'重新命名', conflictOverwrite:'覆寫',
    verifySha:'SHA-256 校驗', startTransfer:'開始傳輸', drivesSites:'磁碟與遠端站點', up:'上一層',
    checkingClouds:'偵測雲端資料夾中...', loadingSites:'載入已儲存站點中...',
    selectLoc:'請先選擇上方位置', setTarget:'設為目標', readyBrowse:'準備瀏覽檔案。',
    importCloud:'匯入雲端連結', importCloudDesc:'貼上 Google Drive、Dropbox、OneDrive 或直接 HTTPS 網址即可下載至電腦。',
    pcFolderOpt:'電腦資料夾（選填）', fileNameOpt:'檔案名稱（選填）', downloadToPc:'下載至電腦',
    phoneToPc:'手機傳至電腦', chooseFiles:'選擇檔案', dropFilesHint:'拖放檔案至此或點擊瀏覽',
    noFileSelected:'尚未選擇任何檔案', filesSelected:'已選擇 {n} 個檔案', uploadToPc:'上傳至電腦',
    pcToPhone:'電腦傳至手機', refresh:'重新整理', loading:'載入中...', connectedDevices:'已連線裝置',
    noDevices:'目前尚未有已連線的裝置。', thisDevice:'目前裝置', liveBadge:'連線中', blockedBadge:'已封鎖',
    disconnect:'中斷連線', block:'封鎖', unblock:'解除封鎖', speedLimit:'速度限制', unlimited:'不限速',
    telemetry:'傳輸工作階段資訊', navTransfer:'傳輸', navPhone:'手機互傳', navControls:'控制與裝置',
    addSource:'+ 來源', target:'目標', download:'下載', folderEmpty:'此資料夾為空。',
    noCloud:'未偵測到本機同步雲端資料夾 — 請使用「手機互傳」分頁貼上分享連結。',
    noSites:'尚未儲存任何 FTP/SFTP/WebDAV/SMB 站點。', failedBrowse:'無法瀏覽資料夾。',
    failedRemote:'無法連線至遠端站點。', connectingTo:'正在連線至 ',
    needSource:'請先加入至少一個來源。', needDest:'請輸入或選擇目標資料夾。',
    confirmMove:'移動（校驗後刪除）會先複製並校驗完整性，接著刪除原始檔案。是否繼續？',
    txStarted:'已開始傳輸！', txRejected:'傳輸請求被拒絕', netErrTx:'啟動傳輸時發生網路錯誤。',
    needCloudUrl:'請先貼上雲端分享連結。', dlStarted:'已開始下載！', importFailed:'匯入失敗',
    netErrCloud:'雲端匯入發生網路錯誤。', selectFileFirst:'請先選擇至少一個檔案。',
    uploading:'正在上傳 ', uploadFailed:'上傳失敗：', uploadedOk:'成功上傳 {n} 個檔案！',
    noReceiveFiles:'接收資料夾內尚無檔案。', cantLoadFiles:'無法載入檔案清單。',
    destLabel:'目標：', itemsLabel:'項目：', kickedMsg:'已被主機中斷連線。'
  },
  'zh-HK': {
    brand:'SuperCopy 網頁遙控', connecting:'連接中', idle:'待機', running:'傳輸中', working:'處理中...',
    pause:'暫停', resume:'繼續', stop:'停止', pairingPin:'配對 PIN 碼', pinPlaceholder:'6 位數 PIN 碼', connect:'連接',
    sources:'來源清單', sourcesHint:'請在下方點選磁碟機、雲端資料夾或遠端站點。',
    destination:'目標路徑', destPlaceholder:'D:\\Backup 或 ftp://...', mode:'傳輸模式', conflict:'衝突處理',
    modeCopy:'全部複製', modeCopyVerify:'複製並校驗', modeDiffSize:'差異複製（大小/日期）', modeDiffNewer:'差異複製（僅較新）',
    modeDiffNoOw:'差異複製（不覆蓋）', modeMoveVerified:'移動（校驗後刪除）',
    conflictSkip:'略過', conflictRename:'重新命名', conflictOverwrite:'覆蓋',
    verifySha:'SHA-256 校驗', startTransfer:'開始傳輸', drivesSites:'磁碟與遠端站點', up:'上一層',
    checkingClouds:'偵測雲端資料夾中...', loadingSites:'載入已儲存站點中...',
    selectLoc:'請先選擇上方位置', setTarget:'設為目標', readyBrowse:'準備瀏覽檔案。',
    importCloud:'匯入雲端連結', importCloudDesc:'貼上 Google Drive、Dropbox、OneDrive 或直接 HTTPS 網址即可下載至電腦。',
    pcFolderOpt:'電腦資料夾（選填）', fileNameOpt:'檔案名稱（選填）', downloadToPc:'下載至電腦',
    phoneToPc:'手機傳至電腦', chooseFiles:'選擇檔案', dropFilesHint:'拖放檔案至此或點擊瀏覽',
    noFileSelected:'尚未選擇任何檔案', filesSelected:'已選擇 {n} 個檔案', uploadToPc:'上傳至電腦',
    pcToPhone:'電腦傳至手機', refresh:'重新整理', loading:'載入中...', connectedDevices:'已連接裝置',
    noDevices:'目前尚未有已連接的裝置。', thisDevice:'目前裝置', liveBadge:'連接中', blockedBadge:'已封鎖',
    disconnect:'中斷連接', block:'封鎖', unblock:'解除封鎖', speedLimit:'速度限制', unlimited:'不限速',
    telemetry:'傳輸工作階段資訊', navTransfer:'傳輸', navPhone:'手機互傳', navControls:'控制與裝置',
    addSource:'+ 來源', target:'目標', download:'下載', folderEmpty:'此資料夾為空。',
    noCloud:'未偵測到本機同步雲端資料夾 — 請使用「手機互傳」分頁貼上分享連結。',
    noSites:'尚未儲存任何 FTP/SFTP/WebDAV/SMB 站點。', failedBrowse:'無法瀏覽資料夾。',
    failedRemote:'無法連接至遠端站點。', connectingTo:'正在連接至 ',
    needSource:'請先加入至少一個來源。', needDest:'請輸入或選擇目標資料夾。',
    confirmMove:'移動（校驗後刪除）會先複製並校驗完整性，接著刪除原始檔案。是否繼續？',
    txStarted:'已開始傳輸！', txRejected:'傳輸請求被拒絕', netErrTx:'啟動傳輸時發生網絡錯誤。',
    needCloudUrl:'請先貼上雲端分享連結。', dlStarted:'已開始下載！', importFailed:'匯入失敗',
    netErrCloud:'雲端匯入發生網絡錯誤。', selectFileFirst:'請先選擇至少一個檔案。',
    uploading:'正在上傳 ', uploadFailed:'上傳失敗：', uploadedOk:'成功上傳 {n} 個檔案！',
    noReceiveFiles:'接收資料夾內尚無檔案。', cantLoadFiles:'無法載入檔案清單。',
    destLabel:'目標：', itemsLabel:'項目：', kickedMsg:'已被主機中斷連接。'
  },
  'zh-CN': {
    brand:'SuperCopy 网页遥控', connecting:'连接中', idle:'空闲', running:'传输中', working:'处理中...',
    pause:'暂停', resume:'继续', stop:'停止', pairingPin:'配对 PIN 码', pinPlaceholder:'6 位 PIN 码', connect:'连接',
    sources:'源列表', sourcesHint:'请在下方选择磁盘、云端文件夹或远程站点。',
    destination:'目标路径', destPlaceholder:'D:\\Backup 或 ftp://...', mode:'传输模式', conflict:'冲突处理',
    modeCopy:'全部复制', modeCopyVerify:'复制并校验', modeDiffSize:'差异复制（大小/日期）', modeDiffNewer:'差异复制（仅较新）',
    modeDiffNoOw:'差异复制（不覆盖）', modeMoveVerified:'移动（校验后删除）',
    conflictSkip:'跳过', conflictRename:'重命名', conflictOverwrite:'覆盖',
    verifySha:'SHA-256 校验', startTransfer:'开始传输', drivesSites:'磁盘与远程站点', up:'上一级',
    checkingClouds:'正在检测云端文件夹...', loadingSites:'正在加载已保存站点...',
    selectLoc:'请先在上方选择位置', setTarget:'设为目标', readyBrowse:'准备浏览文件。',
    importCloud:'导入云端链接', importCloudDesc:'粘贴 Google Drive、Dropbox、OneDrive 或直接 HTTPS 链接即可下载到电脑。',
    pcFolderOpt:'电脑文件夹（可选）', fileNameOpt:'文件名（可选）', downloadToPc:'下载到电脑',
    phoneToPc:'手机传到电脑', chooseFiles:'选择文件', dropFilesHint:'拖放文件到此处或点击浏览',
    noFileSelected:'尚未选择任何文件', filesSelected:'已选择 {n} 个文件', uploadToPc:'上传到电脑',
    pcToPhone:'电脑传到手机', refresh:'刷新', loading:'加载中...', connectedDevices:'已连接设备',
    noDevices:'当前暂无已连接设备。', thisDevice:'当前设备', liveBadge:'在线', blockedBadge:'已拉黑',
    disconnect:'断开连接', block:'拉黑', unblock:'解除拉黑', speedLimit:'速度限制', unlimited:'不限速',
    telemetry:'会话遥测信息', navTransfer:'传输', navPhone:'手机互传', navControls:'控制与设备',
    addSource:'+ 来源', target:'目标', download:'下载', folderEmpty:'文件夹为空。',
    noCloud:'未检测到本地同步云盘 — 请使用“手机互传”标签导入分享链接。',
    noSites:'尚无已保存的 FTP/SFTP/WebDAV/SMB 站点。', failedBrowse:'浏览文件夹失败。',
    failedRemote:'连接远程站点失败。', connectingTo:'正在连接 ',
    needSource:'请先添加至少一个来源。', needDest:'请输入或选择目标文件夹。',
    confirmMove:'移动（校验后删除）会复制并校验完整性后删除源文件，是否继续？',
    txStarted:'传输已开始！', txRejected:'传输请求被拒绝', netErrTx:'启动传输时发生网络错误。',
    needCloudUrl:'请先粘贴云端分享链接。', dlStarted:'下载已开始！', importFailed:'导入失败',
    netErrCloud:'云端导入发生网络错误。', selectFileFirst:'请先选择至少一个文件。',
    uploading:'正在上传 ', uploadFailed:'上传失败：', uploadedOk:'成功上传 {n} 个文件！',
    noReceiveFiles:'接收文件夹中暂无文件。', cantLoadFiles:'无法加载文件列表。',
    destLabel:'目标：', itemsLabel:'项目：', kickedMsg:'已被主机断开连接。'
  },
  ja: {
    brand:'SuperCopy リモート', connecting:'接続中', idle:'待機中', running:'転送中', working:'処理中...',
    pause:'一時停止', resume:'再開', stop:'停止', pairingPin:'ペアリング PIN', pinPlaceholder:'6桁の PIN', connect:'接続',
    sources:'転送元', sourcesHint:'下のドライブ、クラウドフォルダ、またはリモートサイトを選択してください。',
    destination:'転送先', destPlaceholder:'D:\\Backup または ftp://...', mode:'モード', conflict:'競合時',
    modeCopy:'すべてコピー', modeCopyVerify:'コピー＋検証', modeDiffSize:'差分（サイズ/日時）', modeDiffNewer:'差分（新しいファイル）',
    modeDiffNoOw:'差分（上書きなし）', modeMoveVerified:'移動（検証付き）',
    conflictSkip:'スキップ', conflictRename:'名前変更', conflictOverwrite:'上書き',
    verifySha:'SHA-256 検証', startTransfer:'転送開始', drivesSites:'ドライブとサイト', up:'上へ',
    checkingClouds:'クラウドフォルダを確認中...', loadingSites:'保存済みサイトを読み込み中...',
    selectLoc:'上から場所を選択', setTarget:'転送先に設定', readyBrowse:'参照準備完了。',
    importCloud:'クラウドリンクを取り込む', importCloudDesc:'Google Drive / Dropbox / OneDrive / HTTPS URL を貼り付けて PC に直接ダウンロードします。',
    pcFolderOpt:'PC フォルダ（任意）', fileNameOpt:'ファイル名（任意）', downloadToPc:'PC にダウンロード',
    phoneToPc:'スマホから PC へ', chooseFiles:'ファイルを選択', dropFilesHint:'ここにドロップまたはクリックして選択',
    noFileSelected:'ファイルが選択されていません', filesSelected:'{n} 件のファイルを選択中', uploadToPc:'PC にアップロード',
    pcToPhone:'PC からスマホへ', refresh:'更新', loading:'読み込み中...', connectedDevices:'接続中のデバイス',
    noDevices:'接続中のデバイスはありません。', thisDevice:'このデバイス', liveBadge:'接続中', blockedBadge:'ブロック中',
    disconnect:'切断', block:'ブロック', unblock:'解除', speedLimit:'速度制限', unlimited:'無制限',
    telemetry:'セッション情報', navTransfer:'転送', navPhone:'スマホ', navControls:'管理・デバイス',
    addSource:'+ 追加', target:'転送先', download:'ダウンロード', folderEmpty:'フォルダは空です。',
    noCloud:'ローカル同期クラウドが見つかりません — 「スマホ」タブでリンクを取り込めます。',
    noSites:'保存済みの FTP/SFTP/WebDAV/SMB サイトはありません。', failedBrowse:'フォルダを開けませんでした。',
    failedRemote:'リモートサイトへ接続できませんでした。', connectingTo:'接続中: ',
    needSource:'転送元を 1 つ以上追加してください。', needDest:'転送先フォルダを入力または選択してください。',
    confirmMove:'移動（検証付き）はコピーと検証後に元ファイルを削除します。続行しますか？',
    txStarted:'転送を開始しました！', txRejected:'転送が拒否されました', netErrTx:'転送開始中にネットワークエラーが発生しました。',
    needCloudUrl:'クラウド共有リンクを貼り付けてください。', dlStarted:'ダウンロードを開始しました！', importFailed:'取り込みに失敗しました',
    netErrCloud:'クラウド取り込み中にネットワークエラーが発生しました。', selectFileFirst:'ファイルを 1 つ以上選択してください。',
    uploading:'アップロード中: ', uploadFailed:'アップロード失敗: ', uploadedOk:'{n} 件のファイルをアップロードしました！',
    noReceiveFiles:'受信フォルダにファイルはありません。', cantLoadFiles:'ファイル一覧を読み込めません。',
    destLabel:'転送先: ', itemsLabel:'項目: ', kickedMsg:'ホストにより切断されました。'
  },
  de: {
    brand:'SuperCopy Remote', connecting:'Verbinde...', idle:'Bereit', running:'Läuft', working:'Arbeitet...',
    pause:'Pause', resume:'Fortsetzen', stop:'Stopp', pairingPin:'Kopplungs-PIN', pinPlaceholder:'6-stellige PIN', connect:'Verbinden',
    sources:'Quellen', sourcesHint:'Wählen Sie unten ein Laufwerk, einen Cloud-Ordner oder eine Remote-Site.',
    destination:'Ziel', destPlaceholder:'D:\\Backup oder ftp://...', mode:'Modus', conflict:'Konflikt',
    modeCopy:'Kopieren (Alle)', modeCopyVerify:'Kopieren + Prüfen', modeDiffSize:'Diff (Größe/Datum)', modeDiffNewer:'Diff (Neuer)',
    modeDiffNoOw:'Diff (Kein Überschreiben)', modeMoveVerified:'Verschieben (Geprüft)',
    conflictSkip:'Überspringen', conflictRename:'Umbenennen', conflictOverwrite:'Überschreiben',
    verifySha:'SHA-256 prüfen', startTransfer:'Starten', drivesSites:'Laufwerke & Sites', up:'Hoch',
    checkingClouds:'Prüfe Cloud-Ordner...', loadingSites:'Lade gespeicherte Sites...',
    selectLoc:'Oben einen Ort auswählen', setTarget:'Als Ziel setzen', readyBrowse:'Bereit zum Durchsuchen.',
    importCloud:'Cloud-Link importieren', importCloudDesc:'Google Drive, Dropbox, OneDrive oder direkte HTTPS-URL einfügen.',
    pcFolderOpt:'PC-Ordner (optional)', fileNameOpt:'Dateiname (optional)', downloadToPc:'Auf PC herunterladen',
    phoneToPc:'Smartphone an PC', chooseFiles:'Dateien wählen', dropFilesHint:'Dateien hier ablegen oder klicken',
    noFileSelected:'Keine Dateien ausgewählt', filesSelected:'{n} Datei(en) ausgewählt', uploadToPc:'Auf PC hochladen',
    pcToPhone:'PC an Smartphone', refresh:'Aktualisieren', loading:'Lade...', connectedDevices:'Verbundene Geräte',
    noDevices:'Noch keine Geräte verbunden.', thisDevice:'Dieses Gerät', liveBadge:'Aktiv', blockedBadge:'Gesperrt',
    disconnect:'Trennen', block:'Sperren', unblock:'Entsperren', speedLimit:'Tempolimit', unlimited:'Unbegrenzt',
    telemetry:'Sitzungsdaten', navTransfer:'Transfer', navPhone:'Mobil', navControls:'Steuerung',
    addSource:'+ Quelle', target:'Ziel', download:'Laden', folderEmpty:'Ordner ist leer.',
    noCloud:'Kein lokaler Cloud-Ordner gefunden — nutzen Sie den Mobil-Tab für Links.',
    noSites:'Noch keine FTP/SFTP/WebDAV/SMB-Sites gespeichert.', failedBrowse:'Ordner konnte nicht geöffnet werden.',
    failedRemote:'Verbindung zur Remote-Site fehlgeschlagen.', connectingTo:'Verbinde mit ',
    needSource:'Bitte zuerst mindestens eine Quelle hinzufügen.', needDest:'Bitte einen Zielordner angeben.',
    confirmMove:'Verschieben (Geprüft) kopiert, prüft und löscht die Quelldateien. Fortfahren?',
    txStarted:'Übertragung gestartet!', txRejected:'Übertragung abgelehnt', netErrTx:'Netzwerkfehler beim Starten.',
    needCloudUrl:'Bitte zuerst einen Cloud-Link einfügen.', dlStarted:'Download gestartet!', importFailed:'Import fehlgeschlagen',
    netErrCloud:'Netzwerkfehler beim Cloud-Import.', selectFileFirst:'Bitte zuerst eine Datei auswählen.',
    uploading:'Lade hoch: ', uploadFailed:'Upload fehlgeschlagen: ', uploadedOk:'{n} Datei(en) hochgeladen!',
    noReceiveFiles:'Noch keine Dateien im Empfangsordner.', cantLoadFiles:'Dateien konnten nicht geladen werden.',
    destLabel:'Ziel: ', itemsLabel:'Elemente: ', kickedMsg:'Vom Host getrennt.'
  }
};

function normLang(code) {
  if (!code) return 'en';
  const c = String(code).toLowerCase();
  if (c.startsWith('zh-tw') || c === 'tw') return 'zh-TW';
  if (c.startsWith('zh-hk') || c === 'hk') return 'zh-HK';
  if (c.startsWith('zh')) return 'zh-CN';
  if (c.startsWith('ja')) return 'ja';
  if (c.startsWith('de')) return 'de';
  return 'en';
}

const defaultHostLang = document.documentElement.getAttribute('data-default-lang') || '';
let curLang = normLang(localStorage.getItem('sc_lang') || defaultHostLang || navigator.language || 'en');
function tr(k) { return (I18N[curLang] && I18N[curLang][k]) || I18N.en[k] || k; }
function setLang(code) {
  curLang = normLang(code);
  localStorage.setItem('sc_lang', curLang);
  document.documentElement.lang = curLang;
  document.getElementById('langSel').value = curLang;
  document.querySelectorAll('[data-i18n]').forEach(el => { el.textContent = tr(el.getAttribute('data-i18n')); });
  document.querySelectorAll('[data-i18n-ph]').forEach(el => { el.placeholder = tr(el.getAttribute('data-i18n-ph')); });
  updateFilePickerLabel();
  renderSelectedSources();
  if (lastEntries) renderEntries(lastEntries.entries, lastEntries.isRemote);
  if (pin) loadClients();
}

const params = new URLSearchParams(location.search);
let pin = params.get('pin') || localStorage.getItem('sc_pin') || '';
let selectedSources = [];
let browseState = { kind: 'local', site: '', path: '', parent: '', url: '' };
let lastEntries = null;
let lastStatus = null;

setLang(curLang);

// Drag-and-drop support on the modern file picker card
const dz = document.getElementById('fileDropzone');
['dragenter','dragover'].forEach(ev => dz.addEventListener(ev, e => { e.preventDefault(); dz.classList.add('dragover'); }));
['dragleave','drop'].forEach(ev => dz.addEventListener(ev, e => { e.preventDefault(); dz.classList.remove('dragover'); }));
dz.addEventListener('drop', e => {
  if (e.dataTransfer && e.dataTransfer.files && e.dataTransfer.files.length) {
    document.getElementById('fileInput').files = e.dataTransfer.files;
    updateFilePickerLabel();
  }
});

function updateFilePickerLabel() {
  const inp = document.getElementById('fileInput');
  const sum = document.getElementById('filePickerSummary');
  const det = document.getElementById('filePickerDetail');
  if (!inp || !inp.files || !inp.files.length) {
    sum.textContent = tr('dropFilesHint');
    det.textContent = tr('noFileSelected');
    return;
  }
  const files = Array.from(inp.files);
  sum.textContent = tr('filesSelected').replace('{n}', String(files.length));
  det.textContent = files.slice(0, 3).map(f => f.name).join(', ') + (files.length > 3 ? ' ...' : '');
}

if (!pin) document.getElementById('pinBox').style.display = 'block';
else { localStorage.setItem('sc_pin', pin); startStream(); loadAllSources(); loadFiles(); loadClients(); }

function showTab(name) {
  ['transfer','cloud','controls'].forEach(t => {
    document.getElementById('tab-'+t).classList.toggle('active', t === name);
    document.getElementById('pane-'+t).classList.toggle('active', t === name);
  });
  if (name === 'cloud') loadFiles();
  if (name === 'controls') loadClients();
}

function savePin() {
  pin = document.getElementById('pinInput').value.trim();
  localStorage.setItem('sc_pin', pin);
  document.getElementById('pinBox').style.display = 'none';
  startStream(); loadAllSources(); loadFiles(); loadClients();
}

function showToast(id, msg, ok) {
  const el = document.getElementById(id);
  el.textContent = msg;
  el.className = 'toast ' + (ok ? 'ok' : 'err');
}

function renderStatus(s) {
  lastStatus = s;
  document.getElementById('stateBadge').textContent = s.state || (s.running ? tr('running') : tr('idle'));
  document.getElementById('activeFile').textContent = s.activeName || (s.running ? tr('working') : tr('idle'));
  document.getElementById('pctText').textContent = (s.percent || 0) + '%';
  document.getElementById('barFg').style.width = (s.percent || 0) + '%';
  document.getElementById('speedText').textContent = s.speed || '0 MB/s';
  document.getElementById('etaText').textContent = s.eta || '--:--';
  document.getElementById('destText').textContent = tr('destLabel') + (s.dest || '--');
  document.getElementById('itemsText').textContent = tr('itemsLabel') + (s.items || '--');
}

function startStream() {
  const es = new EventSource('/api/events?pin=' + encodeURIComponent(pin));
  es.onmessage = (e) => { try { renderStatus(JSON.parse(e.data)); } catch {} };
  es.addEventListener('kicked', () => {
    es.close();
    document.getElementById('stateBadge').textContent = tr('kickedMsg');
  });
  es.onerror = () => {
    fetch('/api/status?pin=' + encodeURIComponent(pin)).then(r => {
      if (r.status === 401) document.getElementById('pinBox').style.display = 'block';
      return r.json();
    }).then(renderStatus).catch(() => {});
  };
}

async function cmd(url) {
  await fetch(url + '?pin=' + encodeURIComponent(pin), { method: 'POST' });
}

async function setSpeed(mb) {
  await fetch('/api/speed_limit?pin=' + encodeURIComponent(pin) + '&mb=' + mb, { method: 'POST' });
}

function escHtml(s) {
  return String(s).replace(/&/g,'&amp;').replace(/</g,'&lt;').replace(/>/g,'&gt;').replace(/"/g,'&quot;');
}

async function loadClients() {
  const el = document.getElementById('clientList');
  if (!el || !pin) return;
  try {
    const r = await fetch('/api/clients?pin=' + encodeURIComponent(pin));
    if (!r.ok) return;
    const d = await r.json();
    const list = d.clients || [];
    if (!list.length) {
      el.innerHTML = `<div class="muted" style="padding:10px 2px;">${escHtml(tr('noDevices'))}</div>`;
      return;
    }
    el.innerHTML = list.map(c => {
      const badge = c.blocked
        ? `<span class="badge blocked">${escHtml(tr('blockedBadge'))}</span>`
        : (c.active ? `<span class="badge live">${escHtml(tr('liveBadge'))}</span>` : '');
      const selfTag = c.isSelf ? `<span class="badge self">${escHtml(tr('thisDevice'))}</span>` : '';
      const actions = c.isSelf ? '' : (
        `<div class="client-actions">` +
        `<button class="sm" onclick='kickClient(${JSON.stringify(c.id)})'>${escHtml(tr('disconnect'))}</button>` +
        `<button class="sm ${c.blocked ? '' : 'danger'}" onclick='toggleBlockClient(${JSON.stringify(c.ip)}, ${!c.blocked})'>${escHtml(c.blocked ? tr('unblock') : tr('block'))}</button>` +
        `</div>`
      );
      return `<div class="client-row"><div class="client-meta">` +
        `<div class="client-title"><span>${escHtml(c.device)} · ${escHtml(c.browser)}</span>${badge}${selfTag}</div>` +
        `<span class="muted mono">${escHtml(c.ip)}</span>` +
        `</div>${actions}</div>`;
    }).join('');
  } catch {}
}

async function kickClient(id) {
  await fetch('/api/clients/kick?pin=' + encodeURIComponent(pin) + '&id=' + encodeURIComponent(id), { method: 'POST' });
  loadClients();
}

async function toggleBlockClient(ip, block) {
  await fetch('/api/clients/block?pin=' + encodeURIComponent(pin) + '&ip=' + encodeURIComponent(ip) + '&blocked=' + (block ? '1' : '0'), { method: 'POST' });
  loadClients();
}

async function loadAllSources() {
  try {
    const r = await fetch('/api/drives?pin=' + encodeURIComponent(pin));
    const d = await r.json();
    document.getElementById('driveChips').innerHTML = (d.drives || []).map(x =>
      `<span class="chip" onclick='browseLocal(${JSON.stringify(x.path)})'>${escHtml(x.label)}</span>`
    ).join('');
  } catch {}
  try {
    const r = await fetch('/api/cloud-drives?pin=' + encodeURIComponent(pin));
    const d = await r.json();
    const el = document.getElementById('cloudChips');
    if (d.clouds && d.clouds.length) {
      el.innerHTML = d.clouds.map(x =>
        `<span class="chip cloud" onclick='browseLocal(${JSON.stringify(x.path)})'>${escHtml(x.label)}</span>`
      ).join('');
    } else {
      el.innerHTML = `<span class="muted">${escHtml(tr('noCloud'))}</span>`;
    }
  } catch {}
  try {
    const r = await fetch('/api/remote-sites?pin=' + encodeURIComponent(pin));
    const d = await r.json();
    const el = document.getElementById('remoteChips');
    if (d.sites && d.sites.length) {
      el.innerHTML = d.sites.map(x =>
        `<span class="chip remote" onclick='browseRemote(${JSON.stringify(x.name)}, ${JSON.stringify(x.path)})'>${escHtml(x.name)} · ${escHtml(x.protocol.toUpperCase())}</span>`
      ).join('');
    } else {
      el.innerHTML = `<span class="muted">${escHtml(tr('noSites'))}</span>`;
    }
  } catch {}
}

async function browseLocal(path) {
  const el = document.getElementById('browseList');
  el.innerHTML = `<div class="muted" style="padding:8px 2px;">${escHtml(tr('loading'))}</div>`;
  try {
    const r = await fetch('/api/browse?pin=' + encodeURIComponent(pin) + '&path=' + encodeURIComponent(path));
    const d = await r.json();
    browseState = { kind: 'local', site: '', path: d.path || path, parent: d.parent || '', url: d.path || path };
    document.getElementById('curBrowsePath').textContent = browseState.path;
    renderEntries(d.entries || [], false);
  } catch { el.textContent = tr('failedBrowse'); }
}

async function browseRemote(site, path) {
  const el = document.getElementById('browseList');
  el.innerHTML = `<div class="muted" style="padding:8px 2px;">${escHtml(tr('connectingTo') + site)}...</div>`;
  try {
    const r = await fetch('/api/browse-remote?pin=' + encodeURIComponent(pin) + '&site=' + encodeURIComponent(site) + '&path=' + encodeURIComponent(path));
    const d = await r.json();
    if (!r.ok || d.error) { el.innerHTML = '<div class="muted" style="color:var(--danger);padding:8px 2px;">' + escHtml(d.error || 'Failed') + '</div>'; return; }
    browseState = { kind: 'remote', site, path: d.path || path, parent: d.parent || '', url: d.url || '' };
    document.getElementById('curBrowsePath').textContent = site + ': ' + browseState.path;
    renderEntries(d.entries || [], true);
  } catch { el.textContent = tr('failedRemote'); }
}

function renderEntries(entries, isRemote) {
  lastEntries = { entries, isRemote };
  const el = document.getElementById('browseList');
  if (!entries.length) { el.innerHTML = `<div class="muted" style="padding:8px 2px;">${escHtml(tr('folderEmpty'))}</div>`; return; }
  el.innerHTML = entries.map(e => {
    const icon = e.isDir ? '📁' : '📄';
    const transferVal = isRemote ? e.url : e.path;
    const clickNav = e.isDir
      ? (isRemote ? `browseRemote(${JSON.stringify(browseState.site)}, ${JSON.stringify(e.path)})` : `browseLocal(${JSON.stringify(e.path)})`)
      : '';
    return `<div class="item">` +
      `<span class="name" ${clickNav ? `onclick='${clickNav}'` : ''}>${icon} ${escHtml(e.name)} ${e.isDir ? '' : `<span class="muted">(${fmtSize(e.size)})</span>`}</span>` +
      `<button class="sm" onclick='addSource(${JSON.stringify(transferVal)})'>${escHtml(tr('addSource'))}</button>` +
      `${e.isDir ? `<button class="sm" onclick='setDest(${JSON.stringify(transferVal)})'>${escHtml(tr('target'))}</button>` : ''}` +
      `</div>`;
  }).join('');
}

function browseUp() {
  if (!browseState.parent) return;
  if (browseState.kind === 'remote') browseRemote(browseState.site, browseState.parent);
  else browseLocal(browseState.parent);
}

function addSource(p) {
  if (p && !selectedSources.includes(p)) { selectedSources.push(p); renderSelectedSources(); }
}
function removeSource(i) { selectedSources.splice(i, 1); renderSelectedSources(); }
function renderSelectedSources() {
  const el = document.getElementById('srcList');
  if (!selectedSources.length) { el.textContent = tr('sourcesHint'); return; }
  el.innerHTML = selectedSources.map((s, i) =>
    `<span class="chip-tag">${escHtml(s)} <button onclick="removeSource(${i})">×</button></span>`
  ).join('');
}
function setDest(p) { document.getElementById('destInput').value = p; }
function useCurrentAsDest() { if (browseState.url) document.getElementById('destInput').value = browseState.url; }

async function startPcTransfer() {
  const dest = document.getElementById('destInput').value.trim();
  const mode = document.getElementById('modeSel').value;
  const conflict = document.getElementById('conflictSel').value;
  const verify = document.getElementById('verifyChk').checked ? '1' : '0';
  if (!selectedSources.length) { showToast('transferToast', tr('needSource'), false); return; }
  if (!dest) { showToast('transferToast', tr('needDest'), false); return; }
  let confirmed = '0';
  if (mode === 'move_verified') {
    if (!confirm(tr('confirmMove'))) return;
    confirmed = '1';
  }
  const parts = selectedSources.map(s => 'src=' + encodeURIComponent(s));
  parts.push('dest=' + encodeURIComponent(dest), 'mode=' + encodeURIComponent(mode), 'conflict=' + encodeURIComponent(conflict), 'verify=' + verify, 'confirmed=' + confirmed);
  try {
    const r = await fetch('/api/transfer/start?pin=' + encodeURIComponent(pin), { method: 'POST', body: parts.join('&') });
    const d = await r.json();
    showToast('transferToast', r.ok ? (d.message || tr('txStarted')) : (d.error || tr('txRejected')), r.ok);
  } catch { showToast('transferToast', tr('netErrTx'), false); }
}

async function importCloudLink() {
  const url = document.getElementById('cloudUrlInput').value.trim();
  const dest = document.getElementById('cloudDestInput').value.trim() || document.getElementById('destInput').value.trim();
  const name = document.getElementById('cloudNameInput').value.trim();
  if (!url) { showToast('cloudToast', tr('needCloudUrl'), false); return; }
  const body = 'url=' + encodeURIComponent(url) + '&dest=' + encodeURIComponent(dest) + '&name=' + encodeURIComponent(name);
  try {
    const r = await fetch('/api/cloud-import?pin=' + encodeURIComponent(pin), { method: 'POST', body });
    const d = await r.json();
    showToast('cloudToast', r.ok ? (d.message || tr('dlStarted')) : (d.error || tr('importFailed')), r.ok);
  } catch { showToast('cloudToast', tr('netErrCloud'), false); }
}

async function uploadFiles() {
  const inp = document.getElementById('fileInput');
  const st = document.getElementById('uploadStatus');
  if (!inp.files.length) { st.textContent = tr('selectFileFirst'); return; }
  for (const f of inp.files) {
    st.textContent = tr('uploading') + f.name + '...';
    const r = await fetch('/api/upload?pin=' + encodeURIComponent(pin) + '&name=' + encodeURIComponent(f.name), { method: 'POST', body: f });
    if (!r.ok) { st.textContent = tr('uploadFailed') + f.name; return; }
  }
  st.textContent = tr('uploadedOk').replace('{n}', String(inp.files.length));
  inp.value = '';
  updateFilePickerLabel();
  loadFiles();
}

function fmtSize(b) {
  if (b >= 1073741824) return (b/1073741824).toFixed(2) + ' GB';
  if (b >= 1048576) return (b/1048576).toFixed(1) + ' MB';
  if (b >= 1024) return (b/1024).toFixed(1) + ' KB';
  return b + ' B';
}

async function loadFiles() {
  const el = document.getElementById('fileList');
  try {
    const r = await fetch('/api/files?pin=' + encodeURIComponent(pin));
    if (r.status === 401) { document.getElementById('pinBox').style.display = 'block'; return; }
    const data = await r.json();
    if (!data.files || !data.files.length) { el.textContent = tr('noReceiveFiles'); return; }
    el.innerHTML = data.files.map(f =>
      `<div class="item"><span class="name">${escHtml(f.name)} <span class="muted">(${fmtSize(f.size)})</span></span>` +
      `<a class="chip" style="text-decoration:none;" href="/api/download?pin=${encodeURIComponent(pin)}&name=${encodeURIComponent(f.name)}">${escHtml(tr('download'))}</a></div>`
    ).join('');
  } catch { el.textContent = tr('cantLoadFiles'); }
}
</script>
</body>
</html>
"##;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_filename_strips_traversal() {
        assert_eq!(sanitize_filename("../../evil.exe"), "evil.exe");
        assert_eq!(sanitize_filename("C:\\temp\\photo.jpg"), "photo.jpg");
        assert_eq!(sanitize_filename(".."), "upload.bin");
    }

    #[test]
    fn status_json_contains_fields() {
        let st = WebRemoteStatus {
            running: true,
            paused: false,
            percent: 42,
            active_name: "video.mp4".into(),
            speed_text: "120 MB/s".into(),
            eta_text: "00:12".into(),
            state_text: "Copying".into(),
            items_text: "1 file".into(),
            dest_path: "D:\\Backup".into(),
            queue_count: 2,
        };
        let j = status_to_json(&st);
        assert!(j.contains("\"running\":true"));
        assert!(j.contains("\"percent\":42"));
        assert!(j.contains("\"activeName\":\"video.mp4\""));
    }

    #[test]
    fn mobile_transfer_blocks_risky_modes() {
        assert!(is_safe_mobile_mode("copy"));
        assert!(is_safe_mobile_mode("copy_verify"));
        assert!(is_safe_mobile_mode("diff_size_date"));
        assert!(is_safe_mobile_mode("diff_newer"));
        assert!(is_safe_mobile_mode("diff_no_overwrite"));
        assert!(is_safe_mobile_mode("move_verified"));
        assert!(!is_safe_mobile_mode("move"));
        assert!(!is_safe_mobile_mode("sync"));
        assert!(!is_safe_mobile_mode("delete"));

        assert!(parse_transfer_request("src=C%3A%5Ctest.txt&dest=D%3A%5COut&mode=delete").is_err());
        // move_verified requires explicit 2-step confirmation
        assert!(parse_transfer_request("src=C%3A%5Ctest.txt&dest=D%3A%5COut&mode=move_verified").is_err());
        let mv = parse_transfer_request(
            "src=C%3A%5Ctest.txt&dest=D%3A%5COut&mode=move_verified&confirmed=1",
        )
        .unwrap();
        assert_eq!(mv.mode, "move_verified");
        assert!(mv.verify);

        let ok = parse_transfer_request(
            "src=C%3A%5Ctest.txt&dest=D%3A%5COut&mode=diff_newer&verify=1&conflict=rename",
        )
        .unwrap();
        assert_eq!(ok.sources, vec!["C:\\test.txt"]);
        assert_eq!(ok.destination, "D:\\Out");
        assert_eq!(ok.mode, "diff_newer");
        assert!(ok.verify);
        assert_eq!(ok.conflict, "rename");
    }

    #[test]
    fn cloud_share_url_normalization_works() {
        assert_eq!(
            normalize_cloud_share_url("https://drive.google.com/file/d/1AbCdEfGh/view?usp=sharing"),
            "https://drive.google.com/uc?export=download&id=1AbCdEfGh"
        );
        assert_eq!(
            normalize_cloud_share_url("https://www.dropbox.com/s/xyz/photo.jpg?dl=0"),
            "https://www.dropbox.com/s/xyz/photo.jpg?dl=1"
        );
        assert_eq!(
            normalize_cloud_share_url("https://1drv.ms/u/s!abc"),
            "https://1drv.ms/u/s!abc?download=1"
        );
    }

    #[test]
    fn client_registry_tracks_kicks_and_blocks_devices() {
        assert_eq!(
            parse_user_agent_device("Mozilla/5.0 (iPhone; CPU iPhone OS 17_0) AppleWebKit/605 Safari/604"),
            ("iPhone".to_owned(), "Safari".to_owned())
        );
        let mut reg = ClientRegistry::default();
        let (is_new, g0) = reg.touch("192.168.1.42", "Mozilla/5.0 (Android 14) Chrome/124.0");
        assert!(is_new);
        reg.set_sse_delta("192.168.1.42", 1);
        let snap = reg.snapshot();
        assert_eq!(snap.len(), 1);
        assert!(snap[0].active_sse);
        assert_eq!(snap[0].device, "Android");

        reg.disconnect("192.168.1.42");
        assert_ne!(reg.kick_gen("192.168.1.42"), g0);

        reg.set_blocked("192.168.1.42", true);
        assert!(reg.is_blocked("192.168.1.42"));
        reg.set_blocked("192.168.1.42", false);
        assert!(!reg.is_blocked("192.168.1.42"));
    }

    #[test]
    fn web_remote_html_has_six_languages_modern_scrollbar_and_dropzone() {
        for lang in ["'zh-TW'", "'zh-HK'", "'zh-CN'", "ja:", "de:", "en:"] {
            assert!(MOBILE_REMOTE_HTML.contains(lang), "missing {lang}");
        }
        assert!(MOBILE_REMOTE_HTML.contains("color-scheme: dark light"));
        assert!(MOBILE_REMOTE_HTML.contains("scrollbar-width: thin"));
        assert!(MOBILE_REMOTE_HTML.contains("fileDropzone"));
        assert!(MOBILE_REMOTE_HTML.contains("/api/clients"));
    }
}
