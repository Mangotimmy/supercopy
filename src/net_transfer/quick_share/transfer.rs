//! Bidirectional Android Quick Share TCP transfer engine (Receiver Server + Sender Client).

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::core::remote::ssh::cng::{random_bytes, EcdsaP256KeyPair};
use crate::net_transfer::quick_share::mdns::{
    base64url_encode, decode_endpoint_info, encode_endpoint_info, generate_endpoint_id,
    QuickShareDeviceType, QuickShareMdns, QuickSharePeer,
};
use crate::net_transfer::quick_share::proto::{
    self, DecodedOfflineFrame, DecodedSharingFrame, QuickShareFileMeta, CHUNK_FLAG_LAST,
    PAYLOAD_TYPE_BYTES, PAYLOAD_TYPE_FILE, SHARING_RESP_ACCEPT, SHARING_RESP_REJECT,
};
use crate::net_transfer::quick_share::ukey2::{self, Ukey2Session};

const FILE_CHUNK_SIZE: usize = 64 * 1024;
/// Deterministic port range inside SuperCopy's pre-authorized Windows Defender Firewall allow
/// rule (`53318-53350`) and non-overlapping with `WebRemoteServer` (`53320-53340`), preventing
/// both silent inbound TCP firewall drops and wildcard/loopback port shadowing on Windows.
pub const QUICK_SHARE_PORT_MIN: u16 = 53341;
pub const QUICK_SHARE_PORT_MAX: u16 = 53350;

/// Active ephemeral Quick Share QR pairing session (`https://quickshare.google/qrcode#key=...`).
pub struct QuickShareQrSession {
    pub keypair: Arc<EcdsaP256KeyPair>,
    pub url: String,
}

impl QuickShareQrSession {
    pub fn generate() -> Result<Self, String> {
        let kp = EcdsaP256KeyPair::generate()?;
        let compressed = kp.compressed_sec1_public_key();
        let key_b64 = base64url_encode(&compressed);
        let url = format!("https://quickshare.google/qrcode#key={key_b64}");
        Ok(Self {
            keypair: Arc::new(kp),
            url,
        })
    }
}

/// Binds the Quick Share receiver inside `53320..=53349` (firewall-friendly), falling back to `:0`.
pub fn bind_quick_share_listener(bind_ip: Ipv4Addr) -> Result<TcpListener, String> {
    for port in QUICK_SHARE_PORT_MIN..=QUICK_SHARE_PORT_MAX {
        if let Ok(l) = TcpListener::bind((bind_ip, port)) {
            return Ok(l);
        }
    }
    TcpListener::bind((bind_ip, 0)).map_err(|e| format!("Quick Share TCP bind failed: {e}"))
}

/// Summary of an incoming Quick Share offer presented to the approval callback.
#[derive(Debug, Clone)]
pub struct QuickShareIncomingOffer {
    pub sender_id: String,
    pub sender_name: String,
    pub auth_pin: String,
    pub files: Vec<QuickShareFileMeta>,
    pub total_bytes: u64,
}

/// Callback invoked when a remote Android device offers files.
/// Returns `true` to accept and receive, `false` to reject.
pub type QuickShareApprovalFn = Arc<dyn Fn(&QuickShareIncomingOffer) -> bool + Send + Sync>;

/// Callback invoked for progress / completion notifications.
#[derive(Debug, Clone)]
pub enum QuickShareEvent {
    IncomingProgress {
        sender_name: String,
        file_name: String,
        bytes_done: u64,
        bytes_total: u64,
    },
    IncomingCompleted {
        sender_name: String,
        saved_paths: Vec<PathBuf>,
        total_bytes: u64,
    },
    IncomingRejected {
        sender_name: String,
    },
    IncomingText {
        sender_name: String,
        text: String,
    },
    Error(String),
}

pub type QuickShareEventFn = Arc<dyn Fn(QuickShareEvent) + Send + Sync>;

/// Allocates a non-clobbering safe destination path in `dest_dir` (never overwrites existing files).
pub fn safe_unique_dest_path(dest_dir: &Path, raw_name: &str) -> Result<PathBuf, String> {
    let clean = sanitize_incoming_filename(raw_name);
    fs::create_dir_all(dest_dir)
        .map_err(|e| format!("Cannot create receive directory '{}': {e}", dest_dir.display()))?;
    let candidate = dest_dir.join(&clean);
    if !candidate.exists() {
        return Ok(candidate);
    }
    let stem = Path::new(&clean)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("file");
    let ext = Path::new(&clean).extension().and_then(|e| e.to_str());
    for n in 1..=9999u32 {
        let name = match ext {
            Some(e) if !e.is_empty() => format!("{stem} ({n}).{e}"),
            _ => format!("{stem} ({n})"),
        };
        let next = dest_dir.join(name);
        if !next.exists() {
            return Ok(next);
        }
    }
    Err(format!("Too many duplicate filenames for '{clean}'"))
}

/// Strips directory traversal, control chars, illegal Windows characters, and reserved DOS names.
pub fn sanitize_incoming_filename(raw: &str) -> String {
    let leaf = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .trim();
    let mut cleaned: String = leaf
        .chars()
        .filter(|&c| !c.is_control() && !matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'))
        .collect();
    while cleaned.ends_with('.') || cleaned.ends_with(' ') {
        cleaned.pop();
    }
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        return "received_file".to_owned();
    }
    let stem_upper = Path::new(&cleaned)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_uppercase();
    let is_reserved = matches!(
        stem_upper.as_str(),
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
    );
    if is_reserved {
        cleaned.insert(0, '_');
    }
    if cleaned.len() > 200 {
        let mut end = 200;
        while end > 0 && !cleaned.is_char_boundary(end) {
            end -= 1;
        }
        cleaned.truncate(end);
    }
    cleaned
}

/// Running Quick Share receiver + mDNS discovery handle. Stops cleanly on `Drop`.
pub struct QuickShareServer {
    pub endpoint_id: String,
    pub listen_addr: SocketAddr,
    mdns: Option<QuickShareMdns>,
    qr_session: Arc<Mutex<Option<Arc<QuickShareQrSession>>>>,
    stop: Arc<AtomicBool>,
    accept_thread: Option<JoinHandle<()>>,
}

impl QuickShareServer {
    /// Starts the Quick Share receiver on `53320..=53349` (firewall-safe) and registers mDNS.
    /// Set `enable_mdns = false` in isolated loopback tests.
    pub fn start(
        device_name: String,
        receive_dir: PathBuf,
        bind_ip: Ipv4Addr,
        advertise_ips: &[Ipv4Addr],
        enable_mdns: bool,
        approve: QuickShareApprovalFn,
        on_event: QuickShareEventFn,
    ) -> Result<Self, String> {
        let endpoint_id = generate_endpoint_id();
        let listener = bind_quick_share_listener(bind_ip)?;
        let listen_addr = listener
            .local_addr()
            .map_err(|e| format!("Quick Share local_addr failed: {e}"))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("Quick Share set_nonblocking failed: {e}"))?;

        let mdns = if enable_mdns {
            Some(QuickShareMdns::start(
                &endpoint_id,
                &device_name,
                listen_addr.port(),
                advertise_ips,
            )?)
        } else {
            None
        };
        let adv_list = advertise_ips
            .iter()
            .map(|ip| ip.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        crate::platform::console::log_event(
            "QuickShare",
            &format!(
                "Receiver listening on {} (ep={}, advertised_ips=[{}])",
                listen_addr, endpoint_id, adv_list
            ),
        );

        let qr_session: Arc<Mutex<Option<Arc<QuickShareQrSession>>>> = Arc::new(Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let qr_bg = Arc::clone(&qr_session);
        let accept_thread = thread::Builder::new()
            .name("sc-qs-accept".to_owned())
            .spawn(move || {
                while !stop_bg.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((stream, peer_addr)) => {
                            crate::platform::console::log_event(
                                "QuickShare",
                                &format!("Incoming TCP connection from {peer_addr}"),
                            );
                            let dir = receive_dir.clone();
                            let appr = Arc::clone(&approve);
                            let ev = Arc::clone(&on_event);
                            let stop_conn = Arc::clone(&stop_bg);
                            let qr_conn = Arc::clone(&qr_bg);
                            let _ = thread::Builder::new()
                                .name("sc-qs-conn".to_owned())
                                .spawn(move || {
                                    if let Err(err) = handle_incoming_connection(
                                        stream, &dir, appr, &ev, &stop_conn, &qr_conn,
                                    ) {
                                        crate::platform::console::log_event(
                                            "QuickShare",
                                            &format!("Incoming session error ({peer_addr}): {err}"),
                                        );
                                        ev(QuickShareEvent::Error(err));
                                    }
                                });
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(60));
                        }
                        Err(_) => {
                            thread::sleep(Duration::from_millis(100));
                        }
                    }
                }
            })
            .map_err(|e| format!("Quick Share accept thread failed: {e}"))?;

        Ok(Self {
            endpoint_id,
            listen_addr,
            mdns,
            qr_session,
            stop,
            accept_thread: Some(accept_thread),
        })
    }

    pub fn update_advertise_ips(&mut self, advertise_ips: &[Ipv4Addr]) {
        if let Some(m) = self.mdns.as_mut() {
            m.update_addresses(advertise_ips);
        }
    }

    pub fn generate_qr_session(&self) -> Result<String, String> {
        let sess = Arc::new(QuickShareQrSession::generate()?);
        let url = sess.url.clone();
        if let Ok(mut g) = self.qr_session.lock() {
            *g = Some(sess);
        }
        Ok(url)
    }

    pub fn qr_session_url(&self) -> Option<String> {
        self.qr_session
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|s| s.url.clone()))
    }

    pub fn clear_qr_session(&self) {
        if let Ok(mut g) = self.qr_session.lock() {
            *g = None;
        }
    }

    pub fn discovered_peers(&self) -> Vec<QuickSharePeer> {
        self.mdns
            .as_ref()
            .map(QuickShareMdns::snapshot)
            .unwrap_or_default()
    }
}

impl Drop for QuickShareServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.mdns = None;
        if let Some(h) = self.accept_thread.take() {
            let _ = h.join();
        }
    }
}

fn send_encrypted_sharing_bytes(
    session: &mut Ukey2Session,
    stream: &mut TcpStream,
    payload_id: i64,
    sharing_bytes: &[u8],
) -> Result<(), String> {
    let data_frame = proto::encode_payload_transfer_chunk(
        payload_id,
        PAYLOAD_TYPE_BYTES,
        sharing_bytes.len() as i64,
        0,
        0,
        sharing_bytes,
    );
    session.write_encrypted(stream, &data_frame)?;
    let last_frame = proto::encode_payload_transfer_chunk(
        payload_id,
        PAYLOAD_TYPE_BYTES,
        sharing_bytes.len() as i64,
        sharing_bytes.len() as i64,
        CHUNK_FLAG_LAST,
        &[],
    );
    session.write_encrypted(stream, &last_frame)
}

fn next_payload_id() -> i64 {
    let mut b = [0u8; 8];
    let _ = random_bytes(&mut b);
    (i64::from_le_bytes(b) & 0x7FFF_FFFF_FFFF_FFFF).max(1)
}

fn read_peer_connection_response(stream: &mut TcpStream) -> Result<(), String> {
    for _ in 0..8 {
        let peer_resp_raw = proto::read_length_prefixed(stream)?;
        match proto::decode_offline_frame(&peer_resp_raw)? {
            DecodedOfflineFrame::ConnectionResponse { accepted: true } => return Ok(()),
            DecodedOfflineFrame::KeepAlive { ack } => {
                if !ack {
                    let _ = proto::write_length_prefixed(stream, &proto::encode_keep_alive(true));
                }
            }
            other => return Err(format!("Peer did not accept Nearby connection: {other:?}")),
        }
    }
    Err("Timed out waiting for Nearby ConnectionResponse".to_owned())
}

fn handle_incoming_connection(
    mut stream: TcpStream,
    receive_dir: &Path,
    approve: QuickShareApprovalFn,
    on_event: &QuickShareEventFn,
    stop: &AtomicBool,
    qr_session: &Arc<Mutex<Option<Arc<QuickShareQrSession>>>>,
) -> Result<(), String> {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(60)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));

    // 1. Plaintext ConnectionRequest
    let raw_req = proto::read_length_prefixed(&mut stream)?;
    let (sender_id, sender_name) = match proto::decode_offline_frame(&raw_req)? {
        DecodedOfflineFrame::ConnectionRequest {
            endpoint_id,
            endpoint_name,
            endpoint_info,
        } => {
            let parsed_name = decode_endpoint_info(&endpoint_info)
                .map(|(_, n)| n)
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| {
                    if endpoint_name.is_empty() {
                        format!("Android ({endpoint_id})")
                    } else {
                        endpoint_name
                    }
                });
            (endpoint_id, parsed_name)
        }
        other => return Err(format!("Expected ConnectionRequest, got {other:?}")),
    };

    // 2. UKEY2 P-256 handshake
    let mut session = ukey2::handshake_server(&mut stream)?;
    crate::platform::console::log_event(
        "QuickShare",
        &format!(
            "UKEY2 handshake OK from '{}' (ep={}, PIN={})",
            sender_name, sender_id, session.auth_pin
        ),
    );

    // 3. Plaintext OfflineFrame ConnectionResponse exchange
    let resp_ok = proto::encode_connection_response(true);
    proto::write_length_prefixed(&mut stream, &resp_ok)?;
    read_peer_connection_response(&mut stream)?;

    // 4. Encrypted Quick Share protocol loop
    let mut bytes_reassembly: HashMap<i64, Vec<u8>> = HashMap::new();
    let mut expected_files: HashMap<i64, QuickShareFileMeta> = HashMap::new();
    let mut expected_texts: HashMap<i64, String> = HashMap::new();
    let mut open_parts: HashMap<i64, (PathBuf, File, u64, String)> = HashMap::new();
    let mut saved_paths: Vec<PathBuf> = Vec::new();
    let mut total_expected_bytes: u64 = 0;
    let mut total_received_bytes: u64 = 0;
    let mut paired_key_sent = false;
    let mut offer_accepted = false;

    let cleanup_parts = |parts: &mut HashMap<i64, (PathBuf, File, u64, String)>| {
        for (_, (part_path, file, _, _)) in parts.drain() {
            drop(file);
            let _ = fs::remove_file(&part_path);
        }
    };

    loop {
        if stop.load(Ordering::Acquire) {
            cleanup_parts(&mut open_parts);
            return Ok(());
        }
        let plain = match session.read_encrypted(&mut stream) {
            Ok(p) => p,
            Err(e) => {
                cleanup_parts(&mut open_parts);
                if offer_accepted && !saved_paths.is_empty() && expected_files.is_empty() {
                    return Ok(());
                }
                return Err(e);
            }
        };
        match proto::decode_offline_frame(&plain)? {
            DecodedOfflineFrame::KeepAlive { ack } => {
                if !ack {
                    let _ = session.write_encrypted(&mut stream, &proto::encode_keep_alive(true));
                }
            }
            DecodedOfflineFrame::Disconnection => {
                cleanup_parts(&mut open_parts);
                break;
            }
            DecodedOfflineFrame::PayloadControlCancel { payload_id } => {
                if let Some((part_path, file, _, _)) = open_parts.remove(&payload_id) {
                    drop(file);
                    let _ = fs::remove_file(&part_path);
                }
                expected_files.remove(&payload_id);
            }
            DecodedOfflineFrame::PayloadChunk {
                payload_id,
                payload_type,
                offset: _,
                is_last,
                body,
                ..
            } => {
                if payload_type == PAYLOAD_TYPE_BYTES {
                    let buf = bytes_reassembly.entry(payload_id).or_default();
                    if !body.is_empty() {
                        buf.extend_from_slice(&body);
                    }
                    if !is_last {
                        continue;
                    }
                    let full = bytes_reassembly.remove(&payload_id).unwrap_or_default();

                    if expected_texts.remove(&payload_id).is_some() {
                        let text = String::from_utf8_lossy(&full).into_owned();
                        on_event(QuickShareEvent::IncomingText {
                            sender_name: sender_name.clone(),
                            text,
                        });
                        continue;
                    }

                    match proto::decode_sharing_frame(&full)? {
                        DecodedSharingFrame::PairedKeyEncryption { .. } => {
                            if !paired_key_sent {
                                paired_key_sent = true;
                                let mut dummy_sig = [0u8; 72];
                                let mut dummy_hash = [0u8; 6];
                                let _ = random_bytes(&mut dummy_sig);
                                let _ = random_bytes(&mut dummy_hash);
                                let qr_sig = qr_session
                                    .lock()
                                    .ok()
                                    .and_then(|g| g.clone())
                                    .and_then(|qs| {
                                        qs.keypair
                                            .sign_ieee_p1363_sha256(&session.auth_string)
                                            .ok()
                                    });
                                let pke = proto::encode_sharing_paired_key_encryption_with_qr(
                                    &dummy_sig,
                                    &dummy_hash,
                                    qr_sig.as_ref().map(|s| s.as_slice()),
                                );
                                send_encrypted_sharing_bytes(
                                    &mut session,
                                    &mut stream,
                                    next_payload_id(),
                                    &pke,
                                )?;
                            }
                            let pkr = proto::encode_sharing_paired_key_result(3); // UNABLE
                            send_encrypted_sharing_bytes(
                                &mut session,
                                &mut stream,
                                next_payload_id(),
                                &pkr,
                            )?;
                        }
                        DecodedSharingFrame::PairedKeyResult { .. } => {}
                        DecodedSharingFrame::Introduction { files, texts } => {
                            total_expected_bytes = files.iter().map(|f| f.size).sum();
                            crate::platform::console::log_event(
                                "QuickShare",
                                &format!(
                                    "Introduction from '{}': {} file(s), {} text(s), {} bytes",
                                    sender_name,
                                    files.len(),
                                    texts.len(),
                                    total_expected_bytes
                                ),
                            );
                            let offer = QuickShareIncomingOffer {
                                sender_id: sender_id.clone(),
                                sender_name: sender_name.clone(),
                                auth_pin: session.auth_pin.clone(),
                                files: files.clone(),
                                total_bytes: total_expected_bytes,
                            };
                            let (tx_appr, rx_appr) = mpsc::channel::<bool>();
                            let appr_cb = Arc::clone(&approve);
                            let offer_bg = offer.clone();
                            let _ = thread::Builder::new()
                                .name("sc-qs-approve".to_owned())
                                .spawn(move || {
                                    let _ = tx_appr.send(appr_cb(&offer_bg));
                                });
                            let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
                            let mut peer_aborted = false;
                            let accepted = loop {
                                if stop.load(Ordering::Acquire) {
                                    break false;
                                }
                                match rx_appr.try_recv() {
                                    Ok(dec) => break dec,
                                    Err(mpsc::TryRecvError::Disconnected) => break false,
                                    Err(mpsc::TryRecvError::Empty) => {}
                                }
                                let mut peek_b = [0u8; 1];
                                match stream.peek(&mut peek_b) {
                                    Ok(0) => {
                                        peer_aborted = true;
                                        break false;
                                    }
                                    Ok(_) => {
                                        let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
                                        if let Ok(p) = session.read_encrypted(&mut stream) {
                                            match proto::decode_offline_frame(&p) {
                                                Ok(DecodedOfflineFrame::KeepAlive { ack }) => {
                                                    if !ack {
                                                        let _ = session.write_encrypted(
                                                            &mut stream,
                                                            &proto::encode_keep_alive(true),
                                                        );
                                                    }
                                                }
                                                Ok(DecodedOfflineFrame::Disconnection) => {
                                                    peer_aborted = true;
                                                    break false;
                                                }
                                                _ => {}
                                            }
                                        }
                                        let _ =
                                            stream.set_read_timeout(Some(Duration::from_millis(250)));
                                    }
                                    Err(e)
                                        if e.kind() == std::io::ErrorKind::WouldBlock
                                            || e.kind() == std::io::ErrorKind::TimedOut => {}
                                    Err(_) => {
                                        peer_aborted = true;
                                        break false;
                                    }
                                }
                            };
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(60)));
                            if peer_aborted {
                                cleanup_parts(&mut open_parts);
                                return Ok(());
                            }
                            let resp = proto::encode_sharing_response(if accepted {
                                SHARING_RESP_ACCEPT
                            } else {
                                SHARING_RESP_REJECT
                            });
                            send_encrypted_sharing_bytes(
                                &mut session,
                                &mut stream,
                                next_payload_id(),
                                &resp,
                            )?;
                            if !accepted {
                                on_event(QuickShareEvent::IncomingRejected {
                                    sender_name: sender_name.clone(),
                                });
                                let _ = session
                                    .write_encrypted(&mut stream, &proto::encode_disconnection());
                                return Ok(());
                            }
                            offer_accepted = true;
                            for f in files {
                                expected_files.insert(f.payload_id, f);
                            }
                            for tm in texts {
                                expected_texts.insert(tm.payload_id, tm.title);
                            }
                            if expected_files.is_empty() && expected_texts.is_empty() {
                                break;
                            }
                        }
                        DecodedSharingFrame::Cancel => {
                            cleanup_parts(&mut open_parts);
                            return Ok(());
                        }
                        _ => {}
                    }
                } else if payload_type == PAYLOAD_TYPE_FILE {
                    if !offer_accepted {
                        return Err("Received file payload before offer acceptance".to_owned());
                    }
                    if !open_parts.contains_key(&payload_id) {
                        let Some(meta) = expected_files.get(&payload_id).cloned() else {
                            continue;
                        };
                        let final_path = safe_unique_dest_path(receive_dir, &meta.name)?;
                        let part_name = format!(
                            ".{}.{}.sc_part",
                            final_path
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or("qs"),
                            payload_id.unsigned_abs()
                        );
                        let part_path = receive_dir.join(part_name);
                        let f = File::create(&part_path)
                            .map_err(|e| format!("Cannot create staging file: {e}"))?;
                        open_parts.insert(payload_id, (part_path, f, 0, meta.name));
                    }
                    if let Some((_, file, written, fname)) = open_parts.get_mut(&payload_id) {
                        if !body.is_empty() {
                            file.write_all(&body)
                                .map_err(|e| format!("Write Quick Share chunk failed: {e}"))?;
                            *written = written.saturating_add(body.len() as u64);
                            total_received_bytes =
                                total_received_bytes.saturating_add(body.len() as u64);
                            on_event(QuickShareEvent::IncomingProgress {
                                sender_name: sender_name.clone(),
                                file_name: fname.clone(),
                                bytes_done: total_received_bytes,
                                bytes_total: total_expected_bytes.max(total_received_bytes),
                            });
                        }
                    }
                    if is_last {
                        if let Some((part_path, mut file, _, fname)) = open_parts.remove(&payload_id)
                        {
                            let _ = file.flush();
                            drop(file);
                            let final_path = safe_unique_dest_path(receive_dir, &fname)?;
                            fs::rename(&part_path, &final_path).map_err(|e| {
                                let _ = fs::remove_file(&part_path);
                                format!("Commit Quick Share file failed: {e}")
                            })?;
                            saved_paths.push(final_path);
                        }
                        expected_files.remove(&payload_id);
                        if expected_files.is_empty() && expected_texts.is_empty() {
                            on_event(QuickShareEvent::IncomingCompleted {
                                sender_name: sender_name.clone(),
                                saved_paths: saved_paths.clone(),
                                total_bytes: total_received_bytes,
                            });
                            let _ = session
                                .write_encrypted(&mut stream, &proto::encode_disconnection());
                            return Ok(());
                        }
                    }
                }
            }
            _ => {}
        }
    }

    cleanup_parts(&mut open_parts);
    if !saved_paths.is_empty() {
        on_event(QuickShareEvent::IncomingCompleted {
            sender_name,
            saved_paths,
            total_bytes: total_received_bytes,
        });
    }
    Ok(())
}

/// Sends one or more local files to a discovered Android Quick Share peer over TCP + UKEY2.
pub fn send_files_to_quick_share_peer(
    peer_addr: SocketAddr,
    local_device_name: &str,
    files: &[PathBuf],
    on_pin: impl Fn(&str),
    on_progress: impl Fn(&str, u64, u64),
    cancel: &AtomicBool,
) -> Result<u64, String> {
    if files.is_empty() {
        return Err("No files selected to send".to_owned());
    }
    let mut file_metas = Vec::with_capacity(files.len());
    let mut total_bytes: u64 = 0;
    for (idx, p) in files.iter().enumerate() {
        let meta = fs::metadata(p).map_err(|e| format!("Cannot read '{}': {e}", p.display()))?;
        if !meta.is_file() {
            return Err(format!("Quick Share requires regular files: '{}'", p.display()));
        }
        let name = p
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file")
            .to_owned();
        let size = meta.len();
        total_bytes = total_bytes.saturating_add(size);
        file_metas.push(QuickShareFileMeta {
            id: (idx as i64) + 1,
            payload_id: next_payload_id(),
            name: name.clone(),
            size,
            mime_type: proto::guess_mime_type(&name).to_owned(),
        });
    }

    let mut stream = TcpStream::connect_timeout(&peer_addr, Duration::from_secs(10))
        .map_err(|e| format!("Cannot connect to Quick Share peer {peer_addr}: {e}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(60)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));

    // 1. Plaintext ConnectionRequest
    let endpoint_id = generate_endpoint_id();
    let endpoint_info = encode_endpoint_info(local_device_name, QuickShareDeviceType::Laptop);
    let req = proto::encode_connection_request(&endpoint_id, local_device_name, &endpoint_info, 1);
    proto::write_length_prefixed(&mut stream, &req)?;

    // 2. UKEY2 Client Handshake
    let mut session = ukey2::handshake_client(&mut stream)?;
    on_pin(&session.auth_pin);

    // 3. Plaintext Nearby ConnectionResponse exchange
    let resp_ok = proto::encode_connection_response(true);
    proto::write_length_prefixed(&mut stream, &resp_ok)?;
    read_peer_connection_response(&mut stream)?;

    // 4. Send PairedKeyEncryption (public/non-contact handshake)
    let mut dummy_sig = [0u8; 72];
    let mut dummy_hash = [0u8; 6];
    let _ = random_bytes(&mut dummy_sig);
    let _ = random_bytes(&mut dummy_hash);
    let pke = proto::encode_sharing_paired_key_encryption(&dummy_sig, &dummy_hash);
    send_encrypted_sharing_bytes(&mut session, &mut stream, next_payload_id(), &pke)?;

    // Wait for BOTH peer's PairedKeyEncryption and PairedKeyResult before sending IntroductionFrame
    let mut bytes_acc: HashMap<i64, Vec<u8>> = HashMap::new();
    let mut got_peer_pke = false;
    let mut got_peer_pkr = false;
    let mut sent_intro = false;
    loop {
        if cancel.load(Ordering::Acquire) {
            let _ = send_encrypted_sharing_bytes(
                &mut session,
                &mut stream,
                next_payload_id(),
                &proto::encode_sharing_cancel(),
            );
            return Err("Transfer cancelled".to_owned());
        }
        let plain = session.read_encrypted(&mut stream)?;
        match proto::decode_offline_frame(&plain)? {
            DecodedOfflineFrame::KeepAlive { ack } => {
                if !ack {
                    let _ = session.write_encrypted(&mut stream, &proto::encode_keep_alive(true));
                }
            }
            DecodedOfflineFrame::Disconnection => {
                return Err("Peer disconnected before accepting files".to_owned());
            }
            DecodedOfflineFrame::PayloadChunk {
                payload_id,
                payload_type: PAYLOAD_TYPE_BYTES,
                is_last,
                body,
                ..
            } => {
                let buf = bytes_acc.entry(payload_id).or_default();
                buf.extend_from_slice(&body);
                if !is_last {
                    continue;
                }
                let full = bytes_acc.remove(&payload_id).unwrap_or_default();
                match proto::decode_sharing_frame(&full)? {
                    DecodedSharingFrame::PairedKeyEncryption { .. } => {
                        got_peer_pke = true;
                        let pkr = proto::encode_sharing_paired_key_result(3);
                        send_encrypted_sharing_bytes(
                            &mut session,
                            &mut stream,
                            next_payload_id(),
                            &pkr,
                        )?;
                        if got_peer_pkr && !sent_intro {
                            sent_intro = true;
                            let intro = proto::encode_sharing_introduction(&file_metas);
                            send_encrypted_sharing_bytes(
                                &mut session,
                                &mut stream,
                                next_payload_id(),
                                &intro,
                            )?;
                        }
                    }
                    DecodedSharingFrame::PairedKeyResult { .. } => {
                        got_peer_pkr = true;
                        if got_peer_pke && !sent_intro {
                            sent_intro = true;
                            let intro = proto::encode_sharing_introduction(&file_metas);
                            send_encrypted_sharing_bytes(
                                &mut session,
                                &mut stream,
                                next_payload_id(),
                                &intro,
                            )?;
                        }
                    }
                    DecodedSharingFrame::Response { status } => {
                        if status == SHARING_RESP_ACCEPT {
                            break;
                        }
                        return Err(match status {
                            SHARING_RESP_REJECT => "Recipient declined the Quick Share transfer".to_owned(),
                            proto::SHARING_RESP_NOT_ENOUGH_SPACE => {
                                "Recipient device does not have enough storage space".to_owned()
                            }
                            other => format!("Recipient rejected transfer (status {other})"),
                        });
                    }
                    DecodedSharingFrame::Cancel => {
                        return Err("Recipient cancelled the transfer".to_owned());
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    // 5. Stream file payloads (periodically polling KeepAlive / Cancel so large files never drop)
    let mut sent_total: u64 = 0;
    let mut buf = vec![0u8; FILE_CHUNK_SIZE];
    let mut chunk_counter: u32 = 0;
    for (path, meta) in files.iter().zip(file_metas.iter()) {
        let mut f = File::open(path).map_err(|e| format!("Open '{}' failed: {e}", path.display()))?;
        let mut offset: u64 = 0;
        loop {
            if cancel.load(Ordering::Acquire) {
                let _ = send_encrypted_sharing_bytes(
                    &mut session,
                    &mut stream,
                    next_payload_id(),
                    &proto::encode_sharing_cancel(),
                );
                return Err("Transfer cancelled".to_owned());
            }
            chunk_counter = chunk_counter.wrapping_add(1);
            if (chunk_counter & 0x0F) == 0 {
                let _ = stream.set_nonblocking(true);
                let mut peek_b = [0u8; 1];
                let has_data = matches!(stream.peek(&mut peek_b), Ok(n) if n > 0);
                let _ = stream.set_nonblocking(false);
                if has_data {
                    if let Ok(plain) = session.read_encrypted(&mut stream) {
                        match proto::decode_offline_frame(&plain) {
                            Ok(DecodedOfflineFrame::KeepAlive { ack }) => {
                                if !ack {
                                    let _ = session
                                        .write_encrypted(&mut stream, &proto::encode_keep_alive(true));
                                }
                            }
                            Ok(DecodedOfflineFrame::Disconnection) => {
                                return Err("Recipient disconnected during transfer".to_owned());
                            }
                            _ => {}
                        }
                    }
                }
            }
            let n = f
                .read(&mut buf)
                .map_err(|e| format!("Read '{}' failed: {e}", path.display()))?;
            if n == 0 {
                break;
            }
            let frame = proto::encode_payload_transfer_chunk(
                meta.payload_id,
                PAYLOAD_TYPE_FILE,
                meta.size as i64,
                offset as i64,
                0,
                &buf[..n],
            );
            session.write_encrypted(&mut stream, &frame)?;
            offset += n as u64;
            sent_total += n as u64;
            on_progress(&meta.name, sent_total, total_bytes.max(1));
        }
        // Send final LAST_CHUNK marker
        let last_frame = proto::encode_payload_transfer_chunk(
            meta.payload_id,
            PAYLOAD_TYPE_FILE,
            meta.size as i64,
            offset as i64,
            CHUNK_FLAG_LAST,
            &[],
        );
        session.write_encrypted(&mut stream, &last_frame)?;
    }

    let _ = session.write_encrypted(&mut stream, &proto::encode_disconnection());
    Ok(sent_total)
}
