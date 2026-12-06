//! Zero-Driver Local WebDAV Loopback Virtual Drive / Folder Mount (`src/net_transfer/webdav_mount.rs`) — Tier 3 Feature T3-4.
//!
//! Zero external crates, zero kernel drivers, zero admin privileges required.
//!
//! Binds a read-only RFC 4918 WebDAV server strictly on `127.0.0.1:<port>` that Windows 7 SP1–11's
//! built-in `mrxdav.sys` (WebClient Mini-Redirector) can mount directly as a native virtual folder
//! or drive letter (`\\127.0.0.1@<port>\DavWWWRoot`):
//! - `OPTIONS`: advertises `DAV: 1, 2` and `MS-Author-Via: DAV`
//! - `PROPFIND` (`Depth: 0` & `Depth: 1`): emits valid `<D:multistatus>` XML with directories & files
//! - `HEAD` & `GET`: streams bytes on demand with full HTTP `Range: bytes=start-end` (`206 Partial Content`)
//!   random-access support so players/IDEs read only requested sectors
//! - Strictly read-only (`405 Method Not Allowed` for mutations) and traversal-hardened (`403 Forbidden`).

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// One virtual file backed either by a local disk path or an in-memory / on-demand byte producer.
#[derive(Clone)]
pub enum VirtualFileBacking {
    LocalPath(PathBuf),
    Memory(Arc<Vec<u8>>),
}

/// Entry exposed in the virtual WebDAV namespace.
#[derive(Clone)]
pub struct VirtualMountEntry {
    /// Forward-slash relative path inside the virtual root (e.g. `"docs/readme.txt"`).
    pub rel_path: String,
    pub size: u64,
    pub backing: VirtualFileBacking,
}

#[derive(Default)]
struct VirtualNode {
    children_dirs: BTreeMap<String, VirtualNode>,
    files: BTreeMap<String, VirtualMountEntry>,
}

impl VirtualNode {
    fn insert(&mut self, entry: VirtualMountEntry) {
        let clean = entry
            .rel_path
            .replace('\\', "/")
            .trim_matches('/')
            .to_string();
        if clean.is_empty() {
            return;
        }
        let parts: Vec<&str> = clean.split('/').filter(|p| !p.is_empty()).collect();
        if parts.is_empty() {
            return;
        }
        let mut cur = self;
        for dir in &parts[..parts.len() - 1] {
            cur = cur.children_dirs.entry((*dir).to_string()).or_default();
        }
        let fname = parts[parts.len() - 1].to_string();
        cur.files.insert(fname, entry);
    }

    fn lookup_dir(&self, segments: &[&str]) -> Option<&VirtualNode> {
        let mut cur = self;
        for seg in segments {
            cur = cur.children_dirs.get(*seg)?;
        }
        Some(cur)
    }

    fn lookup_file(&self, segments: &[&str]) -> Option<&VirtualMountEntry> {
        if segments.is_empty() {
            return None;
        }
        let dir = self.lookup_dir(&segments[..segments.len() - 1])?;
        dir.files.get(segments[segments.len() - 1])
    }
}

/// Running loopback WebDAV mount server. Dropping stops the background listener thread cleanly.
pub struct WebDavLoopbackServer {
    port: u16,
    stop: Arc<AtomicBool>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl WebDavLoopbackServer {
    /// Starts a strictly loopback (`127.0.0.1`) read-only WebDAV server serving `entries`.
    pub fn start(entries: Vec<VirtualMountEntry>) -> Result<Self, String> {
        let mut root = VirtualNode::default();
        for e in entries {
            root.insert(e);
        }
        let tree = Arc::new(root);

        let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))
            .map_err(|e| format!("WebDAV loopback bind failed: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("WebDAV local_addr failed: {e}"))?
            .port();
        let _ = listener.set_nonblocking(true);

        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let join = std::thread::Builder::new()
            .name("sc-webdav-loopback".into())
            .spawn(move || {
                while !stop_bg.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let tree_c = Arc::clone(&tree);
                            let _ = std::thread::spawn(move || {
                                let _ = handle_webdav_connection(&mut stream, &tree_c);
                            });
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(15));
                        }
                        Err(_) => break,
                    }
                }
            })
            .map_err(|e| format!("Failed spawning WebDAV loopback thread: {e}"))?;

        Ok(Self {
            port,
            stop,
            join: Some(join),
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Returns the native Windows `mrxdav.sys` UNC path (`\\127.0.0.1@<port>\DavWWWRoot`).
    pub fn mount_unc_path(&self) -> String {
        format!(r"\\127.0.0.1@{}\DavWWWRoot", self.port)
    }

    /// Returns the loopback HTTP URL (`http://127.0.0.1:<port>/`).
    pub fn http_url(&self) -> String {
        format!("http://127.0.0.1:{}/", self.port)
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for WebDavLoopbackServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn handle_webdav_connection(stream: &mut TcpStream, root: &VirtualNode) -> Result<(), String> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_nodelay(true);

    let mut req_buf = vec![0u8; 16 * 1024];
    let mut filled = 0usize;
    while filled < req_buf.len() {
        let n = stream
            .read(&mut req_buf[filled..])
            .map_err(|e| format!("WebDAV read error: {e}"))?;
        if n == 0 {
            break;
        }
        filled += n;
        if req_buf[..filled].windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    if filled == 0 {
        return Ok(());
    }
    let header_text = String::from_utf8_lossy(&req_buf[..filled]);
    let mut lines = header_text.lines();
    let req_line = lines.next().unwrap_or("");
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw_target = parts.next().unwrap_or("/");

    let mut depth = "1";
    let mut range_header: Option<String> = None;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("Depth") {
                depth = v.trim();
            } else if k.trim().eq_ignore_ascii_case("Range") {
                range_header = Some(v.trim().to_string());
            }
        }
    }

    // Strip query string and percent-decode path cleanly.
    let path_only = raw_target.split('?').next().unwrap_or("/");
    let decoded = percent_decode(path_only);
    // Reject any path traversal attempt immediately.
    if decoded.split('/').any(|s| s == ".." || s.contains('\\') || s.contains('\0')) {
        return write_simple_status(stream, "403 Forbidden");
    }

    let trimmed = decoded.trim_matches('/');
    // Strip Windows WebClient's optional `/DavWWWRoot` prefix transparently.
    let rel_clean = trimmed
        .strip_prefix("DavWWWRoot")
        .map(|s| s.trim_start_matches('/'))
        .unwrap_or(trimmed);
    let segments: Vec<&str> = rel_clean.split('/').filter(|s| !s.is_empty()).collect();

    match method {
        "OPTIONS" => {
            let resp = "HTTP/1.1 200 OK\r\n\
                        DAV: 1, 2\r\n\
                        MS-Author-Via: DAV\r\n\
                        Allow: OPTIONS, PROPFIND, GET, HEAD\r\n\
                        Content-Length: 0\r\n\
                        Connection: close\r\n\r\n";
            stream
                .write_all(resp.as_bytes())
                .map_err(|e| format!("OPTIONS write failed: {e}"))
        }
        "PROPFIND" => serve_propfind(stream, root, &segments, depth),
        "HEAD" | "GET" => serve_get_or_head(
            stream,
            root,
            &segments,
            method == "HEAD",
            range_header.as_deref(),
        ),
        _ => write_simple_status(stream, "405 Method Not Allowed"),
    }
}

fn serve_propfind(
    stream: &mut TcpStream,
    root: &VirtualNode,
    segments: &[&str],
    depth: &str,
) -> Result<(), String> {
    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
         <D:multistatus xmlns:D=\"DAV:\">",
    );

    if let Some(dir) = root.lookup_dir(segments) {
        let base_href = format_href(segments, true);
        let display = segments.last().copied().unwrap_or("SuperCopy");
        push_dav_dir_response(&mut xml, &base_href, display);

        if depth != "0" {
            for name in dir.children_dirs.keys() {
                let mut child_segs = segments.to_vec();
                child_segs.push(name.as_str());
                let href = format_href(&child_segs, true);
                push_dav_dir_response(&mut xml, &href, name);
            }
            for (name, file) in &dir.files {
                let mut child_segs = segments.to_vec();
                child_segs.push(name.as_str());
                let href = format_href(&child_segs, false);
                push_dav_file_response(&mut xml, &href, name, file.size);
            }
        }
    } else if let Some(file) = root.lookup_file(segments) {
        let href = format_href(segments, false);
        let display = segments.last().copied().unwrap_or("file");
        push_dav_file_response(&mut xml, &href, display, file.size);
    } else {
        return write_simple_status(stream, "404 Not Found");
    }

    xml.push_str("</D:multistatus>");
    let resp = format!(
        "HTTP/1.1 207 Multi-Status\r\n\
         Content-Type: application/xml; charset=utf-8\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\r\n{}",
        xml.len(),
        xml
    );
    stream
        .write_all(resp.as_bytes())
        .map_err(|e| format!("PROPFIND write failed: {e}"))
}

fn serve_get_or_head(
    stream: &mut TcpStream,
    root: &VirtualNode,
    segments: &[&str],
    head_only: bool,
    range_hdr: Option<&str>,
) -> Result<(), String> {
    let Some(entry) = root.lookup_file(segments) else {
        return write_simple_status(stream, "404 Not Found");
    };
    let total = entry.size;
    let (status, start, end) = match range_hdr.and_then(|r| parse_byte_range(r, total)) {
        Some((s, e)) => ("206 Partial Content", s, e),
        None => ("200 OK", 0, total.saturating_sub(1)),
    };
    let content_len = if total == 0 { 0 } else { end - start + 1 };

    let mut headers = format!(
        "HTTP/1.1 {status}\r\n\
         Content-Type: application/octet-stream\r\n\
         Accept-Ranges: bytes\r\n\
         Content-Length: {content_len}\r\n"
    );
    if status.starts_with("206") {
        headers.push_str(&format!("Content-Range: bytes {start}-{end}/{total}\r\n"));
    }
    headers.push_str("Connection: close\r\n\r\n");
    stream
        .write_all(headers.as_bytes())
        .map_err(|e| format!("GET header write failed: {e}"))?;

    if head_only || content_len == 0 {
        return Ok(());
    }

    match &entry.backing {
        VirtualFileBacking::Memory(bytes) => {
            let s = (start as usize).min(bytes.len());
            let e = ((end as usize) + 1).min(bytes.len());
            stream
                .write_all(&bytes[s..e])
                .map_err(|e| format!("GET memory write failed: {e}"))
        }
        VirtualFileBacking::LocalPath(path) => {
            let mut f = File::open(path)
                .map_err(|e| format!("WebDAV open {} failed: {e}", path.display()))?;
            f.seek(SeekFrom::Start(start))
                .map_err(|e| format!("WebDAV seek failed: {e}"))?;
            let mut buf = vec![0u8; 64 * 1024];
            let mut rem = content_len;
            while rem > 0 {
                let want = (rem as usize).min(buf.len());
                let n = f
                    .read(&mut buf[..want])
                    .map_err(|e| format!("WebDAV read failed: {e}"))?;
                if n == 0 {
                    break;
                }
                stream
                    .write_all(&buf[..n])
                    .map_err(|e| format!("WebDAV stream write failed: {e}"))?;
                rem -= n as u64;
            }
            Ok(())
        }
    }
}

fn write_simple_status(stream: &mut TcpStream, status: &str) -> Result<(), String> {
    let resp = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    stream
        .write_all(resp.as_bytes())
        .map_err(|e| format!("Status write failed: {e}"))
}

fn push_dav_dir_response(xml: &mut String, href: &str, name: &str) {
    xml.push_str("<D:response><D:href>");
    xml.push_str(&xml_escape(href));
    xml.push_str("</D:href><D:propstat><D:prop><D:displayname>");
    xml.push_str(&xml_escape(name));
    xml.push_str(
        "</D:displayname><D:resourcetype><D:collection/></D:resourcetype>\
         </D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>",
    );
}

fn push_dav_file_response(xml: &mut String, href: &str, name: &str, size: u64) {
    xml.push_str("<D:response><D:href>");
    xml.push_str(&xml_escape(href));
    xml.push_str("</D:href><D:propstat><D:prop><D:displayname>");
    xml.push_str(&xml_escape(name));
    xml.push_str("</D:displayname><D:resourcetype/><D:getcontentlength>");
    xml.push_str(&size.to_string());
    xml.push_str(
        "</D:getcontentlength></D:prop>\
         <D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>",
    );
}

fn format_href(segments: &[&str], is_dir: bool) -> String {
    if segments.is_empty() {
        return "/".to_string();
    }
    let mut out = String::new();
    for seg in segments {
        out.push('/');
        out.push_str(&percent_encode_segment(seg));
    }
    if is_dir {
        out.push('/');
    }
    out
}

fn percent_encode_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn parse_byte_range(hdr: &str, total: u64) -> Option<(u64, u64)> {
    if total == 0 {
        return None;
    }
    let spec = hdr.strip_prefix("bytes=")?;
    let (s_str, e_str) = spec.split_once('-')?;
    let start: u64 = s_str.trim().parse().ok()?;
    let end: u64 = if e_str.trim().is_empty() {
        total - 1
    } else {
        e_str.trim().parse::<u64>().ok()?.min(total - 1)
    };
    if start <= end && start < total {
        Some((start, end))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn send_raw_http(port: u16, req: &str) -> String {
        let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).expect("connect webdav");
        s.write_all(req.as_bytes()).unwrap();
        let mut resp = Vec::new();
        s.read_to_end(&mut resp).unwrap();
        String::from_utf8_lossy(&resp).into_owned()
    }

    #[test]
    fn webdav_loopback_serves_options_propfind_range_get_and_blocks_traversal() {
        let payload = Arc::new(b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ".to_vec());
        let server = WebDavLoopbackServer::start(vec![VirtualMountEntry {
            rel_path: "project/hello world.txt".to_string(),
            size: payload.len() as u64,
            backing: VirtualFileBacking::Memory(Arc::clone(&payload)),
        }])
        .expect("start WebDAV loopback");
        let port = server.port();
        assert!(server.mount_unc_path().starts_with(r"\\127.0.0.1@"));

        let opt = send_raw_http(port, "OPTIONS / HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
        assert!(opt.contains("200 OK"));
        assert!(opt.contains("DAV: 1, 2"));

        let pf = send_raw_http(
            port,
            "PROPFIND /DavWWWRoot/project/ HTTP/1.1\r\nHost: 127.0.0.1\r\nDepth: 1\r\n\r\n",
        );
        assert!(pf.contains("207 Multi-Status"));
        assert!(pf.contains("hello world.txt"));

        let range = send_raw_http(
            port,
            "GET /DavWWWRoot/project/hello%20world.txt HTTP/1.1\r\nHost: 127.0.0.1\r\nRange: bytes=10-15\r\n\r\n",
        );
        assert!(range.contains("206 Partial Content"));
        assert!(range.ends_with("ABCDEF"));

        let bad = send_raw_http(
            port,
            "GET /../../Windows/win.ini HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        );
        assert!(bad.contains("403 Forbidden"));

        let put = send_raw_http(
            port,
            "PUT /project/new.txt HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        );
        assert!(put.contains("405 Method Not Allowed"));
    }
}
