//! Native WebDAV / WebDAVS client built on WinHTTP (`winhttp.dll`, part of every supported
//! Windows version — no extra runtime, no third-party crate).
//!
//! This backs the `webdav://` and `webdavs://` protocols the FTP/FTPS dialog offers, so those
//! protocols stop reporting "engine not implemented". Supported operations mirror the FTP client:
//! listing (`PROPFIND`), download (`GET`), upload (`PUT`), directory creation (`MKCOL`), delete
//! (`DELETE`) and rename (`MOVE`).
//!
//! SFTP is intentionally *not* here: it needs a full SSH2 transport (key exchange, host-key
//! verification, ciphers, MACs). Implementing that by hand is a security hazard, so the UI reports
//! it as unsupported instead of pretending to support it.

#![allow(non_snake_case)]

use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};

use windows::core::PCWSTR;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Networking::WinHttp::{
    WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen,
    WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts, WinHttpWriteData,
    WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, WINHTTP_ADDREQ_FLAG_ADD, WINHTTP_ADDREQ_FLAG_REPLACE,
    WINHTTP_FLAG_SECURE, WINHTTP_OPEN_REQUEST_FLAGS, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_STATUS_CODE,
};
use windows::Win32::System::Threading::WaitForSingleObject;

use crate::core::path_utils::to_wide;

// --- WinHTTP option constants (not all re-exported by the windows crate) ----------------------
const WINHTTP_OPTION_SECURITY_FLAGS: u32 = 31;
const SECURITY_FLAG_IGNORE_UNKNOWN_CA: u32 = 0x0000_0100;
const SECURITY_FLAG_IGNORE_CERT_CN_INVALID: u32 = 0x0000_1000;
const SECURITY_FLAG_IGNORE_CERT_DATE_INVALID: u32 = 0x0000_2000;
const SECURITY_FLAG_IGNORE_WRONG_USAGE: u32 = 0x0000_0200;

/// A remote file or folder returned by a WebDAV listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebDavEntry {
    /// Path relative to the queried directory (no leading slash).
    pub name: String,
    pub is_directory: bool,
    pub size: u64,
    pub modified_unix: Option<i64>,
}

fn parse_webdav_month(mon: &str) -> Option<u32> {
    match mon.to_ascii_lowercase().as_str() {
        "jan" => Some(1),
        "feb" => Some(2),
        "mar" => Some(3),
        "apr" => Some(4),
        "may" => Some(5),
        "jun" => Some(6),
        "jul" => Some(7),
        "aug" => Some(8),
        "sep" => Some(9),
        "oct" => Some(10),
        "nov" => Some(11),
        "dec" => Some(12),
        _ => None,
    }
}

/// Parses RFC 1123 (`Wed, 21 Oct 2025 07:28:00 GMT`) or ISO 8601 (`2025-10-21T07:28:00Z`).
fn parse_webdav_timestamp(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    // ISO 8601: YYYY-MM-DDTHH:MM:SS[Z]
    if s.len() >= 19
        && s.as_bytes()[..19].is_ascii()
        && s.as_bytes()[4] == b'-'
        && s.as_bytes()[10] == b'T'
    {
        let year: i32 = s[0..4].parse().ok()?;
        let month: u32 = s[5..7].parse().ok()?;
        let day: u32 = s[8..10].parse().ok()?;
        let hour: u32 = s[11..13].parse().ok()?;
        let minute: u32 = s[14..16].parse().ok()?;
        let second: u32 = s[17..19].parse().ok()?;
        return crate::core::browser::unix_secs_from_ymd_hms(year, month, day, hour, minute, second);
    }
    // RFC 1123: `Wed, 21 Oct 2025 07:28:00 GMT`
    let after_comma = s.split_once(',').map(|(_, r)| r).unwrap_or(s);
    let parts: Vec<&str> = after_comma.split_whitespace().collect();
    if parts.len() >= 4 {
        let day: u32 = parts[0].parse().ok()?;
        let month = parse_webdav_month(parts[1])?;
        let year: i32 = parts[2].parse().ok()?;
        let mut tparts = parts[3].split(':');
        let hour: u32 = tparts.next()?.parse().ok()?;
        let minute: u32 = tparts.next()?.parse().ok()?;
        let second: u32 = tparts.next()?.parse().ok()?;
        return crate::core::browser::unix_secs_from_ymd_hms(year, month, day, hour, minute, second);
    }
    None
}

struct Handle(*mut core::ffi::c_void);

impl Handle {
    fn valid(&self) -> bool {
        !self.0.is_null()
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the handle came from WinHttpOpen/WinHttpConnect/WinHttpOpenRequest.
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

/// Percent-encodes a WebDAV path segment-wise, leaving the separators intact.
fn encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len() + 8);
    for ch in path.chars() {
        match ch {
            '/' | '-' | '.' | '_' | '~' => out.push(ch),
            c if c.is_ascii_alphanumeric() => out.push(c),
            c => {
                let mut buf = [0u8; 4];
                for byte in c.encode_utf8(&mut buf).as_bytes() {
                    out.push_str(&format!("%{:02X}", byte));
                }
            }
        }
    }
    out
}

/// Base64 (RFC 4648) — used only for the HTTP Basic `Authorization` header.
pub fn base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((input.len() + 2) / 3 * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[(triple >> 18) as usize & 0x3F] as char);
        out.push(TABLE[(triple >> 12) as usize & 0x3F] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(triple >> 6) as usize & 0x3F] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[triple as usize & 0x3F] as char
        } else {
            '='
        });
    }
    out
}

/// One tag found in an XML document.
struct Tag {
    /// Local name without the namespace prefix, lowercased (`D:href` -> `href`).
    local: String,
    /// Byte offset of the tag's `<`.
    start: usize,
    /// Byte offset of the byte just after the tag's `>`.
    body_start: usize,
    /// True for `</name>`.
    closing: bool,
    /// True for `<name/>`.
    empty: bool,
}

/// Tokenizes the tags of a small, well-formed XML document (no CDATA, which DAV servers do not use
/// in `multistatus` bodies).
fn scan_tags(xml: &str) -> Vec<Tag> {
    let bytes = xml.as_bytes();
    let mut tags = Vec::new();
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        let Some(gt_rel) = xml[i..].find('>') else { break };
        let gt = i + gt_rel;
        let inner = &xml[i + 1..gt];
        let trimmed = inner.trim();

        // Skip declarations, processing instructions and comments.
        if trimmed.starts_with('?') || trimmed.starts_with('!') {
            i = gt + 1;
            continue;
        }

        let closing = trimmed.starts_with('/');
        let empty = trimmed.ends_with('/');
        let name_part = trimmed
            .trim_start_matches('/')
            .trim_end_matches('/')
            .trim();
        let name_only = name_part.split_whitespace().next().unwrap_or("");
        let local = name_only
            .rsplit(':')
            .next()
            .unwrap_or(name_only)
            .to_ascii_lowercase();

        tags.push(Tag {
            local,
            start: i,
            body_start: gt + 1,
            closing,
            empty,
        });
        i = gt + 1;
    }
    tags
}

/// Returns the text of the first element with this local name (namespace prefix insensitive).
fn xml_value(xml: &str, local: &str) -> Option<String> {
    let tags = scan_tags(xml);
    for (idx, tag) in tags.iter().enumerate() {
        if tag.closing || tag.local != local {
            continue;
        }
        if tag.empty {
            return Some(String::new());
        }
        let mut depth = 0usize;
        for other in tags.iter().skip(idx + 1) {
            if other.local != local || other.empty {
                continue;
            }
            if other.closing {
                if depth == 0 {
                    return Some(xml_unescape(xml[tag.body_start..other.start].trim()));
                }
                depth -= 1;
            } else {
                depth += 1;
            }
        }
        return None;
    }
    None
}

fn xml_unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

/// Splits a `PROPFIND` multistatus body into one fragment per `<response>` element.
fn xml_responses(xml: &str) -> Vec<String> {
    let tags = scan_tags(xml);
    let mut out = Vec::new();
    for (idx, tag) in tags.iter().enumerate() {
        if tag.closing || tag.local != "response" || tag.empty {
            continue;
        }
        let mut depth = 0usize;
        for other in tags.iter().skip(idx + 1) {
            if other.local != "response" || other.empty {
                continue;
            }
            if other.closing {
                if depth == 0 {
                    out.push(xml[tag.body_start..other.start].to_string());
                    break;
                }
                depth -= 1;
            } else {
                depth += 1;
            }
        }
    }
    out
}

/// Parses a `PROPFIND` (Depth: 1) multistatus body into entries for `requested_path`.
///
/// The queried collection itself and the `..` parent entry are dropped, matching the FTP client's
/// listing shape so the UI can treat both protocols identically.
pub fn parse_propfind(xml: &str, requested_path: &str) -> Vec<WebDavEntry> {
    let trimmed_request = requested_path.trim_end_matches('/');
    let mut entries = Vec::new();

    for fragment in xml_responses(xml) {
        let Some(href) = xml_value(&fragment, "href") else {
            continue;
        };
        let decoded = crate::core::remote::percent_decode(href.trim());
        let path_only = match decoded.find("://") {
            // Absolute URL: keep only the path component after the authority.
            Some(scheme_end) => {
                let after = &decoded[scheme_end + 3..];
                match after.find('/') {
                    Some(slash) => after[slash..].to_string(),
                    None => "/".to_string(),
                }
            }
            None => decoded,
        };

        let cleaned = path_only.trim_end_matches('/');
        if cleaned.is_empty() {
            continue;
        }
        // Skip the directory being listed.
        if !trimmed_request.is_empty() && cleaned.trim_end_matches('/') == trimmed_request {
            continue;
        }
        let name = cleaned.rsplit('/').next().unwrap_or_default().to_string();
        if name.is_empty() || name == "." || name == ".." {
            continue;
        }

        let is_directory = xml_value(&fragment, "collection").is_some()
            || xml_value(&fragment, "iscollection")
                .map(|v| v.eq_ignore_ascii_case("1") || v.eq_ignore_ascii_case("true"))
                .unwrap_or(false);
        let size = xml_value(&fragment, "getcontentlength")
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(0);
        let modified_unix = xml_value(&fragment, "getlastmodified")
            .and_then(|v| parse_webdav_timestamp(&v));

        entries.push(WebDavEntry {
            name,
            is_directory,
            size,
            modified_unix,
        });
    }

    entries.sort_by(|a, b| {
        b.is_directory
            .cmp(&a.is_directory)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    entries
}

/// The `Content-Length` a PUT may announce for a 64-bit file size.
///
/// `WinHttpSendRequest`'s `dwTotalLength` is a `DWORD`; casting a >4 GiB size to `u32` would
/// announce a truncated body and corrupt the upload. Returning `None` makes the caller pass `0`,
/// which makes WinHTTP send the body with chunked transfer encoding instead — the server still
/// receives every byte, and no length is ever wrapped.
pub fn content_length_for(total_len: u64) -> Option<u32> {
    u32::try_from(total_len).ok()
}

/// A WebDAV endpoint (one host:port + credentials).
pub struct WebDavSession {
    session: Handle,
    connection: Handle,
    host: String,
    port: u16,
    secure: bool,
    accept_untrusted: bool,
    user: Option<String>,
    pass: Option<String>,
    /// Path prefix configured for this site (always starts with '/', no trailing slash).
    base_path: String,
}

impl WebDavSession {
    /// Opens a WinHTTP session and connection to `host:port`.
    #[allow(clippy::too_many_arguments)]
    pub fn connect(
        host: &str,
        port: u16,
        secure: bool,
        user: Option<&str>,
        pass: Option<&str>,
        accept_untrusted: bool,
        base_path: &str,
        timeout_secs: u32,
    ) -> Result<Self, String> {
        let agent = to_wide("SuperCopy/1.0");
        // SAFETY: the agent string is NUL-terminated and outlives the call.
        let session = Handle(unsafe {
            WinHttpOpen(
                PCWSTR::from_raw(agent.as_ptr()),
                WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            )
        });
        if !session.valid() {
            return Err(format!(
                "WebDAV: WinHttpOpen failed (Win32 error {})",
                std::io::Error::last_os_error()
            ));
        }

        let ms = timeout_secs.max(5) * 1000;
        // SAFETY: session is a live WinHTTP handle.
        unsafe {
            let _ = WinHttpSetTimeouts(session.0, ms as i32, ms as i32, ms as i32, ms as i32);
        }

        let wide_host = to_wide(host);
        // SAFETY: the host string is NUL-terminated; the connection handle is owned by `Handle`.
        let connection = Handle(unsafe {
            WinHttpConnect(
                session.0,
                PCWSTR::from_raw(wide_host.as_ptr()),
                port,
                0,
            )
        });
        if !connection.valid() {
            return Err(format!(
                "WebDAV: cannot connect to {host}:{port} (Win32 error {})",
                std::io::Error::last_os_error()
            ));
        }

        let mut base = base_path.trim().to_string();
        if !base.starts_with('/') {
            base.insert(0, '/');
        }
        let base = base.trim_end_matches('/').to_string();

        Ok(Self {
            session,
            connection,
            host: host.to_string(),
            port,
            secure,
            accept_untrusted,
            user: user.map(|u| u.to_string()).filter(|u| !u.is_empty()),
            pass: pass.map(|p| p.to_string()),
            base_path: base,
        })
    }

    /// Absolute encoded URL for a remote path (used for logs and error messages).
    pub fn url_for(&self, path: &str) -> String {
        let joined = self.absolute_path(path);
        format!(
            "{}://{}:{}{}",
            if self.secure { "https" } else { "http" },
            self.host,
            self.port,
            encode_path(&joined)
        )
    }

    fn absolute_path(&self, path: &str) -> String {
        let mut p = path.trim().to_string();
        if p.is_empty() {
            p = "/".to_string();
        }
        if !p.starts_with('/') {
            p.insert(0, '/');
        }
        if self.base_path.is_empty() || self.base_path == "/" {
            return p;
        }
        if p == self.base_path || p.starts_with(&format!("{}/", self.base_path)) {
            return p;
        }
        format!(
            "{}/{}",
            self.base_path,
            p.trim_start_matches('/')
        )
        .trim_end_matches('/')
        .to_string()
    }

    fn auth_headers(&self) -> Vec<u16> {
        match (&self.user, &self.pass) {
            (Some(user), pass) => {
                let token = format!("{}:{}", user, pass.as_deref().unwrap_or(""));
                let header = format!("Authorization: Basic {}\r\n", base64(token.as_bytes()));
                to_wide(&header)
            }
            _ => to_wide(""),
        }
    }

    /// Sends `method` to `path` and returns `(status_code, body_bytes)`.
    fn request(
        &self,
        method: &str,
        path: &str,
        extra_headers: &str,
        body: Option<&[u8]>,
    ) -> Result<(u32, Vec<u8>), String> {
        let verb = to_wide(method);
        let target = encode_path(&self.absolute_path(path));
        let wide_target = to_wide(&target);

        let flags = WINHTTP_OPEN_REQUEST_FLAGS(if self.secure {
            WINHTTP_FLAG_SECURE.0
        } else {
            0
        });

        // SAFETY: the verb/target strings outlive the call; all handles are owned.
        let request = Handle(unsafe {
            WinHttpOpenRequest(
                self.connection.0,
                PCWSTR::from_raw(verb.as_ptr()),
                PCWSTR::from_raw(wide_target.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                flags,
            )
        });
        if !request.valid() {
            return Err(format!(
                "WebDAV: cannot create the {method} request for {target} (Win32 error {})",
                std::io::Error::last_os_error()
            ));
        }

        if self.secure && self.accept_untrusted {
            let mut sec_flags: u32 = SECURITY_FLAG_IGNORE_UNKNOWN_CA
                | SECURITY_FLAG_IGNORE_CERT_CN_INVALID
                | SECURITY_FLAG_IGNORE_CERT_DATE_INVALID
                | SECURITY_FLAG_IGNORE_WRONG_USAGE;
            let bytes = unsafe {
                core::slice::from_raw_parts_mut(
                    &mut sec_flags as *mut u32 as *mut u8,
                    core::mem::size_of::<u32>(),
                )
            };
            // SAFETY: the option buffer is a live u32 for the duration of the call.
            unsafe {
                let _ = WinHttpSetOption(Some(request.0), WINHTTP_OPTION_SECURITY_FLAGS, Some(bytes));
            }
        }

        let mut headers = String::new();
        if self.user.is_some() {
            let auth = String::from_utf16_lossy(&self.auth_headers());
            headers.push_str(auth.trim_end_matches('\0'));
        }
        if !extra_headers.is_empty() {
            if !headers.is_empty() && !headers.ends_with("\r\n") {
                headers.push_str("\r\n");
            }
            headers.push_str(extra_headers);
            headers.push_str("\r\n");
        }
        if !headers.is_empty() {
            let wide_headers = to_wide(&headers);
            // SAFETY: the header block is NUL-terminated and lives for the call.
            unsafe {
                let _ = WinHttpAddRequestHeaders(
                    request.0,
                    &wide_headers[..wide_headers.len() - 1],
                    WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
                );
            }
        }

        // SAFETY: request is live; the body pointer/length describe a live slice.
        unsafe {
            WinHttpSendRequest(
                request.0,
                None,
                body.map(|b| b.as_ptr() as *const core::ffi::c_void),
                body.map(|b| b.len() as u32).unwrap_or(0),
                body.map(|b| b.len() as u32).unwrap_or(0),
                0,
            )
            .map_err(|e| {
                Self::format_winhttp_error(method, &target, e.code().0 as u32, &e.to_string())
            })?;
            WinHttpReceiveResponse(request.0, std::ptr::null_mut()).map_err(|e| {
                Self::format_winhttp_error(method, &target, e.code().0 as u32, &e.to_string())
            })?;
        }

        let status = self.query_status(request.0);
        let body = self.read_all(request.0)?;
        Ok((status, body))
    }

    fn query_status(&self, request: *mut core::ffi::c_void) -> u32 {
        let mut code: u32 = 0;
        let mut len = core::mem::size_of::<u32>() as u32;
        // SAFETY: the out-parameters point at live locals sized for a DWORD status code.
        let ok = unsafe {
            WinHttpQueryHeaders(
                request,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some(&mut code as *mut u32 as *mut core::ffi::c_void),
                &mut len,
                std::ptr::null_mut(),
            )
        };
        if ok.is_ok() {
            code
        } else {
            0
        }
    }

    fn read_all(&self, request: *mut core::ffi::c_void) -> Result<Vec<u8>, String> {
        const MAX_RESPONSE_BODY_BYTES: usize = 64 * 1024 * 1024;
        let mut out = Vec::new();
        let mut buf = [0u8; 16 * 1024];
        loop {
            let mut read: u32 = 0;
            // SAFETY: the buffer and out-parameter are live for the call.
            unsafe {
                WinHttpReadData(
                    request,
                    buf.as_mut_ptr() as *mut core::ffi::c_void,
                    buf.len() as u32,
                    &mut read,
                )
                .map_err(|e| format!("WebDAV: read failed: {e}"))?;
            }
            if read == 0 {
                break;
            }
            if out.len().saturating_add(read as usize) > MAX_RESPONSE_BODY_BYTES {
                return Err("WebDAV: response body exceeded 64 MiB limit".to_string());
            }
            out.extend_from_slice(&buf[..read as usize]);
        }
        Ok(out)
    }

    fn format_winhttp_error(method: &str, target: &str, hr_or_code: u32, raw: &str) -> String {
    let win32 = hr_or_code & 0xFFFF;
    match win32 {
        12002 => format!("WebDAV: {method} {target} timed out (WinHTTP 12002). Check network latency or increase timeout."),
        12007 => format!("WebDAV: host name could not be resolved for {target} (WinHTTP 12007)."),
        12029 => format!("WebDAV: cannot connect to server for {target} (WinHTTP 12029 — connection refused or port closed)."),
        12038 | 12044 | 12045 | 12175 => format!(
            "WebDAV: TLS certificate check failed for {target} (WinHTTP {win32}). Enable 'Accept untrusted certificates' for self-signed servers."
        ),
        _ => format!("WebDAV: {method} {target} failed: {raw}"),
    }
}

/// Lists `path` with `PROPFIND` (Depth: 1).
    pub fn list_directory(&self, path: &str) -> Result<Vec<WebDavEntry>, String> {
        let (status, body) = self.request(
            "PROPFIND",
            path,
            "Depth: 1\r\nContent-Type: application/xml; charset=\"utf-8\"",
            Some(
                br#"<?xml version="1.0" encoding="utf-8"?>
<D:propfind xmlns:D="DAV:"><D:prop>
<D:resourcetype/><D:getcontentlength/><D:getlastmodified/>
</D:prop></D:propfind>"#,
            ),
        )?;

        if status != 207 && status != 200 {
            return Err(format!(
                "WebDAV listing of '{}' failed: HTTP {status}",
                self.url_for(path)
            ));
        }
        let text = String::from_utf8_lossy(&body).into_owned();
        Ok(parse_propfind(&text, &self.absolute_path(path)))
    }

    /// Probes `/` so `connect` can report credentials/TLS problems early.
    pub fn probe(&self) -> Result<(), String> {
        self.probe_path("/")
    }

    /// Probes a specific remote path (`Depth: 0`) so test/connect validates credentials, TLS,
    /// permissions (403 is rejected, not treated as success), and path existence.
    pub fn probe_path(&self, path: &str) -> Result<(), String> {
        let target = if path.trim().is_empty() { "/" } else { path };
        let (status, _) = self.request("PROPFIND", target, "Depth: 0", None)?;
        match status {
            200 | 207 | 405 => Ok(()),
            401 => Err(
                "WebDAV: authentication failed (HTTP 401). Check the user name and password."
                    .to_string(),
            ),
            403 => Err(format!(
                "WebDAV: access denied to '{}' (HTTP 403). Check account permissions or credentials.",
                self.url_for(target)
            )),
            404 => Err(format!(
                "WebDAV: '{}' was not found (HTTP 404). Check the remote path.",
                self.url_for(target)
            )),
            407 => Err(
                "WebDAV: proxy authentication required (HTTP 407).".to_string(),
            ),
            0 => Err("WebDAV: the server did not answer the PROPFIND probe.".to_string()),
            other => Err(format!(
                "WebDAV: server answered HTTP {other} to the PROPFIND probe for '{}'.",
                self.url_for(target)
            )),
        }
    }

    /// Creates `remote_dir` and its parents (idempotent; existing collections are fine).
    pub fn create_directory_all(&self, remote_dir: &str) -> Result<(), String> {
        let absolute = self.absolute_path(remote_dir);
        let mut current = String::new();
        for part in absolute.split('/').filter(|p| !p.is_empty()) {
            current.push('/');
            current.push_str(part);
            let (status, _) = self.request("MKCOL", &current, "", None)?;
            // 201 Created, 405 Method Not Allowed (already exists) and 301 are all "usable".
            if !matches!(status, 200 | 201 | 204 | 301 | 405) {
                return Err(format!(
                    "WebDAV: MKCOL '{}' failed with HTTP {status}",
                    self.url_for(&current)
                ));
            }
        }
        Ok(())
    }

    /// Deletes a remote file or collection.
    pub fn delete(&self, remote_path: &str) -> Result<(), String> {
        let (status, _) = self.request("DELETE", remote_path, "", None)?;
        if matches!(status, 200 | 202 | 204) {
            Ok(())
        } else {
            Err(format!(
                "WebDAV: DELETE '{}' failed with HTTP {status}",
                self.url_for(remote_path)
            ))
        }
    }

    /// Renames/moves a remote entry.
    pub fn rename(&self, from: &str, to: &str) -> Result<(), String> {
        let destination = self.url_for(to);
        let headers = format!("Destination: {destination}\r\nOverwrite: T");
        let (status, _) = self.request("MOVE", from, &headers, None)?;
        if matches!(status, 200 | 201 | 204) {
            Ok(())
        } else {
            Err(format!(
                "WebDAV: MOVE '{}' -> '{}' failed with HTTP {status}",
                self.url_for(from),
                destination
            ))
        }
    }

    /// Downloads `remote_path` into `local_path`, reporting progress and honouring cancel/pause.
    pub fn download_file_streaming<F>(
        &self,
        remote_path: &str,
        local_path: &str,
        cancel: &AtomicBool,
        pause_handle: Option<HANDLE>,
        mut on_progress: F,
    ) -> Result<u64, String>
    where
        F: FnMut(u64),
    {
        if let Some(parent) = std::path::Path::new(local_path).parent() {
            let _ = std::fs::create_dir_all(parent);
        }

        let verb = to_wide("GET");
        let target = encode_path(&self.absolute_path(remote_path));
        let wide_target = to_wide(&target);
        let flags = WINHTTP_OPEN_REQUEST_FLAGS(if self.secure {
            WINHTTP_FLAG_SECURE.0
        } else {
            0
        });

        // SAFETY: strings outlive the call; handles are owned by `Handle`.
        let request = Handle(unsafe {
            WinHttpOpenRequest(
                self.connection.0,
                PCWSTR::from_raw(verb.as_ptr()),
                PCWSTR::from_raw(wide_target.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                flags,
            )
        });
        if !request.valid() {
            return Err(format!("WebDAV: cannot open GET for {target}"));
        }

        if self.secure && self.accept_untrusted {
            let mut sec_flags: u32 = SECURITY_FLAG_IGNORE_UNKNOWN_CA
                | SECURITY_FLAG_IGNORE_CERT_CN_INVALID
                | SECURITY_FLAG_IGNORE_CERT_DATE_INVALID
                | SECURITY_FLAG_IGNORE_WRONG_USAGE;
            let bytes = unsafe {
                core::slice::from_raw_parts_mut(
                    &mut sec_flags as *mut u32 as *mut u8,
                    core::mem::size_of::<u32>(),
                )
            };
            unsafe {
                let _ = WinHttpSetOption(Some(request.0), WINHTTP_OPTION_SECURITY_FLAGS, Some(bytes));
            }
        }

        if self.user.is_some() {
            let headers = self.auth_headers();
            // SAFETY: the header block lives for the call.
            unsafe {
                let _ = WinHttpAddRequestHeaders(
                    request.0,
                    &headers[..headers.len().saturating_sub(1)],
                    WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
                );
            }
        }

        // SAFETY: request is live; no request body is sent for GET.
        unsafe {
            WinHttpSendRequest(request.0, None, None, 0, 0, 0)
                .map_err(|e| format!("WebDAV: GET {target} failed to send: {e}"))?;
            WinHttpReceiveResponse(request.0, std::ptr::null_mut())
                .map_err(|e| format!("WebDAV: GET {target} failed to receive: {e}"))?;
        }

        let status = self.query_status(request.0);
        if status != 200 && status != 206 {
            let _ = self.read_all(request.0);
            return Err(format!(
                "WebDAV: GET '{}' failed with HTTP {status}",
                self.url_for(remote_path)
            ));
        }

        let mut file = std::fs::File::create(local_path)
            .map_err(|e| format!("WebDAV: cannot create '{local_path}': {e}"))?;

        let mut total = 0u64;
        let mut buf = [0u8; 64 * 1024];
        loop {
            if cancel.load(Ordering::SeqCst) {
                drop(file);
                let _ = std::fs::remove_file(local_path);
                return Err("Operation cancelled".to_string());
            }
            if let Some(pause) = pause_handle {
                if !pause.is_invalid() {
                    while !cancel.load(Ordering::SeqCst) {
                        let r = unsafe { WaitForSingleObject(pause, 50) };
                        if r == windows::Win32::Foundation::WAIT_OBJECT_0 {
                            break;
                        }
                    }
                    if cancel.load(Ordering::SeqCst) {
                        return Err("Operation cancelled".to_string());
                    }
                }
            }

            let mut read: u32 = 0;
            // SAFETY: buffer and out-parameter are live for the call.
            unsafe {
                WinHttpReadData(
                    request.0,
                    buf.as_mut_ptr() as *mut core::ffi::c_void,
                    buf.len() as u32,
                    &mut read,
                )
                .map_err(|e| format!("WebDAV: download read failed: {e}"))?;
            }
            if read == 0 {
                break;
            }
            file.write_all(&buf[..read as usize])
                .map_err(|e| format!("WebDAV: cannot write '{local_path}': {e}"))?;
            total += read as u64;
            on_progress(total);
        }
        file.flush().ok();
        Ok(total)
    }

    /// Uploads `local_path` to `remote_path` with `PUT`.
    pub fn upload_file_streaming<F>(
        &self,
        local_path: &str,
        remote_path: &str,
        cancel: &AtomicBool,
        pause_handle: Option<HANDLE>,
        mut on_progress: F,
    ) -> Result<u64, String>
    where
        F: FnMut(u64),
    {
        let mut src = std::fs::File::open(local_path)
            .map_err(|e| format!("WebDAV: cannot open '{local_path}': {e}"))?;
        let total_len = src
            .metadata()
            .map_err(|e| format!("WebDAV: cannot measure '{local_path}': {e}"))?
            .len();

        // Ensure the parent collection exists (MKCOL is idempotent).
        if let Some(idx) = self.absolute_path(remote_path).rfind('/') {
            let parent = self.absolute_path(remote_path)[..idx].to_string();
            if !parent.is_empty() {
                let _ = self.create_directory_all(&parent);
            }
        }

        let verb = to_wide("PUT");
        let target = encode_path(&self.absolute_path(remote_path));
        let wide_target = to_wide(&target);
        let flags = WINHTTP_OPEN_REQUEST_FLAGS(if self.secure {
            WINHTTP_FLAG_SECURE.0
        } else {
            0
        });

        // SAFETY: strings outlive the call; handles are owned by `Handle`.
        let request = Handle(unsafe {
            WinHttpOpenRequest(
                self.connection.0,
                PCWSTR::from_raw(verb.as_ptr()),
                PCWSTR::from_raw(wide_target.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                flags,
            )
        });
        if !request.valid() {
            return Err(format!("WebDAV: cannot open PUT for {target}"));
        }

        if self.secure && self.accept_untrusted {
            let mut sec_flags: u32 = SECURITY_FLAG_IGNORE_UNKNOWN_CA
                | SECURITY_FLAG_IGNORE_CERT_CN_INVALID
                | SECURITY_FLAG_IGNORE_CERT_DATE_INVALID
                | SECURITY_FLAG_IGNORE_WRONG_USAGE;
            let bytes = unsafe {
                core::slice::from_raw_parts_mut(
                    &mut sec_flags as *mut u32 as *mut u8,
                    core::mem::size_of::<u32>(),
                )
            };
            unsafe {
                let _ = WinHttpSetOption(Some(request.0), WINHTTP_OPTION_SECURITY_FLAGS, Some(bytes));
            }
        }

        let mut headers = String::new();
        if self.user.is_some() {
            headers.push_str(String::from_utf16_lossy(&self.auth_headers()).trim_end_matches('\0'));
            headers.push_str("\r\n");
        }
        // `WinHttpSendRequest`'s dwTotalLength provides Content-Length; adding it manually too
        // makes some servers reject the PUT as a duplicate header. The value is a DWORD, so a
        // >4 GiB body announces no length at all (0) and is streamed with chunked encoding by
        // WinHTTP — never truncated to 32 bits.
        let announced_length = content_length_for(total_len);
        let wide_headers = to_wide(&headers);

        // SAFETY: request and header block are live; the body is streamed below.
        unsafe {
            WinHttpAddRequestHeaders(
                request.0,
                &wide_headers[..wide_headers.len().saturating_sub(1)],
                WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
            )
            .map_err(|e| format!("WebDAV: PUT headers rejected: {e}"))?;
            WinHttpSendRequest(
                request.0,
                None,
                None,
                0,
                announced_length.unwrap_or(0),
                0,
            )
            .map_err(|e| format!("WebDAV: PUT {target} failed to start: {e}"))?;
        }

        let mut total = 0u64;
        let mut buf = [0u8; 64 * 1024];
        loop {
            if cancel.load(Ordering::SeqCst) {
                return Err("Operation cancelled".to_string());
            }
            if let Some(pause) = pause_handle {
                if !pause.is_invalid() {
                    while !cancel.load(Ordering::SeqCst) {
                        let r = unsafe { WaitForSingleObject(pause, 50) };
                        if r == windows::Win32::Foundation::WAIT_OBJECT_0 {
                            break;
                        }
                    }
                    if cancel.load(Ordering::SeqCst) {
                        return Err("Operation cancelled".to_string());
                    }
                }
            }
            let n = src
                .read(&mut buf)
                .map_err(|e| format!("WebDAV: cannot read '{local_path}': {e}"))?;
            if n == 0 {
                break;
            }
            let mut written: u32 = 0;
            // SAFETY: buffer and out-parameter are live for the call.
            unsafe {
                WinHttpWriteData(
                    request.0,
                    Some(buf.as_ptr() as *const core::ffi::c_void),
                    n as u32,
                    &mut written,
                )
                .map_err(|e| format!("WebDAV: upload write failed: {e}"))?;
            }
            total += written as u64;
            on_progress(total);
        }

        // SAFETY: request is live; clamps the response for this request.
        unsafe {
            WinHttpReceiveResponse(request.0, std::ptr::null_mut())
                .map_err(|e| format!("WebDAV: PUT {target} failed to finish: {e}"))?;
        }
        let status = self.query_status(request.0);
        if !matches!(status, 200 | 201 | 204) {
            return Err(format!(
                "WebDAV: PUT '{}' failed with HTTP {status}",
                self.url_for(remote_path)
            ));
        }
        Ok(total)
    }

    /// Keeps the session/connection handles alive for the lifetime of the transfer.
    pub fn endpoint(&self) -> (&str, u16) {
        (&self.host, self.port)
    }

    /// WinHTTP session handle (kept so the connection stays valid).
    pub fn session_handle(&self) -> *mut core::ffi::c_void {
        self.session.0
    }
}

/// Sends a JSON POST to an absolute `https://host[:port]/path` URL and returns the response body.
///
/// Used by online licence activation, which needs the same WinHTTP plumbing but no WebDAV verbs.
/// TLS is provided by WinHTTP (system trust); the caller is responsible for enforcing `https://`
/// where that matters.
pub fn http_post_json(url: &str, body: &str, timeout_secs: u32) -> Result<String, String> {
    let (status, text) = http_post_json_auth(url, body, timeout_secs, None)?;
    if (200..300).contains(&status) {
        Ok(text)
    } else {
        Err(format!("HTTP {status} from {url}: {text}"))
    }
}

/// Sends a JSON POST and returns `(status_code, body)` without judging the status.
///
/// Licence refusals arrive with non-2xx codes (`404` for an unknown product, `429` for rate
/// limiting), so the caller — not this transport helper — decides what a status means.
pub fn http_post_json_auth(
    url: &str,
    body: &str,
    timeout_secs: u32,
    bearer: Option<&str>,
) -> Result<(u32, String), String> {
    let (secure, host, port, path) = split_absolute_url(url)?;

    let agent = to_wide("SuperCopy/1.0");
    // SAFETY: the agent string is NUL-terminated and outlives the call.
    let session = Handle(unsafe {
        WinHttpOpen(
            PCWSTR::from_raw(agent.as_ptr()),
            WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        )
    });
    if !session.valid() {
        return Err(format!(
            "WinHttpOpen failed (Win32 error {})",
            std::io::Error::last_os_error()
        ));
    }
    let ms = timeout_secs.max(5) * 1000;
    // SAFETY: session is a live WinHTTP handle.
    unsafe {
        let _ = WinHttpSetTimeouts(session.0, ms as i32, ms as i32, ms as i32, ms as i32);
    }

    let wide_host = to_wide(&host);
    // SAFETY: the host string is NUL-terminated; the connection handle is owned by `Handle`.
    let connection = Handle(unsafe {
        WinHttpConnect(session.0, PCWSTR::from_raw(wide_host.as_ptr()), port, 0)
    });
    if !connection.valid() {
        return Err(format!(
            "cannot connect to {host}:{port} (Win32 error {})",
            std::io::Error::last_os_error()
        ));
    }

    let verb = to_wide("POST");
    let wide_path = to_wide(&path);
    let flags = WINHTTP_OPEN_REQUEST_FLAGS(if secure {
        WINHTTP_FLAG_SECURE.0
    } else {
        0
    });
    // SAFETY: the strings outlive the call; handles are owned.
    let request = Handle(unsafe {
        WinHttpOpenRequest(
            connection.0,
            PCWSTR::from_raw(verb.as_ptr()),
            PCWSTR::from_raw(wide_path.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        )
    });
    if !request.valid() {
        return Err(format!(
            "cannot create the POST request for {path} (Win32 error {})",
            std::io::Error::last_os_error()
        ));
    }

    let mut header_text = String::from("Content-Type: application/json\r\nAccept: application/json\r\n");
    if let Some(token) = bearer {
        header_text.push_str(&format!("Authorization: Bearer {token}\r\n"));
    }
    let headers = to_wide(&header_text);
    // SAFETY: the header block is NUL-terminated; the slice excludes the terminator.
    unsafe {
        let _ = WinHttpAddRequestHeaders(
            request.0,
            &headers[..headers.len() - 1],
            WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
        );
    }

    let payload = body.as_bytes();
    // SAFETY: request is live; the body pointer/length describe a live slice.
    unsafe {
        WinHttpSendRequest(
            request.0,
            None,
            Some(payload.as_ptr() as *const core::ffi::c_void),
            payload.len() as u32,
            payload.len() as u32,
            0,
        )
        .map_err(|e| format!("POST {host}{path} failed to send: {e}"))?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut())
            .map_err(|e| format!("POST {host}{path} failed to receive: {e}"))?;
    }

    let mut code: u32 = 0;
    let mut len = core::mem::size_of::<u32>() as u32;
    // SAFETY: the out-parameters point at live locals sized for a DWORD status code.
    let status_ok = unsafe {
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut code as *mut u32 as *mut core::ffi::c_void),
            &mut len,
            std::ptr::null_mut(),
        )
    };

    let mut out = Vec::new();
    let mut buf = [0u8; 16 * 1024];
    loop {
        let mut read: u32 = 0;
        // SAFETY: the buffer and out-parameter are live for the call.
        let result = unsafe {
            WinHttpReadData(
                request.0,
                buf.as_mut_ptr() as *mut core::ffi::c_void,
                buf.len() as u32,
                &mut read,
            )
        };
        if let Err(e) = result {
            return Err(format!("POST {host}{path} read failed: {e}"));
        }
        if read == 0 {
            break;
        }
        out.extend_from_slice(&buf[..read as usize]);
        if out.len() > 1024 * 1024 {
            break; // a licence response is a few hundred bytes; never buffer unbounded input
        }
    }

    if status_ok.is_err() {
        return Err(format!("POST {host}{path} did not report a status code"));
    }
    Ok((code, String::from_utf8_lossy(&out).into_owned()))
}

/// Splits `scheme://host[:port]/path` into its parts, defaulting the port per scheme.
fn split_absolute_url(url: &str) -> Result<(bool, String, u16, String), String> {
    let (secure, rest) = if let Some(rest) = url.strip_prefix("https://") {
        (true, rest)
    } else if let Some(rest) = url.strip_prefix("http://") {
        (false, rest)
    } else {
        return Err(format!("not an http(s) URL: {url}"));
    };
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    let (host, port) = match authority.rfind(':') {
        Some(idx) => {
            let port = authority[idx + 1..]
                .parse::<u16>()
                .map_err(|_| format!("invalid port in {url}"))?;
            (authority[..idx].to_string(), port)
        }
        None => (authority.to_string(), if secure { 443 } else { 80 }),
    };
    if host.is_empty() {
        return Err(format!("missing host in {url}"));
    }
    Ok((secure, host, port, path.to_string()))
}

#[cfg(test)]
mod internal_tests {
    use super::*;

    #[test]
    fn base64_matches_known_vectors() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"user:pass"), "dXNlcjpwYXNz");
    }

    #[test]
    fn path_encoding_keeps_separators_and_encodes_specials() {
        assert_eq!(encode_path("/a b/c.txt"), "/a%20b/c.txt");
        assert_eq!(encode_path("/Photos/2021/04/"), "/Photos/2021/04/");
        assert_eq!(encode_path("/漢字 name"), "/%E6%BC%A2%E5%AD%97%20name");
    }
}
