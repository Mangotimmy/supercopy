//! Minimal HTTP/1.1 server on std's `TcpListener`.
//!
//! Deliberately small and boring: one request per connection (`Connection:
//! close`), `Content-Length` bodies, a hard body limit, read/write timeouts and
//! a thread per connection. TLS is **not** implemented here; it is terminated
//! by a reverse proxy (Caddy in the provided compose file).
//!
//! A slow or malicious client can only hold one worker thread until the read
//! timeout fires; the connection count is capped.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::util::percent_decode;
use crate::{routes, AppState};

pub const MAX_HEADER_BYTES: usize = 16 * 1024;
pub const MAX_CONNECTIONS: usize = 256;

#[derive(Clone, Debug)]
pub struct HttpLimits {
    pub body_limit: usize,
    pub read_timeout: Duration,
    pub write_timeout: Duration,
}

#[derive(Clone)]
pub struct ServerConfig {
    pub body_limit: usize,
    pub read_timeout: Duration,
    pub write_timeout: Duration,
    pub max_connections: usize,
    pub tls: Option<Arc<rustls::ServerConfig>>,
}

impl ServerConfig {
    pub fn from_config(cfg: &crate::config::Config) -> ServerConfig {
        ServerConfig {
            body_limit: cfg.body_limit,
            read_timeout: cfg.read_timeout,
            write_timeout: cfg.write_timeout,
            max_connections: MAX_CONNECTIONS,
            tls: None,
        }
    }

    /// Loads PEM certificate chain and private key into a native `rustls::ServerConfig`.
    pub fn with_tls_pem(
        mut self,
        cert_path: &std::path::Path,
        key_path: &std::path::Path,
    ) -> Result<Self, String> {
        let cert_file = std::fs::File::open(cert_path)
            .map_err(|e| format!("open TLS cert '{}': {e}", cert_path.display()))?;
        let mut cert_reader = std::io::BufReader::new(cert_file);
        let certs: Vec<_> = rustls_pemfile::certs(&mut cert_reader)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("parse TLS certs: {e}"))?;
        if certs.is_empty() {
            return Err("TLS certificate file contains no certificates".to_string());
        }

        let key_file = std::fs::File::open(key_path)
            .map_err(|e| format!("open TLS key '{}': {e}", key_path.display()))?;
        let mut key_reader = std::io::BufReader::new(key_file);
        let key = rustls_pemfile::private_key(&mut key_reader)
            .map_err(|e| format!("parse TLS private key: {e}"))?
            .ok_or_else(|| "TLS key file contains no private key".to_string())?;

        let tls_cfg = rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(certs, key)
            .map_err(|e| format!("build rustls ServerConfig: {e}"))?;
        self.tls = Some(Arc::new(tls_cfg));
        Ok(self)
    }
}

#[derive(Debug)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub query: Vec<(String, String)>,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub peer: SocketAddr,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    pub fn query_param(&self, name: &str) -> Option<&str> {
        self.query
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    pub fn json(&self) -> Result<Value, String> {
        if self.body.is_empty() {
            return Err("request body is empty; a JSON object is required".to_string());
        }
        serde_json::from_slice::<Value>(&self.body)
            .map_err(|e| format!("request body is not valid JSON: {}", e))
    }

    /// Client address for rate limiting and logging. `X-Forwarded-For` is only
    /// honoured when the operator declares a trusted proxy, because otherwise
    /// any client can forge its own identity.
    pub fn client_ip(&self, trust_proxy: bool) -> String {
        if trust_proxy {
            if let Some(forwarded) = self.header("x-forwarded-for") {
                if let Some(first) = forwarded.split(',').next() {
                    let trimmed = first.trim();
                    if !trimmed.is_empty() {
                        return trimmed.to_string();
                    }
                }
            }
        }
        self.peer.ip().to_string()
    }
}

pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn json(status: u16, value: Value) -> Response {
        Response {
            status,
            headers: vec![(
                "Content-Type".to_string(),
                "application/json; charset=utf-8".to_string(),
            )],
            body: serde_json::to_vec(&value).unwrap_or_else(|_| b"{}".to_vec()),
        }
    }

    pub fn html(status: u16, body: &str) -> Response {
        Response {
            status,
            headers: vec![(
                "Content-Type".to_string(),
                "text/html; charset=utf-8".to_string(),
            )],
            body: body.as_bytes().to_vec(),
        }
    }

    pub fn with_header(mut self, name: &str, value: impl Into<String>) -> Response {
        self.headers.push((name.to_string(), value.into()));
        self
    }
}

#[derive(Debug)]
pub enum ReadError {
    Io(io::Error),
    BadRequest(String),
    TooLarge(String),
}

impl From<io::Error> for ReadError {
    fn from(e: io::Error) -> ReadError {
        ReadError::Io(e)
    }
}

fn find_header_end(buffer: &[u8]) -> Option<usize> {
    buffer.windows(4).position(|window| window == b"\r\n\r\n")
}

fn read_head<S: Read>(stream: &mut S, limit: usize) -> Result<(Vec<u8>, Vec<u8>), ReadError> {
    let mut buffer = Vec::with_capacity(1024);
    let mut chunk = [0u8; 4096];
    loop {
        if let Some(end) = find_header_end(&buffer) {
            let rest = buffer.split_off(end + 4);
            return Ok((buffer, rest));
        }
        if buffer.len() > limit {
            return Err(ReadError::TooLarge(format!(
                "request headers exceed the {} byte limit",
                limit
            )));
        }
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            return Err(ReadError::BadRequest(
                "connection closed before the request headers were complete".to_string(),
            ));
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
}

fn parse_request_line(line: &str) -> Result<(String, String), ReadError> {
    let mut parts = line.split_whitespace();
    let method = parts
        .next()
        .ok_or_else(|| ReadError::BadRequest("missing request method".to_string()))?;
    let mut target = parts
        .next()
        .ok_or_else(|| ReadError::BadRequest("missing request target".to_string()))?
        .to_string();
    let version = parts
        .next()
        .ok_or_else(|| ReadError::BadRequest("missing HTTP version".to_string()))?;
    if !version.starts_with("HTTP/1.") {
        return Err(ReadError::BadRequest(format!(
            "unsupported HTTP version '{}'",
            version
        )));
    }
    if parts.next().is_some() {
        return Err(ReadError::BadRequest(
            "request line has too many fields".to_string(),
        ));
    }
    // Accept absolute-form targets from simple clients, but only use the path.
    if let Some(rest) = target
        .strip_prefix("http://")
        .or_else(|| target.strip_prefix("https://"))
    {
        match rest.find('/') {
            Some(index) => target = rest[index..].to_string(),
            None => target = "/".to_string(),
        }
    }
    let path = match target.split_once('?') {
        Some((path, _)) => path.to_string(),
        None => target.clone(),
    };
    if !path.starts_with('/') {
        return Err(ReadError::BadRequest(
            "request target must start with '/'".to_string(),
        ));
    }
    Ok((method.to_ascii_uppercase(), target))
}

fn parse_query(target: &str) -> Result<Vec<(String, String)>, ReadError> {
    let Some((_, query)) = target.split_once('?') else {
        return Ok(Vec::new());
    };
    let mut pairs = Vec::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        let name = percent_decode(name)
            .ok_or_else(|| ReadError::BadRequest("malformed query parameter name".to_string()))?;
        let value = percent_decode(value)
            .ok_or_else(|| ReadError::BadRequest("malformed query parameter value".to_string()))?;
        pairs.push((name, value));
    }
    Ok(pairs)
}

pub fn read_request<S: Read>(
    stream: &mut S,
    peer: SocketAddr,
    limits: &HttpLimits,
) -> Result<Request, ReadError> {
    let (head, mut body) = read_head(stream, MAX_HEADER_BYTES)?;
    let head = String::from_utf8(head)
        .map_err(|_| ReadError::BadRequest("request headers are not valid UTF-8".to_string()))?;
    let mut lines = head.split("\r\n");
    let request_line = lines
        .next()
        .ok_or_else(|| ReadError::BadRequest("empty request".to_string()))?;
    let (method, target) = parse_request_line(request_line)?;
    let path = match target.split_once('?') {
        Some((path, _)) => path.to_string(),
        None => target.clone(),
    };
    let query = parse_query(&target)?;

    let mut headers = Vec::new();
    let mut content_length: Option<usize> = None;
    let mut transfer_encoding = false;
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err(ReadError::BadRequest(format!(
                "malformed header line '{}'",
                line
            )));
        };
        let name = name.trim().to_ascii_lowercase();
        let value = value.trim().to_string();
        if name == "content-length" {
            if content_length.is_some() {
                return Err(ReadError::BadRequest(
                    "duplicate Content-Length header".to_string(),
                ));
            }
            let parsed = value.parse::<usize>().map_err(|_| {
                ReadError::BadRequest(format!("invalid Content-Length '{}'", value))
            })?;
            content_length = Some(parsed);
        }
        if name == "transfer-encoding" && !value.eq_ignore_ascii_case("identity") {
            transfer_encoding = true;
        }
        headers.push((name, value));
    }
    if transfer_encoding {
        return Err(ReadError::BadRequest(
            "chunked transfer encoding is not supported; send Content-Length".to_string(),
        ));
    }

    let length = content_length.unwrap_or(0);
    if length > limits.body_limit {
        return Err(ReadError::TooLarge(format!(
            "request body is {} bytes; the limit is {} bytes",
            length, limits.body_limit
        )));
    }
    if body.len() < length {
        let mut chunk = [0u8; 8192];
        while body.len() < length {
            let want = (length - body.len()).min(chunk.len());
            let read = stream.read(&mut chunk[..want])?;
            if read == 0 {
                return Err(ReadError::BadRequest(
                    "connection closed before the request body was complete".to_string(),
                ));
            }
            body.extend_from_slice(&chunk[..read]);
        }
    }
    body.truncate(length);

    Ok(Request {
        method,
        path,
        query,
        headers,
        body,
        peer,
    })
}

pub fn write_response<S: Write>(stream: &mut S, response: &Response) -> io::Result<()> {
    let mut head = String::with_capacity(256);
    head.push_str(&format!(
        "HTTP/1.1 {} {}\r\n",
        response.status,
        status_reason(response.status)
    ));
    let mut has_content_type = false;
    for (name, value) in &response.headers {
        if name.eq_ignore_ascii_case("content-type") {
            has_content_type = true;
        }
        head.push_str(name);
        head.push_str(": ");
        head.push_str(value);
        head.push_str("\r\n");
    }
    if !has_content_type {
        head.push_str("Content-Type: application/json; charset=utf-8\r\n");
    }
    head.push_str("Cache-Control: no-store\r\n");
    head.push_str("X-Content-Type-Options: nosniff\r\n");
    head.push_str(&format!("Content-Length: {}\r\n", response.body.len()));
    head.push_str("Connection: close\r\n\r\n");
    stream.write_all(head.as_bytes())?;
    stream.write_all(&response.body)?;
    stream.flush()
}

pub fn status_reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Payload Too Large",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Status",
    }
}

pub fn error_response(status: u16, code: &str, message: &str) -> Response {
    Response::json(
        status,
        serde_json::json!({ "error": code, "message": message }),
    )
}

pub struct RunningServer {
    addr: SocketAddr,
    shutdown: Arc<AtomicBool>,
    accept: Option<thread::JoinHandle<()>>,
    active: Arc<AtomicUsize>,
}

impl RunningServer {
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Stop accepting, wake the accept loop, wait for in-flight connections and
    /// join the accept thread. Safe to call more than once.
    pub fn stop(&mut self) {
        let Some(handle) = self.accept.take() else {
            return;
        };
        self.shutdown.store(true, Ordering::SeqCst);
        let wake = if self.addr.ip().is_unspecified() {
            SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, self.addr.port()))
        } else {
            self.addr
        };
        let _ = TcpStream::connect_timeout(&wake, Duration::from_millis(500));
        let _ = handle.join();
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.active.load(Ordering::SeqCst) > 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn start(
    listener: TcpListener,
    state: Arc<AppState>,
    config: ServerConfig,
) -> io::Result<RunningServer> {
    let addr = listener.local_addr()?;
    let shutdown = Arc::new(AtomicBool::new(false));
    let active = Arc::new(AtomicUsize::new(0));

    let accept_shutdown = shutdown.clone();
    let accept_active = active.clone();
    let accept_config = config.clone();
    let handle = thread::spawn(move || {
        for incoming in listener.incoming() {
            if accept_shutdown.load(Ordering::SeqCst) {
                break;
            }
            match incoming {
                Ok(stream) => {
                    if accept_active.load(Ordering::SeqCst) >= accept_config.max_connections {
                        let mut stream = stream;
                        let _ = stream.set_write_timeout(Some(accept_config.write_timeout));
                        let response = error_response(
                            503,
                            "server_busy",
                            "too many concurrent connections; retry shortly",
                        );
                        let _ = write_response(&mut stream, &response);
                        continue;
                    }
                    accept_active.fetch_add(1, Ordering::SeqCst);
                    let state = state.clone();
                    let active = accept_active.clone();
                    let limits = HttpLimits {
                        body_limit: accept_config.body_limit,
                        read_timeout: accept_config.read_timeout,
                        write_timeout: accept_config.write_timeout,
                    };
                    let tls = accept_config.tls.clone();
                    thread::spawn(move || {
                        handle_connection(stream, state, limits, tls);
                        active.fetch_sub(1, Ordering::SeqCst);
                    });
                }
                Err(_) => {
                    if accept_shutdown.load(Ordering::SeqCst) {
                        break;
                    }
                    // A transient accept failure must not spin the CPU.
                    thread::sleep(Duration::from_millis(20));
                }
            }
        }
    });

    Ok(RunningServer {
        addr,
        shutdown,
        accept: Some(handle),
        active,
    })
}

fn handle_connection(
    stream: TcpStream,
    state: Arc<AppState>,
    limits: HttpLimits,
    tls: Option<Arc<rustls::ServerConfig>>,
) {
    let peer = match stream.peer_addr() {
        Ok(peer) => peer,
        Err(_) => return,
    };
    let _ = stream.set_read_timeout(Some(limits.read_timeout));
    let _ = stream.set_write_timeout(Some(limits.write_timeout));

    if let Some(tls_cfg) = tls {
        match rustls::ServerConnection::new(tls_cfg) {
            Ok(conn) => {
                let mut tls_stream = rustls::StreamOwned::new(conn, stream);
                handle_stream(&mut tls_stream, peer, &state, &limits);
            }
            Err(e) => {
                state
                    .log
                    .warn(&format!("TLS connection init failed for {}: {}", peer.ip(), e));
            }
        }
    } else {
        let mut plain = stream;
        handle_stream(&mut plain, peer, &state, &limits);
    }
}

fn handle_stream<S: Read + Write>(
    stream: &mut S,
    peer: SocketAddr,
    state: &Arc<AppState>,
    limits: &HttpLimits,
) {
    let started = Instant::now();

    let request = match read_request(stream, peer, limits) {
        Ok(request) => request,
        Err(error) => {
            let (response, detail) = match error {
                ReadError::TooLarge(message) => {
                    (error_response(413, "payload_too_large", &message), message)
                }
                ReadError::BadRequest(message) => {
                    (error_response(400, "bad_request", &message), message)
                }
                ReadError::Io(error) => {
                    state
                        .log
                        .debug(&format!("connection from {} dropped: {}", peer.ip(), error));
                    return;
                }
            };
            state.log.info(&format!(
                "request method=? path=? status={} ms={} ip={} note=\"{}\"",
                response.status,
                started.elapsed().as_millis(),
                peer.ip(),
                detail
            ));
            let _ = write_response(stream, &response);
            return;
        }
    };

    let (response, fields) = routes::handle(state, &request);
    let elapsed_ms = started.elapsed().as_millis();
    state.log.info(&format!(
        "request method={} path={} status={} ms={} email_hash={} license_uuid={} reason={} ip={}",
        request.method,
        request.path,
        response.status,
        elapsed_ms,
        if fields.email_hash.is_empty() {
            "-"
        } else {
            &fields.email_hash
        },
        if fields.license_uuid.is_empty() {
            "-"
        } else {
            &fields.license_uuid
        },
        if fields.reason.is_empty() {
            "-"
        } else {
            &fields.reason
        },
        request.client_ip(state.cfg.trust_proxy),
    ));

    let _ = write_response(stream, &response);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn limits() -> HttpLimits {
        HttpLimits {
            body_limit: 1024,
            read_timeout: Duration::from_secs(2),
            write_timeout: Duration::from_secs(2),
        }
    }

    #[test]
    fn parses_a_get_with_query_string() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let writer = thread::spawn(move || {
            let mut stream = TcpStream::connect(addr).unwrap();
            stream
                .write_all(
                    b"GET /v1/update/check?product=supercopy&version=1.0.7&channel=stable HTTP/1.1\r\nHost: x\r\n\r\n",
                )
                .unwrap();
            stream
        });
        let (mut stream, peer) = listener.accept().unwrap();
        let request = read_request(&mut stream, peer, &limits()).unwrap();
        drop(writer.join().unwrap());
        assert_eq!(request.method, "GET");
        assert_eq!(request.path, "/v1/update/check");
        assert_eq!(request.query_param("product"), Some("supercopy"));
        assert_eq!(request.query_param("version"), Some("1.0.7"));
        assert!(request.body.is_empty());
    }

    #[test]
    fn parses_a_post_with_json_body() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let body = br#"{"product":"supercopy","nonce":"abc"}"#;
        let request_head = format!(
            "POST /v1/activate HTTP/1.1\r\nHost: x\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        let writer = thread::spawn(move || {
            let mut stream = TcpStream::connect(addr).unwrap();
            stream.write_all(request_head.as_bytes()).unwrap();
            stream.write_all(body).unwrap();
            stream
        });
        let (mut stream, peer) = listener.accept().unwrap();
        let request = read_request(&mut stream, peer, &limits()).unwrap();
        drop(writer.join().unwrap());
        assert_eq!(request.method, "POST");
        assert_eq!(request.json().unwrap()["product"], "supercopy");
    }

    #[test]
    fn rejects_oversized_body_before_reading_it() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let writer = thread::spawn(move || {
            let mut stream = TcpStream::connect(addr).unwrap();
            stream
                .write_all(
                    b"POST /v1/activate HTTP/1.1\r\nHost: x\r\nContent-Length: 100000\r\n\r\n",
                )
                .unwrap();
            stream
        });
        let (mut stream, peer) = listener.accept().unwrap();
        let error = read_request(&mut stream, peer, &limits()).unwrap_err();
        drop(writer.join().unwrap());
        assert!(matches!(error, ReadError::TooLarge(_)));
    }

    #[test]
    fn rejects_chunked_encoding() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let writer = thread::spawn(move || {
            let mut stream = TcpStream::connect(addr).unwrap();
            stream
                .write_all(
                    b"POST /v1/activate HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
                )
                .unwrap();
            stream
        });
        let (mut stream, peer) = listener.accept().unwrap();
        let error = read_request(&mut stream, peer, &limits()).unwrap_err();
        drop(writer.join().unwrap());
        assert!(matches!(error, ReadError::BadRequest(_)));
    }
}
