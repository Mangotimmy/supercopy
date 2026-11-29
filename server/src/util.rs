//! Small helpers shared by the whole server: time, hashing, random ids,
//! base64url, constant-time comparison, percent decoding.

use sha2::{Digest, Sha256};

/// Current UNIX time in seconds.
pub fn now_ts() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(_) => 0,
    }
}

/// Lowercase hex SHA-256 of arbitrary bytes.
pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

pub fn b64url_encode(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

pub fn b64url_decode(text: &str) -> Option<Vec<u8>> {
    use base64::Engine as _;
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(text.as_bytes())
        .ok()
}

/// Compare two byte strings without an early exit on the first differing byte.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Cryptographically random bytes (OS RNG).
pub fn random_bytes(len: usize) -> Vec<u8> {
    use rand::RngCore;
    let mut buf = vec![0u8; len];
    rand::rngs::OsRng.fill_bytes(&mut buf);
    buf
}

/// Random RFC-4122 version-4 UUID (lowercase, hyphenated).
pub fn random_uuid_v4() -> String {
    let mut b = random_bytes(16);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = hex::encode(b);
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

/// Lowercase and trim an email address before hashing.
pub fn normalize_email(email: &str) -> String {
    email.trim().to_lowercase()
}

/// `sha256(lower(email) + pepper)`, hex. Used for lookups and logs so the raw
/// address never appears in the log stream.
pub fn hash_email(pepper: &str, email: &str) -> String {
    let normalized = normalize_email(email);
    let mut data = Vec::with_capacity(normalized.len() + pepper.len());
    data.extend_from_slice(normalized.as_bytes());
    data.extend_from_slice(pepper.as_bytes());
    sha256_hex(&data)
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Decode `%XX` and `+` escapes in a URL query value. Returns `None` for
/// malformed escapes or non-UTF-8 output.
pub fn percent_decode(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                if i + 2 >= bytes.len() {
                    return None;
                }
                let hi = hex_val(bytes[i + 1])?;
                let lo = hex_val(bytes[i + 2])?;
                out.push((hi << 4) | lo);
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            other => {
                out.push(other);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

/// `YYYY-MM-DDTHH:MM:SSZ` from a UNIX timestamp (no chrono dependency).
pub fn format_utc(epoch: i64) -> String {
    let days = epoch.div_euclid(86_400);
    let secs = epoch.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        year,
        month,
        day,
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    )
}

/// Howard Hinnant's `civil_from_days` algorithm.
fn civil_from_days(days_since_epoch: i64) -> (i64, i64, i64) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Validate a product id: 1-64 chars of `[a-z0-9]`, `.`, `_`, `-`, starting
/// with a letter or digit. Keeps product ids safe as file-name components.
pub fn valid_product_id(id: &str) -> bool {
    if id.is_empty() || id.len() > 64 {
        return false;
    }
    let mut chars = id.chars();
    let first = chars.next().unwrap();
    if !first.is_ascii_alphanumeric() {
        return false;
    }
    id.chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
}

/// Validate a license key in its user-visible shape, returning the normalized
/// form (`SC-ABCDE-...` -> `SCABCDE...`). Keys are stored only as SHA-256 hashes
/// of the normalized form, so case and separators do not matter.
pub fn normalize_license_key(key: &str) -> Option<String> {
    let cleaned: String = key
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .collect::<String>()
        .to_uppercase();
    if cleaned.len() < 16 || cleaned.len() > 64 {
        return None;
    }
    if !cleaned.chars().all(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    Some(cleaned)
}

/// Very small email sanity check (delivery is not tested here): an address is
/// used only for lookup, so rejecting grossly malformed input is enough.
pub fn valid_email(email: &str) -> bool {
    let trimmed = email.trim();
    trimmed.len() >= 3
        && trimmed.len() <= 254
        && trimmed.contains('@')
        && !trimmed.contains(' ')
        && !trimmed.chars().any(|c| c.is_control())
}

/// Minimal HTTP/1.1 client used by the `admin` CLI so an operator never has to hand-write `curl`.
///
/// **Plain HTTP only.** The server deliberately does not speak TLS (a reverse proxy terminates it),
/// and a std-only binary has no TLS stack, so the CLI is meant to run against the loopback listener
/// on the same host. For remote administration, tunnel the port over SSH.
pub fn http_request(
    url: &str,
    method: &str,
    body: &str,
    bearer: Option<&str>,
) -> Result<String, String> {
    use std::io::{Read, Write};
    use std::net::TcpStream;

    let rest = match url.strip_prefix("http://") {
        Some(rest) => rest,
        None if url.starts_with("https://") => {
            return Err(format!(
                "'{url}' is HTTPS, but the admin CLI speaks plain HTTP only. \
                 Use the loopback URL (LICENSE_URL=http://127.0.0.1:8080) or an SSH tunnel."
            ))
        }
        None => return Err(format!("'{url}' is not an http:// URL")),
    };
    let (authority, path) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, "/"),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) => (
            host,
            port.parse::<u16>()
                .map_err(|_| format!("invalid port in '{url}'"))?,
        ),
        None => (authority, 80),
    };

    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nAccept: application/json\r\n"
    );
    if !body.is_empty() {
        request.push_str("Content-Type: application/json\r\n");
        request.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    if let Some(token) = bearer {
        request.push_str(&format!("Authorization: Bearer {token}\r\n"));
    }
    request.push_str("\r\n");
    request.push_str(body);

    let mut stream = TcpStream::connect((host, port))
        .map_err(|error| format!("cannot connect to {host}:{port}: {error}"))?;
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(20)))
        .ok();
    stream
        .write_all(request.as_bytes())
        .map_err(|error| format!("cannot send the request: {error}"))?;

    let mut raw = Vec::new();
    stream
        .read_to_end(&mut raw)
        .map_err(|error| format!("cannot read the response: {error}"))?;
    let text = String::from_utf8_lossy(&raw).into_owned();

    let header_end = text
        .find("\r\n\r\n")
        .ok_or_else(|| "the server closed the connection without a response".to_string())?;
    let headers = &text[..header_end];
    let payload = text[header_end + 4..].to_string();
    let status = headers
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u32>().ok())
        .unwrap_or(0);
    if (200..300).contains(&status) {
        Ok(payload)
    } else {
        Err(format!("HTTP {status}: {payload}"))
    }
}

/// Percent-encodes a query-string value (emails contain `@` and `+`).
pub fn percent_encode_query(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char)
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_known_utc_timestamps() {
        assert_eq!(format_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_utc(1_700_000_000), "2023-11-14T22:13:20Z");
        // leap day
        assert_eq!(format_utc(1_709_164_800), "2024-02-29T00:00:00Z");
        assert_eq!(format_utc(1_767_225_600 - 1), "2025-12-31T23:59:59Z");
    }

    #[test]
    fn uuid_shape_and_uniqueness() {
        let a = random_uuid_v4();
        let b = random_uuid_v4();
        assert_ne!(a, b);
        assert_eq!(a.len(), 36);
        assert_eq!(&a[14..15], "4");
        assert!(matches!(&a[19..20], "8" | "9" | "a" | "b"));
    }

    #[test]
    fn email_hash_is_case_insensitive_and_peppered() {
        let h1 = hash_email("pepper", "User@Example.com ");
        let h2 = hash_email("pepper", "user@example.com");
        let h3 = hash_email("other-pepper", "user@example.com");
        assert_eq!(h1, h2);
        assert_ne!(h1, h3);
        assert_eq!(h1.len(), 64);
    }

    #[test]
    fn email_sanity_check() {
        assert!(valid_email("user@example.com"));
        assert!(valid_email(" User@Example.COM "));
        assert!(!valid_email("nope"));
        assert!(!valid_email("a b@example.com"));
        assert!(!valid_email(""));
    }

    #[test]
    fn percent_decodes_query_values() {
        assert_eq!(percent_decode("a+b%20c").unwrap(), "a b c");
        assert_eq!(percent_decode("1.0.7").unwrap(), "1.0.7");
        assert!(percent_decode("bad%2").is_none());
        assert!(percent_decode("%zz").is_none());
    }

    #[test]
    fn product_ids_are_file_name_safe() {
        assert!(valid_product_id("supercopy"));
        assert!(valid_product_id("supercopy-2"));
        assert!(!valid_product_id("SuperCopy"));
        assert!(!valid_product_id("../evil"));
        assert!(!valid_product_id(""));
        assert!(!valid_product_id("a/b"));
    }

    #[test]
    fn license_keys_normalize() {
        let raw = "SC-ABCDE-FGHJK-MNPQR-STUVW";
        assert_eq!(
            normalize_license_key(raw).unwrap(),
            "SCABCDEFGHJKMNPQRSTUVW"
        );
        assert_eq!(
            normalize_license_key("sc abcde fghjk mnpqr stuvw").unwrap(),
            "SCABCDEFGHJKMNPQRSTUVW"
        );
        assert!(normalize_license_key("short").is_none());
        assert!(normalize_license_key("SC-ABCDE-FGHJK-MNPQR-STUV$").is_none());
    }

    #[test]
    fn constant_time_eq_matches_normal_equality() {
        assert!(constant_time_eq(b"token", b"token"));
        assert!(!constant_time_eq(b"token", b"toke"));
        assert!(!constant_time_eq(b"token", b"tokeN"));
    }
}
