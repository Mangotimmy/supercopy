//! LocalSend v2 server (HTTPS self-signed + HTTP auto-detect on the same port) and
//! UDP multicast `224.0.0.167:53317` discovery.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::core::remote::ssh::cng::random_bytes;
use crate::net_transfer::discovery::enumerate_ipv4_interfaces_with_mode;
use crate::net_transfer::local_tls::{LocalTlsAcceptor, LocalTlsServerStream};
use crate::net_transfer::localsend::client;
use crate::net_transfer::localsend::protocol::{
    self, encode_info_json, escape_json, parse_json, parse_peer_from_json, read_http_body_vec,
    read_http_request_head, stream_http_body, write_http_json_response, JsonVal,
    LocalSendDeviceInfo, LocalSendFileInfo, LocalSendPeer, LOCALSEND_MULTICAST_ADDR,
};
use crate::net_transfer::quick_share::transfer::safe_unique_dest_path;

/// Incoming LocalSend v2 upload offer presented to the approval callback.
#[derive(Debug, Clone)]
pub struct LocalSendIncomingOffer {
    pub sender_fingerprint: String,
    pub sender_alias: String,
    pub sender_model: String,
    pub sender_type: String,
    pub files: Vec<LocalSendFileInfo>,
    pub total_bytes: u64,
}

pub type LocalSendApprovalFn = Arc<dyn Fn(&LocalSendIncomingOffer) -> bool + Send + Sync>;

#[derive(Debug, Clone)]
pub enum LocalSendEvent {
    IncomingProgress {
        sender_alias: String,
        file_name: String,
        bytes_done: u64,
        bytes_total: u64,
    },
    IncomingCompleted {
        sender_alias: String,
        saved_paths: Vec<PathBuf>,
        total_bytes: u64,
    },
    IncomingRejected {
        sender_alias: String,
    },
    Error(String),
}

pub type LocalSendEventFn = Arc<dyn Fn(LocalSendEvent) + Send + Sync>;

struct ActiveSession {
    sender_alias: String,
    expected_tokens: HashMap<String, (String, LocalSendFileInfo)>, // fileId -> (token, info)
    saved_paths: Vec<PathBuf>,
    total_bytes: u64,
    received_bytes: u64,
    created: Instant,
}

enum DualStream {
    Plain(TcpStream),
    Tls(Box<LocalTlsServerStream>),
}

impl Read for DualStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            DualStream::Plain(s) => s.read(buf),
            DualStream::Tls(s) => s.read(buf),
        }
    }
}

impl Write for DualStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            DualStream::Plain(s) => s.write(buf),
            DualStream::Tls(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            DualStream::Plain(s) => s.flush(),
            DualStream::Tls(s) => s.flush(),
        }
    }
}

/// Running LocalSend v2 receiver + UDP multicast peer discovery service.
pub struct LocalSendServer {
    pub listen_addr: SocketAddr,
    pub device_info: LocalSendDeviceInfo,
    peers: Arc<Mutex<HashMap<String, (LocalSendPeer, Instant)>>>,
    stop: Arc<AtomicBool>,
    accept_thread: Option<JoinHandle<()>>,
    multicast_thread: Option<JoinHandle<()>>,
}

impl LocalSendServer {
    pub fn start(
        alias: String,
        receive_dir: PathBuf,
        bind_ip: Ipv4Addr,
        port: u16,
        prefer_https: bool,
        enable_multicast: bool,
        approve: LocalSendApprovalFn,
        on_event: LocalSendEventFn,
    ) -> Result<Self, String> {
        let listener = TcpListener::bind((bind_ip, port))
            .or_else(|_| TcpListener::bind((bind_ip, 0)))
            .map_err(|e| format!("LocalSend TCP bind failed: {e}"))?;
        let listen_addr = listener
            .local_addr()
            .map_err(|e| format!("LocalSend local_addr failed: {e}"))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("LocalSend set_nonblocking failed: {e}"))?;

        let tls_acceptor = if prefer_https {
            LocalTlsAcceptor::new("SuperCopyLocalSendTls", "SuperCopy-LocalSend").ok()
        } else {
            None
        };
        let (protocol_str, fingerprint) = if let Some(ref acc) = tls_acceptor {
            ("https".to_owned(), acc.fingerprint().to_owned())
        } else {
            let mut rnd = [0u8; 16];
            let _ = random_bytes(&mut rnd);
            (
                "http".to_owned(),
                rnd.iter().map(|b| format!("{b:02X}")).collect::<String>(),
            )
        };

        let device_info = LocalSendDeviceInfo {
            alias,
            device_model: "Windows (SuperCopy)".to_owned(),
            device_type: "desktop".to_owned(),
            fingerprint,
            port: listen_addr.port(),
            protocol: protocol_str,
        };

        let peers: Arc<Mutex<HashMap<String, (LocalSendPeer, Instant)>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let sessions: Arc<Mutex<HashMap<String, ActiveSession>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let stop = Arc::new(AtomicBool::new(false));

        let stop_acc = Arc::clone(&stop);
        let info_acc = device_info.clone();
        let peers_acc = Arc::clone(&peers);
        let sessions_acc = Arc::clone(&sessions);
        let accept_thread = thread::Builder::new()
            .name("sc-localsend-http".to_owned())
            .spawn(move || {
                while !stop_acc.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((stream, remote_addr)) => {
                            let acc = tls_acceptor.clone();
                            let info = info_acc.clone();
                            let dir = receive_dir.clone();
                            let peers_c = Arc::clone(&peers_acc);
                            let sessions_c = Arc::clone(&sessions_acc);
                            let appr = Arc::clone(&approve);
                            let ev = Arc::clone(&on_event);
                            let _ = thread::Builder::new()
                                .name("sc-localsend-req".to_owned())
                                .spawn(move || {
                                    handle_connection(
                                        stream,
                                        remote_addr,
                                        acc.as_ref(),
                                        &info,
                                        &dir,
                                        &peers_c,
                                        &sessions_c,
                                        &appr,
                                        &ev,
                                    );
                                });
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(50));
                        }
                        Err(_) => {
                            thread::sleep(Duration::from_millis(100));
                        }
                    }
                }
            })
            .map_err(|e| format!("LocalSend accept thread failed: {e}"))?;

        let multicast_thread = if enable_multicast {
            let stop_mc = Arc::clone(&stop);
            let info_mc = device_info.clone();
            let peers_mc = Arc::clone(&peers);
            let mc_port = if port == 0 {
                protocol::LOCALSEND_DEFAULT_PORT
            } else {
                port
            };
            thread::Builder::new()
                .name("sc-localsend-mcast".to_owned())
                .spawn(move || {
                    run_multicast_loop(mc_port, &info_mc, &peers_mc, &stop_mc);
                })
                .ok()
        } else {
            None
        };

        Ok(Self {
            listen_addr,
            device_info,
            peers,
            stop,
            accept_thread: Some(accept_thread),
            multicast_thread,
        })
    }

    /// Returns currently discovered LocalSend v2 peers (pruning entries older than 90 seconds).
    pub fn discovered_peers(&self) -> Vec<LocalSendPeer> {
        let now = Instant::now();
        let mut out = Vec::new();
        if let Ok(mut map) = self.peers.lock() {
            map.retain(|_, (_, seen)| now.duration_since(*seen) < Duration::from_secs(90));
            out = map.values().map(|(p, _)| p.clone()).collect();
        }
        out.sort_by(|a, b| a.alias.to_lowercase().cmp(&b.alias.to_lowercase()));
        out
    }

    /// Triggers an immediate multicast announcement burst (used on Refresh or Hotspot ready).
    pub fn announce_now(&self) {
        let payload = encode_info_json(&self.device_info, Some(true));
        send_multicast_announcement(self.device_info.port, payload.as_bytes());
    }
}

impl Drop for LocalSendServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.accept_thread.take() {
            let _ = h.join();
        }
        if let Some(h) = self.multicast_thread.take() {
            let _ = h.join();
        }
    }
}

fn send_multicast_announcement(mcast_port: u16, payload: &[u8]) {
    let dest = SocketAddrV4::new(LOCALSEND_MULTICAST_ADDR, mcast_port);
    let interfaces = enumerate_ipv4_interfaces_with_mode(true);
    if interfaces.is_empty() {
        if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
            let _ = sock.send_to(payload, dest);
        }
        return;
    }
    for nic in interfaces {
        if let Ok(sock) = UdpSocket::bind(SocketAddrV4::new(nic.ip, 0)) {
            let _ = sock.set_multicast_ttl_v4(4);
            let _ = sock.send_to(payload, dest);
        }
    }
}

fn run_multicast_loop(
    mcast_port: u16,
    local_info: &LocalSendDeviceInfo,
    peers: &Arc<Mutex<HashMap<String, (LocalSendPeer, Instant)>>>,
    stop: &Arc<AtomicBool>,
) {
    let sock = match bind_reusable_multicast(mcast_port) {
        Ok(s) => s,
        Err(_) => return,
    };
    let _ = sock.set_read_timeout(Some(Duration::from_millis(300)));
    let announce_bytes = encode_info_json(local_info, Some(true)).into_bytes();
    send_multicast_announcement(mcast_port, &announce_bytes);
    let mut last_announce = Instant::now();
    let mut buf = [0u8; 4096];

    while !stop.load(Ordering::Acquire) {
        if last_announce.elapsed() >= Duration::from_secs(12) {
            send_multicast_announcement(mcast_port, &announce_bytes);
            last_announce = Instant::now();
        }
        match sock.recv_from(&mut buf) {
            Ok((n, SocketAddr::V4(from))) => {
                if let Ok(text) = std::str::from_utf8(&buf[..n]) {
                    if let Ok(val) = parse_json(text) {
                        if let Some(peer) = parse_peer_from_json(&val, *from.ip()) {
                            if peer.fingerprint == local_info.fingerprint {
                                continue;
                            }
                            let is_announce = val
                                .get("announce")
                                .and_then(JsonVal::as_bool)
                                .unwrap_or(false);
                            if let Ok(mut map) = peers.lock() {
                                map.insert(peer.fingerprint.clone(), (peer.clone(), Instant::now()));
                            }
                            if is_announce {
                                // Register back so the mobile LocalSend app immediately sees our PC
                                let peer_c = peer.clone();
                                let info_c = local_info.clone();
                                let _ = thread::Builder::new()
                                    .name("sc-localsend-reg".to_owned())
                                    .spawn(move || {
                                        let _ = client::register_with_peer(&peer_c, &info_c);
                                    });
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

fn bind_reusable_multicast(port: u16) -> Result<UdpSocket, String> {
    use std::os::windows::io::FromRawSocket;
    use windows::Win32::Networking::WinSock::{
        bind, setsockopt, socket, AF_INET, IPPROTO_UDP, SOCKADDR, SOCKADDR_IN, SOCK_DGRAM,
        SOL_SOCKET, SO_REUSEADDR,
    };

    unsafe {
        let raw = socket(AF_INET.0 as i32, SOCK_DGRAM, IPPROTO_UDP.0)
            .map_err(|e| format!("UDP socket failed: {e}"))?;
        let yes: i32 = 1;
        let _ = setsockopt(
            raw,
            SOL_SOCKET,
            SO_REUSEADDR,
            Some(std::slice::from_raw_parts(
                &yes as *const i32 as *const u8,
                std::mem::size_of::<i32>(),
            )),
        );
        let mut addr: SOCKADDR_IN = std::mem::zeroed();
        addr.sin_family = AF_INET;
        addr.sin_port = port.to_be();
        addr.sin_addr.S_un.S_addr = 0;
        let rc = bind(
            raw,
            &addr as *const SOCKADDR_IN as *const SOCKADDR,
            std::mem::size_of::<SOCKADDR_IN>() as i32,
        );
        if rc != 0 {
            let _ = windows::Win32::Networking::WinSock::closesocket(raw);
            return Err(format!("LocalSend UDP bind :{port} failed ({rc})"));
        }
        let sock = UdpSocket::from_raw_socket(raw.0 as std::os::windows::io::RawSocket);
        let interfaces = enumerate_ipv4_interfaces_with_mode(true);
        if interfaces.is_empty() {
            let _ = sock.join_multicast_v4(&LOCALSEND_MULTICAST_ADDR, &Ipv4Addr::UNSPECIFIED);
        } else {
            for nic in interfaces {
                let _ = sock.join_multicast_v4(&LOCALSEND_MULTICAST_ADDR, &nic.ip);
            }
        }
        Ok(sock)
    }
}

fn random_hex_token(bytes_len: usize) -> String {
    let mut b = vec![0u8; bytes_len];
    let _ = random_bytes(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[allow(clippy::too_many_arguments)]
fn handle_connection(
    stream: TcpStream,
    remote_addr: SocketAddr,
    tls_acceptor: Option<&LocalTlsAcceptor>,
    local_info: &LocalSendDeviceInfo,
    receive_dir: &Path,
    peers: &Arc<Mutex<HashMap<String, (LocalSendPeer, Instant)>>>,
    sessions: &Arc<Mutex<HashMap<String, ActiveSession>>>,
    approve: &LocalSendApprovalFn,
    on_event: &LocalSendEventFn,
) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(60)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));

    // Auto-detect TLS ClientHello (0x16) vs plaintext HTTP so both HTTPS and HTTP LocalSend peers work.
    let mut peek_buf = [0u8; 1];
    let is_tls = stream.peek(&mut peek_buf).ok() == Some(1) && peek_buf[0] == 0x16;
    let dual = if is_tls {
        let Some(acc) = tls_acceptor else {
            return;
        };
        match acc.accept(stream) {
            Ok(tls) => DualStream::Tls(Box::new(tls)),
            Err(_) => return,
        }
    } else {
        DualStream::Plain(stream)
    };

    let mut reader = BufReader::new(dual);
    let Ok(head) = read_http_request_head(&mut reader) else {
        return;
    };

    match (head.method.as_str(), head.path.as_str()) {
        ("GET", "/api/localsend/v2/info") => {
            let body = encode_info_json(local_info, None);
            let _ = write_http_json_response(reader.get_mut(), 200, "OK", &body);
        }
        ("POST", "/api/localsend/v2/register") => {
            if let Ok(raw) = read_http_body_vec(&mut reader, &head, 64 * 1024) {
                if let Ok(text) = std::str::from_utf8(&raw) {
                    if let Ok(val) = parse_json(text) {
                        if let SocketAddr::V4(v4) = remote_addr {
                            if let Some(peer) = parse_peer_from_json(&val, *v4.ip()) {
                                if peer.fingerprint != local_info.fingerprint {
                                    if let Ok(mut map) = peers.lock() {
                                        map.insert(
                                            peer.fingerprint.clone(),
                                            (peer, Instant::now()),
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
            let body = encode_info_json(local_info, None);
            let _ = write_http_json_response(reader.get_mut(), 200, "OK", &body);
        }
        ("POST", "/api/localsend/v2/prepare-upload") => {
            let Ok(raw) = read_http_body_vec(&mut reader, &head, 2 * 1024 * 1024) else {
                let _ = write_http_json_response(
                    reader.get_mut(),
                    400,
                    "Bad Request",
                    "{\"message\":\"Invalid body\"}",
                );
                return;
            };
            let Ok(text) = std::str::from_utf8(&raw) else {
                let _ = write_http_json_response(
                    reader.get_mut(),
                    400,
                    "Bad Request",
                    "{\"message\":\"Invalid UTF-8\"}",
                );
                return;
            };
            let Ok(val) = parse_json(text) else {
                let _ = write_http_json_response(
                    reader.get_mut(),
                    400,
                    "Bad Request",
                    "{\"message\":\"Invalid JSON\"}",
                );
                return;
            };
            let info_obj = val.get("info");
            let sender_alias = info_obj
                .and_then(|o| o.get("alias"))
                .and_then(JsonVal::as_str)
                .unwrap_or("LocalSend Device")
                .to_owned();
            let sender_fp = info_obj
                .and_then(|o| o.get("fingerprint"))
                .and_then(JsonVal::as_str)
                .unwrap_or("")
                .to_owned();
            let sender_model = info_obj
                .and_then(|o| o.get("deviceModel"))
                .and_then(JsonVal::as_str)
                .unwrap_or("")
                .to_owned();
            let sender_type = info_obj
                .and_then(|o| o.get("deviceType"))
                .and_then(JsonVal::as_str)
                .unwrap_or("mobile")
                .to_owned();

            let mut files = Vec::new();
            if let Some(files_map) = val.get("files").and_then(JsonVal::as_obj) {
                for (k, v) in files_map {
                    let id = v
                        .get("id")
                        .and_then(JsonVal::as_str)
                        .unwrap_or(k.as_str())
                        .to_owned();
                    let file_name = v
                        .get("fileName")
                        .and_then(JsonVal::as_str)
                        .unwrap_or("file")
                        .to_owned();
                    let size = v.get("size").and_then(JsonVal::as_u64).unwrap_or(0);
                    let file_type = v
                        .get("fileType")
                        .and_then(JsonVal::as_str)
                        .unwrap_or("application/octet-stream")
                        .to_owned();
                    files.push(LocalSendFileInfo {
                        id,
                        file_name,
                        size,
                        file_type,
                    });
                }
            }
            if files.is_empty() {
                let _ = write_http_json_response(
                    reader.get_mut(),
                    400,
                    "Bad Request",
                    "{\"message\":\"No files offered\"}",
                );
                return;
            }
            let total_bytes: u64 = files.iter().map(|f| f.size).sum();
            let offer = LocalSendIncomingOffer {
                sender_fingerprint: sender_fp,
                sender_alias: sender_alias.clone(),
                sender_model,
                sender_type,
                files: files.clone(),
                total_bytes,
            };
            if !approve(&offer) {
                on_event(LocalSendEvent::IncomingRejected { sender_alias });
                let _ = write_http_json_response(
                    reader.get_mut(),
                    403,
                    "Forbidden",
                    "{\"message\":\"Rejected by user\"}",
                );
                return;
            }

            let session_id = random_hex_token(16);
            let mut expected_tokens = HashMap::new();
            let mut token_pairs = Vec::new();
            for f in files {
                let tok = random_hex_token(16);
                token_pairs.push(format!("\"{}\":\"{}\"", escape_json(&f.id), tok));
                expected_tokens.insert(f.id.clone(), (tok, f));
            }
            if let Ok(mut map) = sessions.lock() {
                // Prune expired sessions (> 30 min)
                let now = Instant::now();
                map.retain(|_, s| now.duration_since(s.created) < Duration::from_secs(1800));
                map.insert(
                    session_id.clone(),
                    ActiveSession {
                        sender_alias,
                        expected_tokens,
                        saved_paths: Vec::new(),
                        total_bytes,
                        received_bytes: 0,
                        created: now,
                    },
                );
            }
            let resp_json = format!(
                "{{\"sessionId\":\"{}\",\"files\":{{{}}}}}",
                session_id,
                token_pairs.join(",")
            );
            let _ = write_http_json_response(reader.get_mut(), 200, "OK", &resp_json);
        }
        ("POST", "/api/localsend/v2/upload") => {
            let sid = head.query.get("sessionId").cloned().unwrap_or_default();
            let fid = head.query.get("fileId").cloned().unwrap_or_default();
            let tok = head.query.get("token").cloned().unwrap_or_default();

            let verified = sessions.lock().ok().and_then(|mut map| {
                let sess = map.get_mut(&sid)?;
                let (expected_tok, finfo) = sess.expected_tokens.get(&fid)?;
                if expected_tok != &tok {
                    return None;
                }
                let alias = sess.sender_alias.clone();
                let total = sess.total_bytes;
                let info = finfo.clone();
                sess.expected_tokens.remove(&fid);
                Some((alias, total, info))
            });
            let Some((sender_alias, total_bytes, finfo)) = verified else {
                let _ = write_http_json_response(
                    reader.get_mut(),
                    403,
                    "Forbidden",
                    "{\"message\":\"Invalid session or token\"}",
                );
                return;
            };

            let Ok(preview_dest) = safe_unique_dest_path(receive_dir, &finfo.file_name) else {
                let _ = write_http_json_response(
                    reader.get_mut(),
                    500,
                    "Internal Server Error",
                    "{\"message\":\"Cannot prepare destination path\"}",
                );
                return;
            };
            let part_name = format!(
                ".{}.{}.sc_part",
                preview_dest
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("ls"),
                random_hex_token(4)
            );
            let part_path = receive_dir.join(part_name);
            let Ok(mut part_file) = File::create(&part_path) else {
                let _ = write_http_json_response(
                    reader.get_mut(),
                    500,
                    "Internal Server Error",
                    "{\"message\":\"Cannot create staging file\"}",
                );
                return;
            };

            let mut file_bytes: u64 = 0;
            let write_res = stream_http_body(&mut reader, &head, None, |chunk| {
                part_file
                    .write_all(chunk)
                    .map_err(|e| format!("Write failed: {e}"))?;
                file_bytes = file_bytes.saturating_add(chunk.len() as u64);
                on_event(LocalSendEvent::IncomingProgress {
                    sender_alias: sender_alias.clone(),
                    file_name: finfo.file_name.clone(),
                    bytes_done: file_bytes,
                    bytes_total: total_bytes.max(file_bytes),
                });
                Ok(())
            });
            let _ = part_file.flush();
            drop(part_file);

            if let Err(err) = write_res {
                let _ = fs::remove_file(&part_path);
                on_event(LocalSendEvent::Error(err));
                let _ = write_http_json_response(
                    reader.get_mut(),
                    500,
                    "Internal Server Error",
                    "{\"message\":\"Upload failed\"}",
                );
                return;
            }

            let commit_res = safe_unique_dest_path(receive_dir, &finfo.file_name).and_then(|dst| {
                fs::rename(&part_path, &dst).map_err(|e| format!("Commit rename failed: {e}"))?;
                Ok(dst)
            });
            let saved_path = match commit_res {
                Ok(p) => p,
                Err(err) => {
                    let _ = fs::remove_file(&part_path);
                    on_event(LocalSendEvent::Error(err));
                    let _ = write_http_json_response(
                        reader.get_mut(),
                        500,
                        "Internal Server Error",
                        "{\"message\":\"Commit failed\"}",
                    );
                    return;
                }
            };

            let completed_event = sessions.lock().ok().and_then(|mut map| {
                let sess = map.get_mut(&sid)?;
                sess.saved_paths.push(saved_path);
                sess.received_bytes = sess.received_bytes.saturating_add(file_bytes);
                if sess.expected_tokens.is_empty() {
                    let done = map.remove(&sid)?;
                    Some(LocalSendEvent::IncomingCompleted {
                        sender_alias: done.sender_alias,
                        saved_paths: done.saved_paths,
                        total_bytes: done.received_bytes,
                    })
                } else {
                    None
                }
            });

            let _ = write_http_json_response(reader.get_mut(), 200, "OK", "{}");
            if let Some(ev) = completed_event {
                on_event(ev);
            }
        }
        ("POST", "/api/localsend/v2/cancel") => {
            let sid = head.query.get("sessionId").cloned().unwrap_or_default();
            if let Ok(mut map) = sessions.lock() {
                map.remove(&sid);
            }
            let _ = write_http_json_response(reader.get_mut(), 200, "OK", "{}");
        }
        _ => {
            let _ = write_http_json_response(
                reader.get_mut(),
                404,
                "Not Found",
                "{\"message\":\"Not found\"}",
            );
        }
    }
}
