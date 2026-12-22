//! LocalSend v2 HTTP/HTTPS client (`register`, `prepare-upload`, streaming `upload`, `cancel`).

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::core::remote::ftp::SchannelStream;
use crate::net_transfer::local_tls::connect_local_tls_client;
use crate::net_transfer::localsend::protocol::{
    encode_info_json, escape_json, parse_json, percent_encode, JsonVal, LocalSendDeviceInfo,
    LocalSendPeer,
};
use crate::net_transfer::quick_share::proto::guess_mime_type;

enum ClientTransport {
    Plain(TcpStream),
    Tls(Box<SchannelStream>),
}

impl Read for ClientTransport {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            ClientTransport::Plain(s) => s.read(buf),
            ClientTransport::Tls(s) => s.read(buf),
        }
    }
}

impl Write for ClientTransport {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            ClientTransport::Plain(s) => s.write(buf),
            ClientTransport::Tls(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            ClientTransport::Plain(s) => s.flush(),
            ClientTransport::Tls(s) => s.flush(),
        }
    }
}

fn connect_peer(peer: &LocalSendPeer) -> Result<ClientTransport, String> {
    let addr = SocketAddr::new(peer.ip.into(), peer.port);
    let tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(8))
        .map_err(|e| format!("Connect LocalSend {addr} failed: {e}"))?;
    let _ = tcp.set_read_timeout(Some(Duration::from_secs(60)));
    let _ = tcp.set_write_timeout(Some(Duration::from_secs(30)));
    if peer.protocol.eq_ignore_ascii_case("https") {
        let host = peer.ip.to_string();
        let tls = connect_local_tls_client(tcp, &host)?;
        Ok(ClientTransport::Tls(Box::new(tls)))
    } else {
        Ok(ClientTransport::Plain(tcp))
    }
}

fn read_http_response(stream: &mut ClientTransport) -> Result<(u16, String), String> {
    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    let n = reader
        .read_line(&mut status_line)
        .map_err(|e| format!("LocalSend read status failed: {e}"))?;
    if n == 0 {
        return Err("LocalSend peer closed connection".to_owned());
    }
    let code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| format!("Malformed LocalSend status line '{}'", status_line.trim()))?;

    let mut content_length: Option<usize> = None;
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .map_err(|e| format!("LocalSend read headers failed: {e}"))?;
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                content_length = v.trim().parse::<usize>().ok();
            }
        }
    }

    let mut body = Vec::new();
    if let Some(len) = content_length {
        body.resize(len.min(4 * 1024 * 1024), 0);
        if !body.is_empty() {
            let _ = reader.read_exact(&mut body);
        }
    } else {
        let _ = reader.take(1024 * 1024).read_to_end(&mut body);
    }
    Ok((code, String::from_utf8_lossy(&body).into_owned()))
}

/// Announces our PC directly to a newly discovered LocalSend peer (`POST /api/localsend/v2/register`).
pub fn register_with_peer(
    peer: &LocalSendPeer,
    local_info: &LocalSendDeviceInfo,
) -> Result<(), String> {
    let mut conn = connect_peer(peer)?;
    let body = encode_info_json(local_info, None);
    let req = format!(
        "POST /api/localsend/v2/register HTTP/1.1\r\nHost: {}:{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        peer.ip,
        peer.port,
        body.len(),
        body
    );
    conn.write_all(req.as_bytes())
        .and_then(|()| conn.flush())
        .map_err(|e| format!("LocalSend register write failed: {e}"))?;
    let (status, _) = read_http_response(&mut conn)?;
    if (200..300).contains(&status) {
        Ok(())
    } else {
        Err(format!("LocalSend register returned HTTP {status}"))
    }
}

/// Sends one or more local files to a discovered LocalSend v2 peer (iPhone/iPad/Mac/Android/Linux).
pub fn send_files_to_localsend_peer(
    peer: &LocalSendPeer,
    local_info: &LocalSendDeviceInfo,
    files: &[PathBuf],
    on_progress: impl Fn(&str, u64, u64),
    cancel: &AtomicBool,
) -> Result<u64, String> {
    if files.is_empty() {
        return Err("No files selected to send".to_owned());
    }
    let mut entries: Vec<(String, String, u64, String, PathBuf)> = Vec::with_capacity(files.len());
    let mut total_bytes: u64 = 0;
    for (idx, p) in files.iter().enumerate() {
        let meta = fs::metadata(p).map_err(|e| format!("Cannot read '{}': {e}", p.display()))?;
        if !meta.is_file() {
            return Err(format!("LocalSend requires regular files: '{}'", p.display()));
        }
        let name = p
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file")
            .to_owned();
        let size = meta.len();
        total_bytes = total_bytes.saturating_add(size);
        let fid = format!("f{}", idx + 1);
        let mime = guess_mime_type(&name).to_owned();
        entries.push((fid, name, size, mime, p.clone()));
    }

    // 1. POST /api/localsend/v2/prepare-upload
    let files_json = entries
        .iter()
        .map(|(fid, name, size, mime, _)| {
            format!(
                "\"{}\":{{\"id\":\"{}\",\"fileName\":\"{}\",\"size\":{},\"fileType\":\"{}\"}}",
                escape_json(fid),
                escape_json(fid),
                escape_json(name),
                size,
                escape_json(mime),
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    let prep_body = format!(
        "{{\"info\":{},\"files\":{{{}}}}}",
        encode_info_json(local_info, None),
        files_json
    );
    let mut conn = connect_peer(peer)?;
    let prep_req = format!(
        "POST /api/localsend/v2/prepare-upload HTTP/1.1\r\nHost: {}:{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        peer.ip,
        peer.port,
        prep_body.len(),
        prep_body
    );
    conn.write_all(prep_req.as_bytes())
        .and_then(|()| conn.flush())
        .map_err(|e| format!("LocalSend prepare-upload write failed: {e}"))?;
    let (status, resp_body) = read_http_response(&mut conn)?;
    if status == 403 {
        return Err("Recipient declined the LocalSend transfer".to_owned());
    }
    if !(200..300).contains(&status) {
        return Err(format!("LocalSend prepare-upload failed (HTTP {status}): {resp_body}"));
    }
    let parsed = parse_json(&resp_body)?;
    let session_id = parsed
        .get("sessionId")
        .and_then(JsonVal::as_str)
        .ok_or("LocalSend prepare-upload missing sessionId")?
        .to_owned();
    let tokens_map = parsed
        .get("files")
        .and_then(JsonVal::as_obj)
        .ok_or("LocalSend prepare-upload missing files token map")?;

    // 2. Stream each accepted file via POST /api/localsend/v2/upload
    let mut sent_total: u64 = 0;
    let mut buf = vec![0u8; 64 * 1024];
    for (fid, name, size, _mime, path) in &entries {
        let Some(token) = tokens_map.get(fid).and_then(JsonVal::as_str) else {
            continue;
        };
        if cancel.load(Ordering::Acquire) {
            let _ = cancel_session(peer, &session_id);
            return Err("Transfer cancelled".to_owned());
        }
        let mut up_conn = connect_peer(peer)?;
        let header = format!(
            "POST /api/localsend/v2/upload?sessionId={}&fileId={}&token={} HTTP/1.1\r\nHost: {}:{}\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            percent_encode(&session_id),
            percent_encode(fid),
            percent_encode(token),
            peer.ip,
            peer.port,
            size
        );
        up_conn
            .write_all(header.as_bytes())
            .map_err(|e| format!("LocalSend upload header failed: {e}"))?;

        let mut f = File::open(path).map_err(|e| format!("Open '{}' failed: {e}", path.display()))?;
        loop {
            if cancel.load(Ordering::Acquire) {
                let _ = cancel_session(peer, &session_id);
                return Err("Transfer cancelled".to_owned());
            }
            let n = f
                .read(&mut buf)
                .map_err(|e| format!("Read '{}' failed: {e}", path.display()))?;
            if n == 0 {
                break;
            }
            up_conn
                .write_all(&buf[..n])
                .map_err(|e| format!("LocalSend upload write failed: {e}"))?;
            sent_total = sent_total.saturating_add(n as u64);
            on_progress(name, sent_total, total_bytes.max(1));
        }
        up_conn
            .flush()
            .map_err(|e| format!("LocalSend upload flush failed: {e}"))?;
        let (up_status, up_body) = read_http_response(&mut up_conn)?;
        if !(200..300).contains(&up_status) {
            return Err(format!(
                "LocalSend upload '{}' failed (HTTP {up_status}): {up_body}",
                name
            ));
        }
    }

    Ok(sent_total)
}

pub fn cancel_session(peer: &LocalSendPeer, session_id: &str) -> Result<(), String> {
    let mut conn = connect_peer(peer)?;
    let req = format!(
        "POST /api/localsend/v2/cancel?sessionId={} HTTP/1.1\r\nHost: {}:{}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        percent_encode(session_id),
        peer.ip,
        peer.port
    );
    conn.write_all(req.as_bytes())
        .and_then(|()| conn.flush())
        .map_err(|e| format!("LocalSend cancel write failed: {e}"))?;
    let _ = read_http_response(&mut conn);
    Ok(())
}
