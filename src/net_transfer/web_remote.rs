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

/// Running LAN Web Phone Remote server handle.
pub struct WebRemoteServer {
    pub port: u16,
    pub lan_ip: String,
    pub pin: String,
    pub receive_dir: PathBuf,
    stop: Arc<AtomicBool>,
    status: Arc<RwLock<WebRemoteStatus>>,
    commands: Arc<Mutex<VecDeque<WebRemoteCommand>>>,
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

        let stop_bg = Arc::clone(&stop);
        let status_bg = Arc::clone(&status);
        let cmds_bg = Arc::clone(&commands);
        let pin_bg = pin.clone();
        let dir_bg = receive_dir.clone();

        let active_clients = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        const MAX_CONCURRENT_CLIENTS: usize = 32;

        let thread = thread::Builder::new()
            .name("sc-web-remote".into())
            .spawn(move || {
                while !stop_bg.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut stream, _addr)) => {
                            if active_clients.load(Ordering::Relaxed) >= MAX_CONCURRENT_CLIENTS {
                                let _ = stream.write_all(
                                    b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                                );
                                drop(stream);
                                continue;
                            }
                            active_clients.fetch_add(1, Ordering::Relaxed);
                            let clients_c = Arc::clone(&active_clients);
                            let st = Arc::clone(&status_bg);
                            let cm = Arc::clone(&cmds_bg);
                            let stop_c = Arc::clone(&stop_bg);
                            let p = pin_bg.clone();
                            let d = dir_bg.clone();
                            let cb = notify_cb.clone();
                            let _ = thread::Builder::new()
                                .name("sc-web-req".into())
                                .spawn(move || {
                                    handle_client(stream, &p, &d, st, cm, stop_c, cb);
                                    clients_c.fetch_sub(1, Ordering::Relaxed);
                                });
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
            thread: Some(thread),
        })
    }

    /// Full LAN URL including the session PIN for one-scan phone access.
    pub fn url_with_pin(&self) -> String {
        format!("http://{}:{}/?pin={}", self.lan_ip, self.port, self.pin)
    }

    /// Base LAN URL without PIN.
    pub fn base_url(&self) -> String {
        format!("http://{}:{}/", self.lan_ip, self.port)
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
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(123456);
    let mix = (nanos ^ (nanos >> 17) ^ 0x5A3C_91F7) % 1_000_000;
    format!("{:06}", mix)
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

fn handle_client(
    mut stream: TcpStream,
    expected_pin: &str,
    receive_dir: &Path,
    status: Arc<RwLock<WebRemoteStatus>>,
    commands: Arc<Mutex<VecDeque<WebRemoteCommand>>>,
    stop: Arc<AtomicBool>,
    notify_cb: Option<Arc<dyn Fn() + Send + Sync>>,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));

    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    });

    let mut req_line = String::new();
    if reader.read_line(&mut req_line).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("GET");
    let target = parts.next().unwrap_or("/");
    let (path, query) = target.split_once('?').unwrap_or((target, ""));

    let mut content_length: usize = 0;
    let mut header_pin = String::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            if k.eq_ignore_ascii_case("content-length") {
                content_length = v.trim().parse().unwrap_or(0);
            } else if k.eq_ignore_ascii_case("x-supercopy-pin") {
                header_pin = v.trim().to_string();
            }
        }
    }

    if method == "GET" && (path == "/" || path == "/index.html") {
        write_response(
            &mut stream,
            "200 OK",
            "text/html; charset=utf-8",
            MOBILE_REMOTE_HTML.as_bytes(),
        );
        return;
    }

    let provided_pin = query_param(query, "pin").unwrap_or(header_pin);
    if provided_pin != expected_pin {
        write_response(
            &mut stream,
            "401 Unauthorized",
            "application/json",
            b"{\"error\":\"Invalid PIN\"}",
        );
        return;
    }

    match (method, path) {
        ("GET", "/api/status") => {
            let json = status
                .read()
                .map(|g| status_to_json(&g))
                .unwrap_or_else(|_| "{}".to_string());
            write_response(&mut stream, "200 OK", "application/json", json.as_bytes());
        }
        ("GET", "/api/events") => {
            let hdr = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: keep-alive\r\n\r\n";
            if stream.write_all(hdr.as_bytes()).is_err() {
                return;
            }
            while !stop.load(Ordering::Relaxed) {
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
            let mut dest_dir = receive_dir.to_string_lossy().into_owned();
            let mut custom_name = String::new();
            for part in body.split('&') {
                if let Some((k, v)) = part.split_once('=') {
                    let val = url_decode(v).trim().to_string();
                    match k {
                        "url" => raw_url = val,
                        "dest" if !val.is_empty() => dest_dir = val,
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
            let target_dir = PathBuf::from(&dest_dir);
            let _ = fs::create_dir_all(&target_dir);
            let out_path = target_dir.join(&fname);
            let out_str = out_path.to_string_lossy().into_owned();
            thread::spawn(move || {
                let _ = std::process::Command::new("curl.exe")
                    .args(["-L", "-f", "--silent", "--show-error", "-o", &out_str, &dl_url])
                    .status();
            });
            let resp = format!(
                "{{\"ok\":true,\"message\":\"Downloading {} into {}\"}}",
                json_escape(&fname),
                json_escape(&dest_dir)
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
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=\"{}\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    json_escape(&name),
                    len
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
        ("POST", "/api/upload") => {
            let name = sanitize_filename(
                &query_param(query, "name").unwrap_or_else(|| "phone_upload.bin".to_string()),
            );
            let _ = fs::create_dir_all(receive_dir);
            let target_path = receive_dir.join(&name);
            match File::create(&target_path) {
                Ok(mut f) => {
                    let mut remaining = content_length;
                    let mut buf = [0u8; 65536];
                    let mut written = 0u64;
                    while remaining > 0 {
                        let to_read = remaining.min(buf.len());
                        match reader.read(&mut buf[..to_read]) {
                            Ok(0) => break,
                            Ok(n) => {
                                if f.write_all(&buf[..n]).is_err() {
                                    break;
                                }
                                remaining -= n;
                                written += n as u64;
                            }
                            Err(_) => break,
                        }
                    }
                    let resp = format!(
                        "{{\"ok\":true,\"name\":\"{}\",\"bytes\":{}}}",
                        json_escape(&name),
                        written
                    );
                    write_response(&mut stream, "200 OK", "application/json", resp.as_bytes());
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

/// Embedded responsive mobile Fluent Web Remote UI (Human-Friendly Redesign).
const MOBILE_REMOTE_HTML: &str = r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1,maximum-scale=1,viewport-fit=cover">
<meta name="theme-color" content="#0B0B0D" media="(prefers-color-scheme: dark)">
<meta name="theme-color" content="#F5F5F7" media="(prefers-color-scheme: light)">
<title>SuperCopy Remote</title>
<style>
  :root {
    --bg: #0B0B0D;
    --surface: #141417;
    --surface2: #1C1C21;
    --hairline: rgba(255,255,255,0.08);
    --hairline-strong: rgba(255,255,255,0.14);
    --ink: #F4F4F5;
    --muted: #8E8E93;
    --accent: #0EA5E9;
    --accent-soft: rgba(14,165,233,0.14);
    --ok: #22C55E;
    --danger: #EF4444;
    --danger-soft: rgba(239,68,68,0.14);
    --bar-bg: rgba(255,255,255,0.09);
    --nav-bg: rgba(14,14,17,0.84);
  }
  @media (prefers-color-scheme: light) {
    :root {
      --bg: #F5F5F7;
      --surface: #FFFFFF;
      --surface2: #F0F0F3;
      --hairline: rgba(0,0,0,0.08);
      --hairline-strong: rgba(0,0,0,0.14);
      --ink: #111113;
      --muted: #6E6E73;
      --accent: #0284C7;
      --accent-soft: rgba(2,132,199,0.10);
      --ok: #16A34A;
      --danger: #DC2626;
      --danger-soft: rgba(220,38,38,0.10);
      --bar-bg: rgba(0,0,0,0.08);
      --nav-bg: rgba(255,255,255,0.86);
    }
  }
  * { box-sizing: border-box; -webkit-tap-highlight-color: transparent; }
  body {
    margin: 0;
    padding: 16px 16px calc(86px + env(safe-area-inset-bottom));
    background: var(--bg);
    color: var(--ink);
    font-family: -apple-system, BlinkMacSystemFont, "SF Pro Display", "Segoe UI", system-ui, sans-serif;
    max-width: 560px;
    margin-inline: auto;
    -webkit-font-smoothing: antialiased;
  }
  .topbar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 4px 2px 14px;
  }
  .brand {
    display: flex;
    align-items: center;
    gap: 8px;
    font-size: 16px;
    font-weight: 600;
    letter-spacing: -0.02em;
  }
  .dot {
    width: 8px;
    height: 8px;
    border-radius: 50%;
    background: var(--ok);
    box-shadow: 0 0 0 3px rgba(34,197,94,0.18);
  }
  .status-pill {
    font-size: 12px;
    font-weight: 500;
    color: var(--muted);
    padding: 4px 10px;
    border-radius: 999px;
    border: 1px solid var(--hairline);
    background: var(--surface);
  }
  .hero {
    background: var(--surface);
    border: 1px solid var(--hairline);
    border-radius: 16px;
    padding: 16px;
    margin-bottom: 14px;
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
    height: 3px;
    background: var(--bar-bg);
    border-radius: 999px;
    overflow: hidden;
    margin: 12px 0 10px;
  }
  .bar-fg {
    height: 100%;
    width: 0%;
    background: var(--accent);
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
    font-weight: 600;
    letter-spacing: 0.06em;
    text-transform: uppercase;
    color: var(--muted);
    margin: 0 0 8px;
  }
  .row { display: flex; justify-content: space-between; align-items: center; gap: 8px; flex-wrap: wrap; }
  .muted { color: var(--muted); font-size: 12px; line-height: 1.45; }
  button, select, input[type=text] {
    padding: 9px 12px;
    border-radius: 10px;
    border: 1px solid var(--hairline-strong);
    background: var(--surface2);
    color: var(--ink);
    font-size: 13px;
    font-weight: 500;
    font-family: inherit;
    outline: none;
    transition: transform 0.12s ease, border-color 0.15s ease, background 0.15s ease;
  }
  input[type=text]:focus, select:focus { border-color: var(--accent); }
  button { cursor: pointer; }
  button:active { transform: scale(0.97); }
  button.primary {
    background: var(--accent);
    border-color: transparent;
    color: #fff;
    font-weight: 600;
  }
  button.danger {
    background: var(--danger-soft);
    border-color: transparent;
    color: var(--danger);
    font-weight: 600;
  }
  button.sm { padding: 7px 11px; font-size: 12px; }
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
    transition: border-color 0.15s ease, transform 0.12s ease;
  }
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
  .chip-tag button { padding: 0 2px; border: none; background: transparent; color: inherit; font-size: 14px; }
  .list {
    max-height: 250px;
    overflow-y: auto;
    margin-top: 8px;
    border: 1px solid var(--hairline);
    border-radius: 12px;
    padding: 2px 10px;
    background: var(--bg);
  }
  .item {
    display: flex;
    justify-content: space-between;
    align-items: center;
    gap: 8px;
    padding: 10px 2px;
    border-bottom: 1px solid var(--hairline);
  }
  .item:last-child { border-bottom: none; }
  .name { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-size: 13px; flex: 1; cursor: pointer; }
  .grid2 { display: grid; grid-template-columns: 1fr 1fr; gap: 8px; }
  .pane { display: none; }
  .pane.active { display: block; animation: fadeIn 0.16s ease; }
  @keyframes fadeIn { from { opacity: 0; transform: translateY(4px); } to { opacity: 1; transform: none; } }
  #pinBox { display: none; }
  input[type=file] { width: 100%; margin: 8px 0; color: var(--muted); font-size: 13px; }
  .toast { font-size: 12px; padding: 9px 12px; border-radius: 10px; margin-top: 10px; display: none; font-weight: 500; }
  .toast.ok { display: block; background: rgba(34,197,94,0.12); color: var(--ok); }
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
    max-width: 560px;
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
    padding: 6px 4px;
    border-radius: 10px;
    border: none;
    background: transparent;
    color: var(--muted);
    font-size: 11px;
    font-weight: 500;
    cursor: pointer;
  }
  .nav-btn svg { width: 20px; height: 20px; stroke: currentColor; fill: none; stroke-width: 1.75; stroke-linecap: round; stroke-linejoin: round; }
  .nav-btn.active { color: var(--accent); background: var(--accent-soft); font-weight: 600; }
</style>
</head>
<body>
  <div class="topbar">
    <div class="brand"><span class="dot"></span>SuperCopy Remote</div>
    <span class="status-pill" id="stateBadge">Connecting</span>
  </div>

  <div class="hero">
    <div class="hero-top">
      <div class="speed-big" id="speedText">0 MB/s</div>
      <div class="pct-num" id="pctText">0%</div>
    </div>
    <div class="bar-bg"><div class="bar-fg" id="barFg"></div></div>
    <div class="hero-meta">
      <div class="hero-file" id="activeFile">Idle</div>
      <div class="mono" id="etaText">--:--</div>
    </div>
    <div class="hero-actions">
      <button class="sm" onclick="cmd('/api/pause')">Pause</button>
      <button class="sm primary" onclick="cmd('/api/resume')">Resume</button>
      <button class="sm danger" onclick="cmd('/api/cancel')">Stop</button>
    </div>
  </div>

  <div class="card" id="pinBox">
    <div class="sec-label">Pairing PIN</div>
    <div class="row">
      <input type="text" id="pinInput" placeholder="6-digit PIN" style="flex:1">
      <button class="primary" onclick="savePin()">Connect</button>
    </div>
  </div>

  <!-- TAB 1: TRANSFER & BROWSE -->
  <div class="pane active" id="pane-transfer">
    <div class="card">
      <div class="sec-label">Sources</div>
      <div id="srcList" class="muted" style="margin-bottom:12px;">Select a drive, cloud folder, or remote site below.</div>

      <div class="sec-label">Destination</div>
      <input type="text" id="destInput" placeholder="D:\Backup or ftp://..." style="width:100%;margin-bottom:12px;">

      <div class="grid2">
        <div>
          <div class="sec-label">Mode</div>
          <select id="modeSel" style="width:100%">
            <option value="copy">Copy (All)</option>
            <option value="copy_verify">Copy + Verify</option>
            <option value="diff_size_date">Diff (Size / Date)</option>
            <option value="diff_newer">Diff (Newer)</option>
            <option value="diff_no_overwrite">Diff (No Overwrite)</option>
            <option value="move_verified">Move (Verified)</option>
          </select>
        </div>
        <div>
          <div class="sec-label">Conflict</div>
          <select id="conflictSel" style="width:100%">
            <option value="skip">Skip</option>
            <option value="rename">Rename</option>
            <option value="overwrite">Overwrite</option>
          </select>
        </div>
      </div>
      <div class="row" style="margin-top:14px;">
        <label style="font-size:13px;display:flex;align-items:center;gap:7px;color:var(--ink);">
          <input type="checkbox" id="verifyChk" checked> Verify SHA-256
        </label>
        <button class="primary" style="padding:10px 18px;" onclick="startPcTransfer()">Start Transfer</button>
      </div>
      <div id="transferToast" class="toast"></div>
    </div>

    <div class="card">
      <div class="row" style="margin-bottom:8px;">
        <div class="sec-label" style="margin:0;">Drives &amp; Sites</div>
        <button class="sm" onclick="browseUp()">Up</button>
      </div>
      <div class="chips" id="driveChips"></div>
      <div class="chips" id="cloudChips"><span class="muted">Checking cloud folders...</span></div>
      <div class="chips" id="remoteChips"><span class="muted">Loading saved sites...</span></div>

      <div class="row" style="margin-top:8px;">
        <span class="muted" id="curBrowsePath" style="overflow:hidden;text-overflow:ellipsis;white-space:nowrap;flex:1;">Select a location above</span>
        <button class="sm primary" onclick="useCurrentAsDest()">Set Target</button>
      </div>
      <div class="list" id="browseList"><div class="muted" style="padding:10px 2px;">Ready to browse.</div></div>
    </div>
  </div>

  <!-- TAB 2: CLOUD & PHONE -->
  <div class="pane" id="pane-cloud">
    <div class="card">
      <div class="sec-label">Import Cloud Link</div>
      <div class="muted" style="margin-bottom:10px;">Paste a Google Drive, Dropbox, OneDrive, or direct HTTPS URL to download straight to your PC.</div>
      <input type="text" id="cloudUrlInput" placeholder="https://..." style="width:100%;margin-bottom:8px;">
      <div class="grid2" style="margin-bottom:10px;">
        <input type="text" id="cloudDestInput" placeholder="PC folder (optional)">
        <input type="text" id="cloudNameInput" placeholder="Filename (optional)">
      </div>
      <button class="primary" style="width:100%;" onclick="importCloudLink()">Download to PC</button>
      <div id="cloudToast" class="toast"></div>
    </div>

    <div class="card">
      <div class="sec-label">Phone to PC</div>
      <input type="file" id="fileInput" multiple>
      <button class="primary" style="width:100%;" onclick="uploadFiles()">Upload to PC</button>
      <div id="uploadStatus" class="muted" style="margin-top:6px;"></div>
    </div>

    <div class="card">
      <div class="row">
        <div class="sec-label" style="margin:0;">PC to Phone</div>
        <button class="sm" onclick="loadFiles()">Refresh</button>
      </div>
      <div id="fileList" class="muted" style="margin-top:8px;">Loading...</div>
    </div>
  </div>

  <!-- TAB 3: CONTROLS -->
  <div class="pane" id="pane-controls">
    <div class="card">
      <div class="sec-label">Speed Limit</div>
      <div class="chips">
        <span class="chip" onclick="setSpeed(0)">Unlimited</span>
        <span class="chip" onclick="setSpeed(10)">10 MB/s</span>
        <span class="chip" onclick="setSpeed(25)">25 MB/s</span>
        <span class="chip" onclick="setSpeed(50)">50 MB/s</span>
        <span class="chip" onclick="setSpeed(100)">100 MB/s</span>
        <span class="chip" onclick="setSpeed(250)">250 MB/s</span>
      </div>
    </div>
    <div class="card">
      <div class="sec-label">Session Telemetry</div>
      <div class="muted" id="destText" style="margin-bottom:4px;">Destination: --</div>
      <div class="muted" id="itemsText">Items: --</div>
    </div>
  </div>

  <nav class="bottom-nav">
    <div class="bottom-nav-inner">
      <button class="nav-btn active" id="tab-transfer" onclick="showTab('transfer')">
        <svg viewBox="0 0 24 24"><path d="M7 16V4m0 0L3 8m4-4l4 4M17 8v12m0 0l4-4m-4 4l-4-4"/></svg>
        <span>Transfer</span>
      </button>
      <button class="nav-btn" id="tab-cloud" onclick="showTab('cloud')">
        <svg viewBox="0 0 24 24"><path d="M12 16V8m0 0l-3 3m3-3l3 3"/><rect x="5" y="3" width="14" height="18" rx="3"/></svg>
        <span>Phone</span>
      </button>
      <button class="nav-btn" id="tab-controls" onclick="showTab('controls')">
        <svg viewBox="0 0 24 24"><path d="M4 21v-7m0-4V3m8 18v-9m0-4V3m8 18v-5m0-4V3M1 14h6m2-6h6m2 8h6"/></svg>
        <span>Controls</span>
      </button>
    </div>
  </nav>

<script>
const params = new URLSearchParams(location.search);
let pin = params.get('pin') || localStorage.getItem('sc_pin') || '';
let selectedSources = [];
let browseState = { kind: 'local', site: '', path: '', parent: '', url: '' };

if (!pin) document.getElementById('pinBox').style.display = 'block';
else { localStorage.setItem('sc_pin', pin); startStream(); loadAllSources(); loadFiles(); }

function showTab(name) {
  ['transfer','cloud','controls'].forEach(t => {
    document.getElementById('tab-'+t).classList.toggle('active', t === name);
    document.getElementById('pane-'+t).classList.toggle('active', t === name);
  });
  if (name === 'cloud') loadFiles();
}

function savePin() {
  pin = document.getElementById('pinInput').value.trim();
  localStorage.setItem('sc_pin', pin);
  document.getElementById('pinBox').style.display = 'none';
  startStream(); loadAllSources(); loadFiles();
}

function showToast(id, msg, ok) {
  const el = document.getElementById(id);
  el.textContent = msg;
  el.className = 'toast ' + (ok ? 'ok' : 'err');
}

function renderStatus(s) {
  document.getElementById('stateBadge').textContent = s.state || (s.running ? 'Running' : 'Idle');
  document.getElementById('activeFile').textContent = s.activeName || (s.running ? 'Working...' : 'Idle');
  document.getElementById('pctText').textContent = (s.percent || 0) + '%';
  document.getElementById('barFg').style.width = (s.percent || 0) + '%';
  document.getElementById('speedText').textContent = s.speed || '0 MB/s';
  document.getElementById('etaText').textContent = s.eta || '--:--';
  document.getElementById('destText').textContent = 'Destination: ' + (s.dest || '--');
  document.getElementById('itemsText').textContent = 'Items: ' + (s.items || '--');
}

function startStream() {
  const es = new EventSource('/api/events?pin=' + encodeURIComponent(pin));
  es.onmessage = (e) => { try { renderStatus(JSON.parse(e.data)); } catch {} };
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
      el.innerHTML = '<span class="muted">No local synced cloud folder detected — use "Cloud &amp; Phone" tab for share links.</span>';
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
      el.innerHTML = '<span class="muted">No saved FTP/SFTP/WebDAV/SMB sites yet.</span>';
    }
  } catch {}
}

async function browseLocal(path) {
  const el = document.getElementById('browseList');
  el.innerHTML = '<div class="muted" style="padding:8px 2px;">Loading...</div>';
  try {
    const r = await fetch('/api/browse?pin=' + encodeURIComponent(pin) + '&path=' + encodeURIComponent(path));
    const d = await r.json();
    browseState = { kind: 'local', site: '', path: d.path || path, parent: d.parent || '', url: d.path || path };
    document.getElementById('curBrowsePath').textContent = browseState.path;
    renderEntries(d.entries || [], false);
  } catch { el.textContent = 'Failed to browse folder.'; }
}

async function browseRemote(site, path) {
  const el = document.getElementById('browseList');
  el.innerHTML = '<div class="muted" style="padding:8px 2px;">Connecting to ' + escHtml(site) + '...</div>';
  try {
    const r = await fetch('/api/browse-remote?pin=' + encodeURIComponent(pin) + '&site=' + encodeURIComponent(site) + '&path=' + encodeURIComponent(path));
    const d = await r.json();
    if (!r.ok || d.error) { el.innerHTML = '<div class="muted" style="color:var(--danger);padding:8px 2px;">' + escHtml(d.error || 'Failed') + '</div>'; return; }
    browseState = { kind: 'remote', site, path: d.path || path, parent: d.parent || '', url: d.url || '' };
    document.getElementById('curBrowsePath').textContent = site + ': ' + browseState.path;
    renderEntries(d.entries || [], true);
  } catch { el.textContent = 'Failed to connect to remote site.'; }
}

function renderEntries(entries, isRemote) {
  const el = document.getElementById('browseList');
  if (!entries.length) { el.innerHTML = '<div class="muted" style="padding:8px 2px;">Folder is empty.</div>'; return; }
  el.innerHTML = entries.map(e => {
    const icon = e.isDir ? '📁' : '📄';
    const transferVal = isRemote ? e.url : e.path;
    const clickNav = e.isDir
      ? (isRemote ? `browseRemote(${JSON.stringify(browseState.site)}, ${JSON.stringify(e.path)})` : `browseLocal(${JSON.stringify(e.path)})`)
      : '';
    return `<div class="item">` +
      `<span class="name" ${clickNav ? `onclick='${clickNav}'` : ''}>${icon} ${escHtml(e.name)} ${e.isDir ? '' : `<span class="muted">(${fmtSize(e.size)})</span>`}</span>` +
      `<button class="sm" onclick='addSource(${JSON.stringify(transferVal)})'>+ Source</button>` +
      `${e.isDir ? `<button class="sm" onclick='setDest(${JSON.stringify(transferVal)})'>Target</button>` : ''}` +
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
  if (!selectedSources.length) { el.textContent = 'Tap any drive, cloud folder, or remote site below to pick sources.'; return; }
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
  if (!selectedSources.length) { showToast('transferToast', 'Please add at least one source first.', false); return; }
  if (!dest) { showToast('transferToast', 'Please enter or select a target folder.', false); return; }
  let confirmed = '0';
  if (mode === 'move_verified') {
    if (!confirm('Move (Verified) will copy, verify integrity, and remove the original source files. Continue?')) return;
    confirmed = '1';
  }
  const parts = selectedSources.map(s => 'src=' + encodeURIComponent(s));
  parts.push('dest=' + encodeURIComponent(dest), 'mode=' + encodeURIComponent(mode), 'conflict=' + encodeURIComponent(conflict), 'verify=' + verify, 'confirmed=' + confirmed);
  try {
    const r = await fetch('/api/transfer/start?pin=' + encodeURIComponent(pin), { method: 'POST', body: parts.join('&') });
    const d = await r.json();
    showToast('transferToast', r.ok ? (d.message || 'Transfer started!') : (d.error || 'Transfer rejected'), r.ok);
  } catch { showToast('transferToast', 'Network error while starting transfer.', false); }
}

async function importCloudLink() {
  const url = document.getElementById('cloudUrlInput').value.trim();
  const dest = document.getElementById('cloudDestInput').value.trim() || document.getElementById('destInput').value.trim();
  const name = document.getElementById('cloudNameInput').value.trim();
  if (!url) { showToast('cloudToast', 'Please paste a cloud share link first.', false); return; }
  const body = 'url=' + encodeURIComponent(url) + '&dest=' + encodeURIComponent(dest) + '&name=' + encodeURIComponent(name);
  try {
    const r = await fetch('/api/cloud-import?pin=' + encodeURIComponent(pin), { method: 'POST', body });
    const d = await r.json();
    showToast('cloudToast', r.ok ? (d.message || 'Download started!') : (d.error || 'Import failed'), r.ok);
  } catch { showToast('cloudToast', 'Network error during cloud import.', false); }
}

async function uploadFiles() {
  const inp = document.getElementById('fileInput');
  const st = document.getElementById('uploadStatus');
  if (!inp.files.length) { st.textContent = 'Select at least one file first.'; return; }
  for (const f of inp.files) {
    st.textContent = 'Uploading ' + f.name + '...';
    const r = await fetch('/api/upload?pin=' + encodeURIComponent(pin) + '&name=' + encodeURIComponent(f.name), { method: 'POST', body: f });
    if (!r.ok) { st.textContent = 'Upload failed for ' + f.name; return; }
  }
  st.textContent = 'Uploaded ' + inp.files.length + ' file(s) successfully!';
  inp.value = '';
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
    if (!data.files || !data.files.length) { el.textContent = 'No files in receive folder yet.'; return; }
    el.innerHTML = data.files.map(f =>
      `<div class="item"><span class="name">${escHtml(f.name)} <span class="muted">(${fmtSize(f.size)})</span></span>` +
      `<a class="chip" style="text-decoration:none;" href="/api/download?pin=${encodeURIComponent(pin)}&name=${encodeURIComponent(f.name)}">Download</a></div>`
    ).join('');
  } catch { el.textContent = 'Unable to load files.'; }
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
}
