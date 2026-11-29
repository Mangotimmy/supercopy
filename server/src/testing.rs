//! Test-only conveniences: a self-cleaning temp directory, an in-process server
//! bound to `127.0.0.1:0`, and a tiny raw-socket HTTP client.
//!
//! They live in the library (instead of `tests/`) so the in-module unit tests
//! can use them too. Nothing here is part of the server's runtime behaviour.

use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::{json, Value};

use crate::config::Config;
use crate::http;
use crate::util;
use crate::AppState;

static TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub fn new(tag: &str) -> TempDir {
        let unique = TEMP_COUNTER.fetch_add(1, Ordering::SeqCst);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        // Keep test data inside the crate's target directory: it is always
        // writable for the build, never pollutes the system temp directory, and
        // is removed with `cargo clean`.
        let base = std::env::var_os("CARGO_TARGET_TMPDIR")
            .map(PathBuf::from)
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| {
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("target")
                    .join("test-tmp")
            });
        let path = base.join(format!(
            "{}-{}-{}-{}",
            std::process::id(),
            tag,
            nanos,
            unique
        ));
        fs::create_dir_all(&path).unwrap_or_else(|error| {
            panic!("create test directory '{}': {}", path.display(), error)
        });
        TempDir { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        // Windows can briefly hold a handle on the lock file; a failed cleanup
        // is harmless (the OS temp directory is pruned eventually).
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[derive(Clone, Debug)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).to_string()
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

pub struct TestServer {
    pub temp: TempDir,
    pub addr: SocketAddr,
    pub token: String,
    pub pepper: String,
    pub cfg: Config,
    server: Option<http::RunningServer>,
}

impl TestServer {
    pub fn boot(tag: &str) -> TestServer {
        TestServer::boot_with(tag, |_| {})
    }

    pub fn boot_with<F>(tag: &str, tweak: F) -> TestServer
    where
        F: FnOnce(&mut Config),
    {
        let temp = TempDir::new(tag);
        let data_dir = temp.path().join("data");
        let key_dir = temp.path().join("keys");
        TestServer::boot_in(temp, data_dir, key_dir, tweak)
    }

    /// Boot with caller-chosen data/key directories, so a test can stop the
    /// server, change something on disk and start again over the same store.
    pub fn boot_in<F>(temp: TempDir, data_dir: PathBuf, key_dir: PathBuf, tweak: F) -> TestServer
    where
        F: FnOnce(&mut Config),
    {
        let mut cfg = Config::for_tests(data_dir, key_dir);
        tweak(&mut cfg);
        let state = AppState::bootstrap(cfg.clone()).expect("bootstrap test server");
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind test listener");
        let addr = listener.local_addr().expect("local addr");
        let server = http::start(listener, state, http::ServerConfig::from_config(&cfg))
            .expect("start test server");
        TestServer {
            temp,
            addr,
            token: cfg.admin_token.clone(),
            pepper: cfg.email_pepper.clone(),
            cfg,
            server: Some(server),
        }
    }

    /// Stop the HTTP listener but keep the data/key directories and temp dir,
    /// so a test can inspect the store on disk and start again.
    pub fn stop(&mut self) {
        if let Some(mut server) = self.server.take() {
            server.stop();
        }
    }

    /// Start (or restart) the HTTP listener over `cfg`'s directories.
    pub fn start(&mut self) {
        assert!(self.server.is_none(), "test server is already running");
        let state = AppState::bootstrap(self.cfg.clone()).expect("re-bootstrap test server");
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("rebind test listener");
        self.addr = listener.local_addr().expect("local addr");
        let server = http::start(listener, state, http::ServerConfig::from_config(&self.cfg))
            .expect("restart test server");
        self.server = Some(server);
    }

    /// Raw request over a fresh connection, with the given method/path/body.
    pub fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
        headers: &[(&str, &str)],
    ) -> HttpResponse {
        send_request(self.addr, method, path, body, headers)
    }

    /// Write arbitrary bytes (used for malformed/oversized request tests).
    pub fn request_raw(&self, raw: &[u8]) -> HttpResponse {
        send_raw(self.addr, raw)
    }

    pub fn get(&self, path: &str) -> HttpResponse {
        self.request("GET", path, None, &[])
    }

    pub fn post_json(&self, path: &str, body: Value) -> HttpResponse {
        let encoded = serde_json::to_vec(&body).expect("serialise request JSON");
        self.request("POST", path, Some(&encoded), &[])
    }

    pub fn admin_get(&self, path: &str) -> HttpResponse {
        let auth = format!("Bearer {}", self.token);
        self.request("GET", path, None, &[("Authorization", auth.as_str())])
    }

    pub fn admin_post(&self, path: &str, body: Value) -> HttpResponse {
        let auth = format!("Bearer {}", self.token);
        let encoded = serde_json::to_vec(&body).expect("serialise request JSON");
        self.request(
            "POST",
            path,
            Some(&encoded),
            &[("Authorization", auth.as_str())],
        )
    }

    // ---- convenience flows used by the end-to-end tests -------------------

    pub fn create_product(&self, product: &str, max_devices: u32) -> Value {
        let response = self.admin_post(
            "/v1/admin/products",
            json!({
                "product": product,
                "display_name": product,
                "max_devices": max_devices,
                "grace_days": 14,
            }),
        );
        assert_eq!(
            response.status,
            200,
            "create_product failed: {}",
            response.text()
        );
        response.json()
    }

    pub fn issue_license(
        &self,
        product: &str,
        email: &str,
        max_devices: Option<u32>,
        expires_at: Option<i64>,
    ) -> Value {
        let mut body = json!({"product": product, "email": email, "tier": "pro"});
        if let Some(max_devices) = max_devices {
            body["max_devices"] = json!(max_devices);
        }
        if let Some(expires_at) = expires_at {
            body["expires_at"] = json!(expires_at);
        }
        let response = self.admin_post("/v1/admin/keys", body);
        assert_eq!(
            response.status,
            200,
            "issue_license failed: {}",
            response.text()
        );
        response.json()
    }

    pub fn public_key(&self, product: &str) -> String {
        let response = self.admin_get("/v1/admin/products");
        assert_eq!(
            response.status,
            200,
            "list products failed: {}",
            response.text()
        );
        let products = response.json()["products"].clone();
        products
            .as_array()
            .and_then(|items| {
                items
                    .iter()
                    .find(|item| item["product"] == product)
                    .map(|item| item["public_key"].as_str().unwrap_or_default().to_string())
            })
            .expect("product public key")
    }

    pub fn public_key_pem(&self, product: &str) -> String {
        let response = self.admin_get("/v1/admin/products");
        assert_eq!(response.status, 200);
        let products = response.json()["products"].clone();
        products
            .as_array()
            .and_then(|items| {
                items
                    .iter()
                    .find(|item| item["product"] == product)
                    .map(|item| {
                        item["public_key_pem"]
                            .as_str()
                            .unwrap_or_default()
                            .to_string()
                    })
            })
            .expect("product public key pem")
    }

    pub fn activate(
        &self,
        product: &str,
        email: &str,
        device_uuid: &str,
        machine_id: &str,
        nonce: &str,
    ) -> HttpResponse {
        self.post_json(
            "/v1/activate",
            json!({
                "product": product,
                "email": email,
                "device_uuid": device_uuid,
                "machine_id": machine_id,
                "app_version": "1.0.7",
                "nonce": nonce,
                "os": "windows-10.0.19045",
            }),
        )
    }

    pub fn refresh(
        &self,
        product: &str,
        license_uuid: &str,
        device_uuid: &str,
        machine_id: &str,
        nonce: &str,
    ) -> HttpResponse {
        self.post_json(
            "/v1/refresh",
            json!({
                "product": product,
                "license_uuid": license_uuid,
                "device_uuid": device_uuid,
                "machine_id": machine_id,
                "nonce": nonce,
                "app_version": "1.0.7",
            }),
        )
    }

    pub fn update_check(
        &self,
        product: &str,
        license_uuid: &str,
        device_uuid: &str,
        machine_id: &str,
        version: &str,
        channel: &str,
    ) -> HttpResponse {
        let path = format!(
            "/v1/update/check?product={}&license_uuid={}&device_uuid={}&machine_id={}&version={}&channel={}",
            url_encode(product),
            url_encode(license_uuid),
            url_encode(device_uuid),
            url_encode(machine_id),
            url_encode(version),
            url_encode(channel),
        );
        self.get(&path)
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        if let Some(mut server) = self.server.take() {
            server.stop();
        }
    }
}

pub fn nonce() -> String {
    util::b64url_encode(&util::random_bytes(16))
}

fn url_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            other => out.push_str(&format!("%{:02X}", other)),
        }
    }
    out
}

fn send_request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    headers: &[(&str, &str)],
) -> HttpResponse {
    let mut head = format!(
        "{} {} HTTP/1.1\r\nHost: license.test\r\nAccept: application/json\r\nConnection: close\r\n",
        method, path
    );
    for (name, value) in headers {
        head.push_str(name);
        head.push_str(": ");
        head.push_str(value);
        head.push_str("\r\n");
    }
    if let Some(body) = body {
        head.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        ));
    }
    head.push_str("\r\n");
    let mut request = head.into_bytes();
    if let Some(body) = body {
        request.extend_from_slice(body);
    }
    send_raw(addr, &request)
}

fn send_raw(addr: SocketAddr, request: &[u8]) -> HttpResponse {
    let mut stream =
        TcpStream::connect_timeout(&addr, Duration::from_secs(5)).expect("connect to test server");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("read timeout");
    stream.write_all(request).expect("write request");
    stream.flush().ok();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).expect("read response");
    parse_response(&raw)
}

fn parse_response(raw: &[u8]) -> HttpResponse {
    let split = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("response has headers");
    let head = String::from_utf8_lossy(&raw[..split]).to_string();
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or_default();
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .expect("status code");
    let mut headers = Vec::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_string(), value.trim().to_string()));
        }
    }
    HttpResponse {
        status,
        headers,
        body: raw[split + 4..].to_vec(),
    }
}
