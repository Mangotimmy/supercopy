//! Standard Google OAuth 2.0 (Loopback + PKCE S256) authentication and DPAPI-encrypted token
//! store (`%APPDATA%\SuperCopy\google_account.json`) for SuperCopy's Google Account Mode.
//!
//! Uses only Win7-compatible Windows APIs: WinHTTP (`winhttp.dll`), Windows DPAPI
//! (`src/core/remote/credentials.rs`), and CNG SHA-256 / CSPRNG (`src/core/remote/ssh/cng.rs`).

use std::ffi::c_void;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::GetLastError;
use windows::Win32::Networking::WinHttp::{
    WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpCrackUrl, WinHttpOpen,
    WinHttpOpenRequest, WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData,
    WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetTimeouts, URL_COMPONENTS,
    WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, WINHTTP_ADDREQ_FLAG_ADD, WINHTTP_ADDREQ_FLAG_REPLACE,
    WINHTTP_FLAG_SECURE, WINHTTP_OPEN_REQUEST_FLAGS, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_LOCATION, WINHTTP_QUERY_STATUS_CODE,
};

use crate::core::remote::credentials::{decrypt_password, encrypt_password};
use crate::core::remote::ssh::cng::{constant_time_compare, random_bytes, sha256};
use crate::net_transfer::localsend::protocol::{escape_json, parse_json, JsonVal};
use crate::net_transfer::quick_share::mdns::base64url_encode;

/// Requested Google OAuth 2.0 scopes for bidirectional Drive transfer + profile identity.
pub const GOOGLE_OAUTH_SCOPES: &str =
    "https://www.googleapis.com/auth/drive.file https://www.googleapis.com/auth/drive.readonly openid email profile";

#[derive(Debug, Clone)]
pub struct GoogleOAuthEndpoints {
    pub auth_url: String,
    pub token_url: String,
    pub userinfo_url: String,
    pub revoke_url: String,
}

impl Default for GoogleOAuthEndpoints {
    fn default() -> Self {
        Self {
            auth_url: "https://accounts.google.com/o/oauth2/v2/auth".to_owned(),
            token_url: "https://oauth2.googleapis.com/token".to_owned(),
            userinfo_url: "https://openidconnect.googleapis.com/v1/userinfo".to_owned(),
            revoke_url: "https://oauth2.googleapis.com/revoke".to_owned(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GoogleOAuthClientConfig {
    pub client_id: String,
    pub client_secret: String,
}

impl GoogleOAuthClientConfig {
    /// Optional compile-time fallback for official release builds.
    pub fn compile_time_default() -> Self {
        Self {
            client_id: option_env!("SUPERCOPY_GOOGLE_CLIENT_ID")
                .unwrap_or("")
                .trim()
                .to_owned(),
            client_secret: option_env!("SUPERCOPY_GOOGLE_CLIENT_SECRET")
                .unwrap_or("")
                .trim()
                .to_owned(),
        }
    }

    pub fn is_configured(&self) -> bool {
        !self.client_id.trim().is_empty()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GoogleAccountProfile {
    pub email: String,
    pub name: String,
    pub sub: String,
}

/// Parses a Google Cloud Console downloaded `client_secret_*.json` (`installed`, `web`, or flat).
pub fn parse_google_client_secret_json(raw: &str) -> Result<GoogleOAuthClientConfig, String> {
    let val = parse_json(raw).map_err(|e| format!("Invalid Google OAuth JSON: {e}"))?;
    let node = val
        .get("installed")
        .or_else(|| val.get("web"))
        .unwrap_or(&val);
    let client_id = node
        .get("client_id")
        .and_then(JsonVal::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_owned();
    let client_secret = node
        .get("client_secret")
        .and_then(JsonVal::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_owned();
    if client_id.is_empty() {
        return Err("Google OAuth JSON is missing 'client_id'".to_owned());
    }
    Ok(GoogleOAuthClientConfig {
        client_id,
        client_secret,
    })
}

/// RFC 7636 PKCE S256 challenge (`BASE64URL(SHA256(code_verifier))`).
pub fn pkce_code_challenge(verifier: &str) -> Result<String, String> {
    let digest = sha256(&[verifier.as_bytes()])?;
    Ok(base64url_encode(&digest))
}

pub fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 16);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(&mut out, "%{b:02X}");
        }
    }
    out
}

pub fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(v) = u8::from_str_radix(hex, 16) {
                    out.push(v);
                    i += 3;
                    continue;
                }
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

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// DPAPI-encrypted persistent store for Google OAuth credentials, refresh token, and profile.
#[derive(Debug, Clone)]
pub struct GoogleAccountStore {
    path: PathBuf,
    client: GoogleOAuthClientConfig,
    refresh_token: String,
    profile: Option<GoogleAccountProfile>,
    access_token: String,
    access_expires_unix: u64,
}

impl GoogleAccountStore {
    pub fn default_path() -> PathBuf {
        crate::platform::portable::resolve_data_dir().join("google_account.json")
    }

    pub fn load_default() -> Self {
        Self::load_from(Self::default_path())
    }

    pub fn load_from(path: PathBuf) -> Self {
        let mut store = Self {
            path,
            client: GoogleOAuthClientConfig::compile_time_default(),
            refresh_token: String::new(),
            profile: None,
            access_token: String::new(),
            access_expires_unix: 0,
        };
        let Ok(raw) = fs::read_to_string(&store.path) else {
            return store;
        };
        let Ok(val) = parse_json(&raw) else {
            return store;
        };
        if let Some(cid) = val.get("client_id").and_then(JsonVal::as_str) {
            if !cid.trim().is_empty() {
                store.client.client_id = cid.trim().to_owned();
            }
        }
        if let Some(enc_cs) = val.get("client_secret_dpapi").and_then(JsonVal::as_str) {
            if let Ok(plain) = decrypt_password(enc_cs) {
                store.client.client_secret = plain;
            }
        }
        if let Some(enc_rt) = val.get("refresh_token_dpapi").and_then(JsonVal::as_str) {
            if let Ok(plain) = decrypt_password(enc_rt) {
                store.refresh_token = plain;
            }
        }
        let email = val
            .get("email")
            .and_then(JsonVal::as_str)
            .unwrap_or("")
            .to_owned();
        let name = val
            .get("name")
            .and_then(JsonVal::as_str)
            .unwrap_or("")
            .to_owned();
        let sub = val
            .get("sub")
            .and_then(JsonVal::as_str)
            .unwrap_or("")
            .to_owned();
        if !email.is_empty() || !name.is_empty() {
            store.profile = Some(GoogleAccountProfile { email, name, sub });
        }
        store
    }

    pub fn save(&self) -> Result<(), String> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Cannot create Google account config dir: {e}"))?;
        }
        let enc_cs = encrypt_password(&self.client.client_secret)?;
        let enc_rt = encrypt_password(&self.refresh_token)?;
        let (email, name, sub) = match &self.profile {
            Some(p) => (p.email.as_str(), p.name.as_str(), p.sub.as_str()),
            None => ("", "", ""),
        };
        let json = format!(
            "{{\n  \"client_id\": \"{}\",\n  \"client_secret_dpapi\": \"{}\",\n  \"refresh_token_dpapi\": \"{}\",\n  \"email\": \"{}\",\n  \"name\": \"{}\",\n  \"sub\": \"{}\"\n}}\n",
            escape_json(&self.client.client_id),
            escape_json(&enc_cs),
            escape_json(&enc_rt),
            escape_json(email),
            escape_json(name),
            escape_json(sub),
        );
        let tmp = self.path.with_extension("json.tmp");
        fs::write(&tmp, json.as_bytes())
            .map_err(|e| format!("Cannot write Google account temp file: {e}"))?;
        fs::rename(&tmp, &self.path).or_else(|_| {
            let _ = fs::remove_file(&self.path);
            fs::rename(&tmp, &self.path)
        })
        .map_err(|e| {
            let _ = fs::remove_file(&tmp);
            format!("Cannot commit Google account config: {e}")
        })
    }

    pub fn client_config(&self) -> &GoogleOAuthClientConfig {
        &self.client
    }

    pub fn set_client_config(&mut self, cfg: GoogleOAuthClientConfig) -> Result<(), String> {
        self.client = cfg;
        self.save()
    }

    pub fn import_client_secret_file(&mut self, path: &Path) -> Result<GoogleOAuthClientConfig, String> {
        let raw = fs::read_to_string(path)
            .map_err(|e| format!("Cannot read '{}': {e}", path.display()))?;
        let cfg = parse_google_client_secret_json(&raw)?;
        self.set_client_config(cfg.clone())?;
        Ok(cfg)
    }

    pub fn is_signed_in(&self) -> bool {
        !self.refresh_token.is_empty() && self.profile.is_some()
    }

    pub fn profile(&self) -> Option<&GoogleAccountProfile> {
        self.profile.as_ref()
    }

    /// Runs standard Loopback OAuth 2.0 + PKCE (S256) login via the user's browser.
    pub fn login_with_browser<F>(
        &mut self,
        endpoints: &GoogleOAuthEndpoints,
        open_browser: F,
        cancel: &AtomicBool,
    ) -> Result<GoogleAccountProfile, String>
    where
        F: FnOnce(&str) -> Result<(), String>,
    {
        if !self.client.is_configured() {
            return Err("Google OAuth Client ID is not configured. Please import client_secret_*.json first.".to_owned());
        }
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .map_err(|e| format!("Cannot bind OAuth loopback listener: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("Cannot query OAuth loopback port: {e}"))?
            .port();
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("OAuth loopback nonblocking failed: {e}"))?;

        let mut state_raw = [0u8; 24];
        let mut verifier_raw = [0u8; 48];
        random_bytes(&mut state_raw)?;
        random_bytes(&mut verifier_raw)?;
        let state = base64url_encode(&state_raw);
        let code_verifier = base64url_encode(&verifier_raw);
        let code_challenge = pkce_code_challenge(&code_verifier)?;
        let redirect_uri = format!("http://127.0.0.1:{port}/oauth/callback");

        let auth_url = format!(
            "{}?client_id={}&redirect_uri={}&response_type=code&scope={}&access_type=offline&prompt=consent&state={}&code_challenge={}&code_challenge_method=S256",
            endpoints.auth_url,
            percent_encode(&self.client.client_id),
            percent_encode(&redirect_uri),
            percent_encode(GOOGLE_OAUTH_SCOPES),
            percent_encode(&state),
            percent_encode(&code_challenge),
        );
        open_browser(&auth_url)?;

        // Wait up to 180s for browser redirect back to 127.0.0.1:<port>/oauth/callback
        let deadline = std::time::Instant::now() + Duration::from_secs(180);
        let auth_code = loop {
            if cancel.load(Ordering::Acquire) {
                return Err("Google sign-in cancelled".to_owned());
            }
            if std::time::Instant::now() >= deadline {
                return Err("Google sign-in timed out waiting for browser authorization".to_owned());
            }
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let mut req_buf = [0u8; 4096];
                    let n = stream.read(&mut req_buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&req_buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let path_q = first_line.split_whitespace().nth(1).unwrap_or("");
                    if !path_q.starts_with("/oauth/callback") {
                        let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                        continue;
                    }
                    let query = path_q.split_once('?').map(|(_, q)| q).unwrap_or("");
                    let mut got_code = String::new();
                    let mut got_state = String::new();
                    let mut got_err = String::new();
                    for pair in query.split('&') {
                        if let Some((k, v)) = pair.split_once('=') {
                            match k {
                                "code" => got_code = percent_decode(v),
                                "state" => got_state = percent_decode(v),
                                "error" => got_err = percent_decode(v),
                                _ => {}
                            }
                        }
                    }
                    if !got_err.is_empty() {
                        let html = "<!doctype html><html><body style='font-family:Segoe UI,sans-serif;text-align:center;padding:48px'><h2>SuperCopy — Authorization Denied</h2><p>You can close this tab.</p></body></html>";
                        let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", html.len(), html);
                        let _ = stream.write_all(resp.as_bytes());
                        return Err(format!("Google sign-in denied: {got_err}"));
                    }
                    if !constant_time_compare(got_state.as_bytes(), state.as_bytes())
                        || got_code.is_empty()
                    {
                        let html = "<!doctype html><html><body style='font-family:Segoe UI,sans-serif;text-align:center;padding:48px'><h2>SuperCopy — Invalid OAuth State</h2><p>Please retry sign-in from SuperCopy.</p></body></html>";
                        let resp = format!("HTTP/1.1 400 Bad Request\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", html.len(), html);
                        let _ = stream.write_all(resp.as_bytes());
                        return Err("Google OAuth state verification failed".to_owned());
                    }
                    let html = "<!doctype html><html><body style='font-family:Segoe UI,sans-serif;text-align:center;padding:48px;background:#121214;color:#f4f4f5'><h2>SuperCopy — Google Account Connected</h2><p>You may now close this browser tab and return to SuperCopy.</p></body></html>";
                    let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", html.len(), html);
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.flush();
                    break got_code;
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(120));
                }
                Err(_) => {
                    std::thread::sleep(Duration::from_millis(150));
                }
            }
        };

        // Exchange authorization code for access_token + refresh_token
        let mut form = format!(
            "code={}&client_id={}&redirect_uri={}&grant_type=authorization_code&code_verifier={}",
            percent_encode(&auth_code),
            percent_encode(&self.client.client_id),
            percent_encode(&redirect_uri),
            percent_encode(&code_verifier),
        );
        if !self.client.client_secret.is_empty() {
            form.push_str("&client_secret=");
            form.push_str(&percent_encode(&self.client.client_secret));
        }
        let resp = winhttp_request(
            "POST",
            &endpoints.token_url,
            &[("Content-Type", "application/x-www-form-urlencoded")],
            Some(form.as_bytes()),
            30_000,
        )?;
        if !(200..=299).contains(&resp.status) {
            return Err(format!(
                "Google token exchange failed (HTTP {}): {}",
                resp.status,
                String::from_utf8_lossy(&resp.body)
            ));
        }
        let tok_json = parse_json(&String::from_utf8_lossy(&resp.body))?;
        let access_token = tok_json
            .get("access_token")
            .and_then(JsonVal::as_str)
            .ok_or("Google token response missing access_token")?
            .to_owned();
        let expires_in = tok_json
            .get("expires_in")
            .and_then(JsonVal::as_u64)
            .unwrap_or(3600);
        if let Some(rt) = tok_json.get("refresh_token").and_then(JsonVal::as_str) {
            if !rt.is_empty() {
                self.refresh_token = rt.to_owned();
            }
        }
        self.access_token = access_token.clone();
        self.access_expires_unix = now_unix_secs().saturating_add(expires_in);

        // Fetch Google account profile (name + email)
        let auth_hdr = format!("Bearer {access_token}");
        let ui_resp = winhttp_request(
            "GET",
            &endpoints.userinfo_url,
            &[("Authorization", auth_hdr.as_str())],
            None,
            15_000,
        )?;
        if !(200..=299).contains(&ui_resp.status) {
            return Err(format!(
                "Google userinfo failed (HTTP {})",
                ui_resp.status
            ));
        }
        let ui_json = parse_json(&String::from_utf8_lossy(&ui_resp.body))?;
        let email = ui_json
            .get("email")
            .and_then(JsonVal::as_str)
            .unwrap_or("")
            .to_owned();
        let name = ui_json
            .get("name")
            .and_then(JsonVal::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(if email.is_empty() { "Google User" } else { email.as_str() })
            .to_owned();
        let sub = ui_json
            .get("sub")
            .and_then(JsonVal::as_str)
            .unwrap_or("")
            .to_owned();
        let profile = GoogleAccountProfile { email, name, sub };
        self.profile = Some(profile.clone());
        self.save()?;
        Ok(profile)
    }

    /// Returns a valid OAuth access token, refreshing automatically via `refresh_token` if needed.
    pub fn valid_access_token(&mut self, endpoints: &GoogleOAuthEndpoints) -> Result<String, String> {
        let now = now_unix_secs();
        if !self.access_token.is_empty() && now.saturating_add(60) < self.access_expires_unix {
            return Ok(self.access_token.clone());
        }
        if self.refresh_token.is_empty() {
            return Err("Google Account is not signed in".to_owned());
        }
        let mut form = format!(
            "client_id={}&refresh_token={}&grant_type=refresh_token",
            percent_encode(&self.client.client_id),
            percent_encode(&self.refresh_token),
        );
        if !self.client.client_secret.is_empty() {
            form.push_str("&client_secret=");
            form.push_str(&percent_encode(&self.client.client_secret));
        }
        let resp = winhttp_request(
            "POST",
            &endpoints.token_url,
            &[("Content-Type", "application/x-www-form-urlencoded")],
            Some(form.as_bytes()),
            20_000,
        )?;
        if !(200..=299).contains(&resp.status) {
            return Err(format!(
                "Google token refresh failed (HTTP {}): {}",
                resp.status,
                String::from_utf8_lossy(&resp.body)
            ));
        }
        let tok_json = parse_json(&String::from_utf8_lossy(&resp.body))?;
        let access_token = tok_json
            .get("access_token")
            .and_then(JsonVal::as_str)
            .ok_or("Google refresh response missing access_token")?
            .to_owned();
        let expires_in = tok_json
            .get("expires_in")
            .and_then(JsonVal::as_u64)
            .unwrap_or(3600);
        self.access_token = access_token.clone();
        self.access_expires_unix = now_unix_secs().saturating_add(expires_in);
        Ok(access_token)
    }

    /// Revokes the active refresh/access token with Google (best effort) and clears local sign-in.
    pub fn sign_out(&mut self, endpoints: &GoogleOAuthEndpoints) -> Result<(), String> {
        let tok = if !self.refresh_token.is_empty() {
            self.refresh_token.clone()
        } else {
            self.access_token.clone()
        };
        if !tok.is_empty() {
            let form = format!("token={}", percent_encode(&tok));
            let _ = winhttp_request(
                "POST",
                &endpoints.revoke_url,
                &[("Content-Type", "application/x-www-form-urlencoded")],
                Some(form.as_bytes()),
                8_000,
            );
        }
        self.refresh_token.clear();
        self.access_token.clear();
        self.access_expires_unix = 0;
        self.profile = None;
        self.save()
    }
}

// -----------------------------------------------------------------------------
// Native WinHTTP Helper (shared by google_account.rs & google_drive.rs)
// -----------------------------------------------------------------------------

pub(crate) struct WinHttpResponse {
    pub status: u16,
    pub location: Option<String>,
    pub body: Vec<u8>,
}

struct WinHttpHandle(*mut c_void);

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

fn to_wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn last_winhttp_err(ctx: &str) -> String {
    let code = unsafe { GetLastError().0 };
    format!("{ctx} (WinHttp error {code})")
}

pub(crate) fn winhttp_request(
    verb: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
    timeout_ms: i32,
) -> Result<WinHttpResponse, String> {
    let mut collected = Vec::new();
    let (status, location) = winhttp_request_stream(
        verb,
        url,
        headers,
        body,
        timeout_ms,
        |chunk| {
            collected.extend_from_slice(chunk);
            Ok(())
        },
    )?;
    Ok(WinHttpResponse {
        status,
        location,
        body: collected,
    })
}

pub(crate) fn winhttp_request_stream<F>(
    verb: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
    timeout_ms: i32,
    mut on_chunk: F,
) -> Result<(u16, Option<String>), String>
where
    F: FnMut(&[u8]) -> Result<(), String>,
{
    let url = url.trim();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(format!("Unsupported URL scheme: {url}"));
    }
    let timeout_ms = timeout_ms.max(1000);
    let url_w = to_wide(url);
    let mut host_buf = vec![0u16; 512];
    let mut path_buf = vec![0u16; 4096];
    let mut comps = URL_COMPONENTS {
        dwStructSize: std::mem::size_of::<URL_COMPONENTS>() as u32,
        lpszHostName: PWSTR::from_raw(host_buf.as_mut_ptr()),
        dwHostNameLength: host_buf.len() as u32,
        lpszUrlPath: PWSTR::from_raw(path_buf.as_mut_ptr()),
        dwUrlPathLength: path_buf.len() as u32,
        ..Default::default()
    };
    unsafe {
        WinHttpCrackUrl(&url_w[..url_w.len() - 1], 0, &mut comps)
            .map_err(|_| last_winhttp_err("WinHttpCrackUrl failed"))?;
    }
    if comps.dwHostNameLength == 0 {
        return Err("URL has empty host".to_owned());
    }
    host_buf.truncate(comps.dwHostNameLength as usize);
    host_buf.push(0);

    let path_w = if comps.dwUrlPathLength == 0 {
        to_wide("/")
    } else {
        path_buf.truncate(comps.dwUrlPathLength as usize);
        path_buf.push(0);
        path_buf
    };
    let is_https = comps.nScheme.0 == 2 || url.starts_with("https://");
    let port = comps.nPort;

    let agent = to_wide("SuperCopy/1.0");
    let session = WinHttpHandle(unsafe {
        WinHttpOpen(
            PCWSTR::from_raw(agent.as_ptr()),
            WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        )
    });
    if session.0.is_null() {
        return Err(last_winhttp_err("WinHttpOpen failed"));
    }
    unsafe {
        let _ = WinHttpSetTimeouts(session.0, timeout_ms, timeout_ms, timeout_ms, timeout_ms);
    }

    let connect = WinHttpHandle(unsafe {
        WinHttpConnect(session.0, PCWSTR::from_raw(host_buf.as_ptr()), port, 0)
    });
    if connect.0.is_null() {
        return Err(last_winhttp_err("WinHttpConnect failed"));
    }

    let verb_w = to_wide(verb);
    let flags = if is_https {
        WINHTTP_FLAG_SECURE
    } else {
        WINHTTP_OPEN_REQUEST_FLAGS(0)
    };
    let request = WinHttpHandle(unsafe {
        WinHttpOpenRequest(
            connect.0,
            PCWSTR::from_raw(verb_w.as_ptr()),
            PCWSTR::from_raw(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        )
    });
    if request.0.is_null() {
        return Err(last_winhttp_err("WinHttpOpenRequest failed"));
    }

    if !headers.is_empty() {
        let mut hdr_str = String::new();
        for (k, v) in headers {
            hdr_str.push_str(k);
            hdr_str.push_str(": ");
            hdr_str.push_str(v);
            hdr_str.push_str("\r\n");
        }
        let hdr_w = to_wide(&hdr_str);
        unsafe {
            WinHttpAddRequestHeaders(
                request.0,
                &hdr_w[..hdr_w.len() - 1],
                WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
            )
            .map_err(|_| last_winhttp_err("WinHttpAddRequestHeaders failed"))?;
        }
    }

    let body_slice = body.unwrap_or(&[]);
    let body_ptr = if body_slice.is_empty() {
        None
    } else {
        Some(body_slice.as_ptr() as *const c_void)
    };
    let body_len = u32::try_from(body_slice.len()).map_err(|_| "HTTP request body too large")?;
    unsafe {
        WinHttpSendRequest(request.0, None, body_ptr, body_len, body_len, 0)
            .map_err(|_| last_winhttp_err("WinHttpSendRequest failed"))?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut())
            .map_err(|_| last_winhttp_err("WinHttpReceiveResponse failed"))?;
    }

    let mut status_code: u32 = 0;
    let mut status_size = std::mem::size_of::<u32>() as u32;
    unsafe {
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status_code as *mut u32 as *mut c_void),
            &mut status_size,
            std::ptr::null_mut(),
        )
        .map_err(|_| last_winhttp_err("WinHttpQueryHeaders(status) failed"))?;
    }

    // Optional Location header (used by Google Drive resumable upload initiation)
    let mut loc_buf = vec![0u16; 2048];
    let mut loc_bytes = (loc_buf.len() * 2) as u32;
    let location = unsafe {
        if WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_LOCATION,
            PCWSTR::null(),
            Some(loc_buf.as_mut_ptr() as *mut c_void),
            &mut loc_bytes,
            std::ptr::null_mut(),
        )
        .is_ok()
        {
            let wlen = (loc_bytes as usize) / 2;
            let s = String::from_utf16_lossy(&loc_buf[..wlen.min(loc_buf.len())])
                .trim_end_matches('\0')
                .trim()
                .to_owned();
            if s.is_empty() { None } else { Some(s) }
        } else {
            None
        }
    };

    let mut read_buf = vec![0u8; 64 * 1024];
    loop {
        let mut avail: u32 = 0;
        unsafe {
            WinHttpQueryDataAvailable(request.0, &mut avail)
                .map_err(|_| last_winhttp_err("WinHttpQueryDataAvailable failed"))?;
        }
        if avail == 0 {
            break;
        }
        let to_read = (avail as usize).min(read_buf.len()) as u32;
        let mut got: u32 = 0;
        unsafe {
            WinHttpReadData(
                request.0,
                read_buf.as_mut_ptr() as *mut c_void,
                to_read,
                &mut got,
            )
            .map_err(|_| last_winhttp_err("WinHttpReadData failed"))?;
        }
        if got == 0 {
            break;
        }
        on_chunk(&read_buf[..got as usize])?;
    }

    Ok((status_code as u16, location))
}
