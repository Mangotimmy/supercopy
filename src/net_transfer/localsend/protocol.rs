//! LocalSend Protocol v2 JSON types, HTTP/1.1 wire helpers, and multicast payload codec.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::Ipv4Addr;

pub const LOCALSEND_MULTICAST_ADDR: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 167);
pub const LOCALSEND_DEFAULT_PORT: u16 = 53317;
pub const LOCALSEND_VERSION: &str = "2.0";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalSendPeer {
    pub alias: String,
    pub version: String,
    pub device_model: String,
    pub device_type: String,
    pub fingerprint: String,
    pub ip: Ipv4Addr,
    pub port: u16,
    pub protocol: String, // "https" or "http"
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalSendFileInfo {
    pub id: String,
    pub file_name: String,
    pub size: u64,
    pub file_type: String,
}

#[derive(Debug, Clone)]
pub struct LocalSendDeviceInfo {
    pub alias: String,
    pub device_model: String,
    pub device_type: String,
    pub fingerprint: String,
    pub port: u16,
    pub protocol: String,
}

pub fn escape_json(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

pub fn encode_info_json(info: &LocalSendDeviceInfo, include_announce: Option<bool>) -> String {
    let mut s = format!(
        "{{\"alias\":\"{}\",\"version\":\"{}\",\"deviceModel\":\"{}\",\"deviceType\":\"{}\",\"fingerprint\":\"{}\",\"port\":{},\"protocol\":\"{}\",\"download\":false",
        escape_json(&info.alias),
        LOCALSEND_VERSION,
        escape_json(&info.device_model),
        escape_json(&info.device_type),
        escape_json(&info.fingerprint),
        info.port,
        escape_json(&info.protocol),
    );
    if let Some(ann) = include_announce {
        s.push_str(&format!(",\"announce\":{}", if ann { "true" } else { "false" }));
    }
    s.push('}');
    s
}

/// Minimal tolerant JSON value for LocalSend v2 payloads (zero serde dependency).
#[derive(Debug, Clone, PartialEq)]
pub enum JsonVal {
    Null,
    Bool(bool),
    Num(i64),
    Str(String),
    Obj(HashMap<String, JsonVal>),
    Arr(Vec<JsonVal>),
}

impl JsonVal {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            JsonVal::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }
    pub fn as_u64(&self) -> Option<u64> {
        match self {
            JsonVal::Num(n) if *n >= 0 => Some(*n as u64),
            _ => None,
        }
    }
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            JsonVal::Bool(b) => Some(*b),
            _ => None,
        }
    }
    pub fn as_obj(&self) -> Option<&HashMap<String, JsonVal>> {
        match self {
            JsonVal::Obj(m) => Some(m),
            _ => None,
        }
    }
    pub fn as_arr(&self) -> Option<&[JsonVal]> {
        match self {
            JsonVal::Arr(v) => Some(v.as_slice()),
            _ => None,
        }
    }
    pub fn get(&self, key: &str) -> Option<&JsonVal> {
        self.as_obj()?.get(key)
    }
}

pub fn parse_json(input: &str) -> Result<JsonVal, String> {
    let bytes = input.as_bytes();
    let mut pos = 0usize;
    let val = parse_value(bytes, &mut pos)?;
    Ok(val)
}

fn skip_ws(b: &[u8], pos: &mut usize) {
    while *pos < b.len() && matches!(b[*pos], b' ' | b'\t' | b'\r' | b'\n') {
        *pos += 1;
    }
}

fn parse_value(b: &[u8], pos: &mut usize) -> Result<JsonVal, String> {
    skip_ws(b, pos);
    if *pos >= b.len() {
        return Err("unexpected EOF in JSON".to_owned());
    }
    match b[*pos] {
        b'{' => parse_object(b, pos),
        b'[' => parse_array(b, pos),
        b'"' => Ok(JsonVal::Str(parse_string(b, pos)?)),
        b't' => {
            if b[*pos..].starts_with(b"true") {
                *pos += 4;
                Ok(JsonVal::Bool(true))
            } else {
                Err("invalid token".to_owned())
            }
        }
        b'f' => {
            if b[*pos..].starts_with(b"false") {
                *pos += 5;
                Ok(JsonVal::Bool(false))
            } else {
                Err("invalid token".to_owned())
            }
        }
        b'n' => {
            if b[*pos..].starts_with(b"null") {
                *pos += 4;
                Ok(JsonVal::Null)
            } else {
                Err("invalid token".to_owned())
            }
        }
        b'-' | b'0'..=b'9' => parse_number(b, pos),
        c => Err(format!("unexpected JSON byte 0x{c:02X}")),
    }
}

fn parse_string(b: &[u8], pos: &mut usize) -> Result<String, String> {
    if b.get(*pos) != Some(&b'"') {
        return Err("expected '\"'".to_owned());
    }
    *pos += 1;
    let mut out = String::new();
    while *pos < b.len() {
        let ch = b[*pos];
        *pos += 1;
        if ch == b'"' {
            return Ok(out);
        }
        if ch == b'\\' {
            if *pos >= b.len() {
                return Err("truncated JSON escape".to_owned());
            }
            let esc = b[*pos];
            *pos += 1;
            match esc {
                b'"' => out.push('"'),
                b'\\' => out.push('\\'),
                b'/' => out.push('/'),
                b'n' => out.push('\n'),
                b'r' => out.push('\r'),
                b't' => out.push('\t'),
                b'b' => out.push('\u{0008}'),
                b'f' => out.push('\u{000C}'),
                b'u' => {
                    if *pos + 4 > b.len() {
                        return Err("truncated \\u escape".to_owned());
                    }
                    let hex = std::str::from_utf8(&b[*pos..*pos + 4]).map_err(|_| "bad utf8")?;
                    let code = u16::from_str_radix(hex, 16).map_err(|_| "bad \\u hex")?;
                    *pos += 4;
                    if let Some(c) = char::from_u32(code as u32) {
                        out.push(c);
                    }
                }
                other => out.push(other as char),
            }
        } else {
            let start = *pos - 1;
            let s = std::str::from_utf8(&b[start..]).map_err(|_| "invalid UTF-8 in JSON string")?;
            let c = s.chars().next().ok_or("empty char")?;
            out.push(c);
            *pos = start + c.len_utf8();
        }
    }
    Err("unterminated JSON string".to_owned())
}

fn parse_number(b: &[u8], pos: &mut usize) -> Result<JsonVal, String> {
    let start = *pos;
    if b[*pos] == b'-' {
        *pos += 1;
    }
    while *pos < b.len() && b[*pos].is_ascii_digit() {
        *pos += 1;
    }
    let int_end = *pos;
    if *pos < b.len() && b[*pos] == b'.' {
        *pos += 1;
        while *pos < b.len() && b[*pos].is_ascii_digit() {
            *pos += 1;
        }
    }
    if *pos < b.len() && matches!(b[*pos], b'e' | b'E') {
        *pos += 1;
        if *pos < b.len() && matches!(b[*pos], b'+' | b'-') {
            *pos += 1;
        }
        while *pos < b.len() && b[*pos].is_ascii_digit() {
            *pos += 1;
        }
    }
    let slice = std::str::from_utf8(&b[start..int_end]).map_err(|_| "bad number")?;
    let n = slice.parse::<i64>().unwrap_or(0);
    Ok(JsonVal::Num(n))
}

fn parse_object(b: &[u8], pos: &mut usize) -> Result<JsonVal, String> {
    *pos += 1; // '{'
    let mut map = HashMap::new();
    skip_ws(b, pos);
    if b.get(*pos) == Some(&b'}') {
        *pos += 1;
        return Ok(JsonVal::Obj(map));
    }
    loop {
        skip_ws(b, pos);
        let key = parse_string(b, pos)?;
        skip_ws(b, pos);
        if b.get(*pos) != Some(&b':') {
            return Err("expected ':' in JSON object".to_owned());
        }
        *pos += 1;
        let val = parse_value(b, pos)?;
        map.insert(key, val);
        skip_ws(b, pos);
        match b.get(*pos) {
            Some(&b',') => {
                *pos += 1;
            }
            Some(&b'}') => {
                *pos += 1;
                return Ok(JsonVal::Obj(map));
            }
            _ => return Err("expected ',' or '}' in JSON object".to_owned()),
        }
    }
}

fn parse_array(b: &[u8], pos: &mut usize) -> Result<JsonVal, String> {
    *pos += 1; // '['
    let mut arr = Vec::new();
    skip_ws(b, pos);
    if b.get(*pos) == Some(&b']') {
        *pos += 1;
        return Ok(JsonVal::Arr(arr));
    }
    loop {
        let val = parse_value(b, pos)?;
        arr.push(val);
        skip_ws(b, pos);
        match b.get(*pos) {
            Some(&b',') => *pos += 1,
            Some(&b']') => {
                *pos += 1;
                return Ok(JsonVal::Arr(arr));
            }
            _ => return Err("expected ',' or ']' in JSON array".to_owned()),
        }
    }
}

pub fn parse_peer_from_json(val: &JsonVal, ip: Ipv4Addr) -> Option<LocalSendPeer> {
    let alias = val.get("alias")?.as_str()?.trim().to_owned();
    let fingerprint = val.get("fingerprint")?.as_str()?.trim().to_owned();
    if alias.is_empty() || fingerprint.is_empty() {
        return None;
    }
    let version = val
        .get("version")
        .and_then(JsonVal::as_str)
        .unwrap_or("2.0")
        .to_owned();
    let device_model = val
        .get("deviceModel")
        .and_then(JsonVal::as_str)
        .unwrap_or("")
        .to_owned();
    let device_type = val
        .get("deviceType")
        .and_then(JsonVal::as_str)
        .unwrap_or("mobile")
        .to_owned();
    let port = val
        .get("port")
        .and_then(JsonVal::as_u64)
        .unwrap_or(LOCALSEND_DEFAULT_PORT as u64) as u16;
    let protocol = val
        .get("protocol")
        .and_then(JsonVal::as_str)
        .unwrap_or("https")
        .to_ascii_lowercase();
    Some(LocalSendPeer {
        alias,
        version,
        device_model,
        device_type,
        fingerprint,
        ip,
        port,
        protocol,
    })
}

/// Parses a URL query string into decoded key-value pairs.
pub fn parse_query_params(query: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        map.insert(percent_decode(k), percent_decode(v));
    }
    map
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

pub fn percent_encode(s: &str) -> String {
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

pub struct HttpRequestHead {
    pub method: String,
    pub path: String,
    pub query: HashMap<String, String>,
    pub headers: HashMap<String, String>,
    pub content_length: Option<u64>,
    pub chunked: bool,
}

/// Reads an HTTP/1.1 request line + headers from a buffered stream.
pub fn read_http_request_head<R: Read>(reader: &mut BufReader<R>) -> Result<HttpRequestHead, String> {
    let mut line = String::new();
    let n = reader
        .read_line(&mut line)
        .map_err(|e| format!("HTTP read request line failed: {e}"))?;
    if n == 0 {
        return Err("HTTP EOF".to_owned());
    }
    let parts: Vec<&str> = line.trim().split_whitespace().collect();
    if parts.len() < 2 {
        return Err(format!("Malformed HTTP request line: '{}'", line.trim()));
    }
    let method = parts[0].to_ascii_uppercase();
    let target = parts[1];
    let (path_str, query_str) = target.split_once('?').unwrap_or((target, ""));
    let path = path_str.to_owned();
    let query = parse_query_params(query_str);

    let mut headers = HashMap::new();
    loop {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .map_err(|e| format!("HTTP read header failed: {e}"))?;
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
        if headers.len() > 128 {
            return Err("Too many HTTP headers".to_owned());
        }
    }
    let content_length = headers
        .get("content-length")
        .and_then(|v| v.parse::<u64>().ok());
    let chunked = headers
        .get("transfer-encoding")
        .map(|v| v.to_ascii_lowercase().contains("chunked"))
        .unwrap_or(false);
    Ok(HttpRequestHead {
        method,
        path,
        query,
        headers,
        content_length,
        chunked,
    })
}

/// Reads a bounded HTTP body (for JSON endpoints, <= `max_bytes`).
pub fn read_http_body_vec<R: Read>(
    reader: &mut BufReader<R>,
    head: &HttpRequestHead,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    stream_http_body(reader, head, Some(max_bytes as u64), |chunk| {
        out.extend_from_slice(chunk);
        Ok(())
    })?;
    Ok(out)
}

/// Streams an HTTP/1.1 body (`Content-Length` or `Transfer-Encoding: chunked`) into `sink`.
pub fn stream_http_body<R: Read, F>(
    reader: &mut BufReader<R>,
    head: &HttpRequestHead,
    max_bytes: Option<u64>,
    mut sink: F,
) -> Result<u64, String>
where
    F: FnMut(&[u8]) -> Result<(), String>,
{
    let mut total: u64 = 0;
    let mut buf = [0u8; 64 * 1024];
    if head.chunked {
        loop {
            let mut size_line = String::new();
            let n = reader
                .read_line(&mut size_line)
                .map_err(|e| format!("Chunked read size failed: {e}"))?;
            if n == 0 {
                return Err("Unexpected EOF in chunked body".to_owned());
            }
            let size_hex = size_line.trim().split(';').next().unwrap_or("").trim();
            let mut rem = usize::from_str_radix(size_hex, 16)
                .map_err(|_| format!("Invalid chunk size '{size_hex}'"))?;
            if rem == 0 {
                // Consume trailing CRLF
                let mut trailer = String::new();
                let _ = reader.read_line(&mut trailer);
                break;
            }
            while rem > 0 {
                let want = rem.min(buf.len());
                let got = reader
                    .read(&mut buf[..want])
                    .map_err(|e| format!("Chunked body read failed: {e}"))?;
                if got == 0 {
                    return Err("Truncated chunked body".to_owned());
                }
                total = total.saturating_add(got as u64);
                if let Some(cap) = max_bytes {
                    if total > cap {
                        return Err("HTTP body exceeds limit".to_owned());
                    }
                }
                sink(&buf[..got])?;
                rem -= got;
            }
            // Consume CRLF after chunk
            let mut crlf = [0u8; 2];
            let _ = reader.read_exact(&mut crlf);
        }
    } else if let Some(mut rem) = head.content_length {
        if let Some(cap) = max_bytes {
            if rem > cap {
                return Err("HTTP Content-Length exceeds limit".to_owned());
            }
        }
        while rem > 0 {
            let want = (rem as usize).min(buf.len());
            let got = reader
                .read(&mut buf[..want])
                .map_err(|e| format!("HTTP body read failed: {e}"))?;
            if got == 0 {
                return Err("Truncated HTTP body".to_owned());
            }
            total = total.saturating_add(got as u64);
            sink(&buf[..got])?;
            rem -= got as u64;
        }
    }
    Ok(total)
}

pub fn write_http_json_response<W: Write>(
    stream: &mut W,
    status: u16,
    reason: &str,
    json_body: &str,
) -> Result<(), String> {
    let resp = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        json_body.len(),
        json_body
    );
    stream
        .write_all(resp.as_bytes())
        .and_then(|()| stream.flush())
        .map_err(|e| format!("HTTP write response failed: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn localsend_json_info_and_query_roundtrip() {
        let info = LocalSendDeviceInfo {
            alias: "My \"Win\" PC".to_owned(),
            device_model: "Windows (SuperCopy)".to_owned(),
            device_type: "desktop".to_owned(),
            fingerprint: "ABCDEF0123456789".to_owned(),
            port: 53317,
            protocol: "https".to_owned(),
        };
        let json = encode_info_json(&info, Some(true));
        let parsed = parse_json(&json).unwrap();
        let peer = parse_peer_from_json(&parsed, Ipv4Addr::new(192, 168, 1, 50)).unwrap();
        assert_eq!(peer.alias, "My \"Win\" PC");
        assert_eq!(peer.port, 53317);
        assert_eq!(peer.protocol, "https");
        assert_eq!(parsed.get("announce").and_then(JsonVal::as_bool), Some(true));

        let q = parse_query_params("sessionId=abc-1&fileId=f%201&token=xyz%2B9");
        assert_eq!(q.get("sessionId").map(String::as_str), Some("abc-1"));
        assert_eq!(q.get("fileId").map(String::as_str), Some("f 1"));
        assert_eq!(q.get("token").map(String::as_str), Some("xyz+9"));
    }
}
