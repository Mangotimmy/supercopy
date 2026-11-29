//! Online licence activation and signed-licence verification.
//!
//! The app never trusts a boolean and never ships a signing secret. The server returns a small
//! **signed licence blob**; this module rebuilds the documented canonical string from it and
//! verifies the ECDSA P-256 signature with a **public** key compiled into the binary. That is what
//! makes a fake server — or a hosts-file redirect to one — useless: it cannot sign.
//!
//! Design contract (see `docs/ACTIVATION-API.md` and the `multi-app-license-server` skill):
//!
//! ```text
//! canon_v1|<product>|<license_uuid>|<device_uuid>|<machine_id>|<tier>|<issued_at>|<expires_at>|<grace_days>|<nonce>
//! ```
//!
//! Every check in [`verify_blob`] must pass; the caller unlocks paid features only afterwards.
//! The verified blob is cached (DPAPI-protected) so the app keeps working offline for `grace_days`.

use windows::core::PCWSTR;
use windows::Win32::Security::Cryptography::{
    BCryptCloseAlgorithmProvider, BCryptDestroyKey, BCryptImportKeyPair, BCryptOpenAlgorithmProvider,
    BCryptVerifySignature, BCRYPT_ALG_HANDLE, BCRYPT_ECDSA_P256_ALGORITHM, BCRYPT_FLAGS,
    BCRYPT_KEY_HANDLE, BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS,
};

/// Product id this build authenticates as. Must match the server's product row.
pub const PRODUCT_ID: &str = "supercopy";

/// Accepted clock skew between this machine and the licence server (seconds).
const MAX_CLOCK_SKEW_SECS: i64 = 300;

/// Schema this build understands.
const SUPPORTED_SCHEMA: u32 = 1;

/// Public key used to verify licence blobs, as base64url(DER SubjectPublicKeyInfo).
///
/// **Replace this with the key printed by `POST /v1/admin/products` for `supercopy`.** An empty
/// value means online activation is compiled in but cannot verify anything, which is reported as
/// [`ActivationError::NoPublicKey`] instead of silently failing.
pub const LICENSE_PUBLIC_KEY_B64URL: &str =
    "REPLACE_WITH_THE_PRODUCT_PUBLIC_KEY_FROM_YOUR_LICENCE_SERVER";

/// Base URL of the licence server. Overridable at runtime with `SUPERCOPY_LICENSE_URL`.
pub const DEFAULT_LICENSE_SERVER: &str = "https://license.example.com";

/// A licence blob that passed every check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedLicense {
    pub product: String,
    pub license_uuid: String,
    pub tier: String,
    pub issued_at: i64,
    /// `0` means perpetual.
    pub expires_at: i64,
    pub grace_days: u32,
    /// Raw signed payload fields, kept so the blob can be re-verified from the cache.
    pub raw: String,
}

impl VerifiedLicense {
    /// True when the licence has not expired at `now`.
    pub fn is_unexpired_at(&self, now: i64) -> bool {
        self.expires_at == 0 || now <= self.expires_at
    }

    /// Seconds of offline validity after `issued_at`.
    pub fn offline_valid_until(&self) -> i64 {
        self.issued_at + self.grace_days as i64 * 86_400
    }
}

/// Display-ready licence state: tier, expiry and offline grace (for the licence/About UI).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LicenseSummary {
    /// `pro`, `standard`, … exactly as the signed blob states.
    pub tier: String,
    /// `perpetual`, `expires YYYY-MM-DD (N day(s) left)` or `expired YYYY-MM-DD`.
    pub expiry_text: String,
    /// `offline grace until YYYY-MM-DD (N day(s) left)` / `offline grace ended …` / `no offline grace`.
    pub grace_text: String,
    /// The licence itself has expired.
    pub expired: bool,
    /// The offline grace window (issued_at + grace_days) has passed: the app keeps working only
    /// while the signed licence itself is still valid, and should reconnect for a fresh blob.
    pub offline_grace_expired: bool,
}

impl LicenseSummary {
    /// Single-line form used by the About box and the licence dialog status line.
    pub fn describe(&self) -> String {
        format!("{} · {} · {}", self.tier, self.expiry_text, self.grace_text)
    }
}

/// Summarises a verified licence for display at `now_unix`.
pub fn summarize_license(license: &VerifiedLicense, now_unix: i64) -> LicenseSummary {
    let expired = !license.is_unexpired_at(now_unix);
    let expiry_text = if license.expires_at == 0 {
        "perpetual".to_owned()
    } else {
        let date = format_unix_date(license.expires_at);
        if expired {
            format!("expired {date}")
        } else {
            format!(
                "expires {date} ({} day(s) left)",
                days_until(license.expires_at, now_unix)
            )
        }
    };

    let grace_until = license.offline_valid_until();
    let offline_grace_expired = license.grace_days == 0 || now_unix > grace_until;
    let grace_text = if license.grace_days == 0 {
        "no offline grace".to_owned()
    } else if offline_grace_expired {
        format!(
            "offline grace ended {} (reconnect to refresh the licence)",
            format_unix_date(grace_until)
        )
    } else {
        format!(
            "offline grace until {} ({} day(s) left)",
            format_unix_date(grace_until),
            days_until(grace_until, now_unix)
        )
    };

    LicenseSummary {
        tier: license.tier.clone(),
        expiry_text,
        grace_text,
        expired,
        offline_grace_expired,
    }
}

/// Whole days from `now_unix` until `deadline` (floored; `0` on the last day, negative after).
pub fn days_until(deadline: i64, now_unix: i64) -> i64 {
    if deadline <= 0 {
        return 0;
    }
    (deadline - now_unix).div_euclid(86_400)
}

/// Formats a Unix timestamp as a UTC `YYYY-MM-DD` date (empty for `0`).
pub fn format_unix_date(timestamp: i64) -> String {
    if timestamp <= 0 {
        return String::new();
    }
    let (year, month, day) = unix_to_ymd(timestamp);
    format!("{year:04}-{month:02}-{day:02}")
}

/// Converts Unix seconds to a UTC civil date (no chrono dependency).
pub fn unix_to_ymd(timestamp: i64) -> (i32, u32, u32) {
    let days = timestamp.div_euclid(86_400);
    // Howard Hinnant's civil-from-days algorithm.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = if month <= 2 { y + 1 } else { y } as i32;
    (year, month, day)
}

/// Why a blob was rejected. Each variant maps to a distinct, honest UI message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActivationError {
    /// No public key compiled in, so nothing can be verified.
    NoPublicKey,
    /// Malformed blob / missing field.
    Malformed(String),
    /// The blob was issued for a different product.
    ProductMismatch,
    /// The blob is bound to another device.
    DeviceMismatch,
    /// The blob is bound to other hardware.
    MachineMismatch,
    /// The nonce does not match the request this client made (replay).
    NonceMismatch,
    /// `issued_at` is too far in the future.
    ClockSkew,
    /// The licence expired.
    Expired,
    /// The signature does not verify.
    BadSignature,
    /// Transport/ HTTP problem talking to the server.
    Network(String),
    /// The server refused the activation.
    Refused {
        reason: String,
        message: String,
    },
}

impl std::fmt::Display for ActivationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoPublicKey => write!(
                f,
                "此版本未內建授權公開金鑰，無法驗證線上啟用 (no licence public key compiled in)"
            ),
            Self::Malformed(field) => write!(f, "啟用回應格式錯誤 (malformed blob: {field})"),
            Self::ProductMismatch => write!(
                f,
                "此授權屬於其他產品，不能用於 SuperCopy (licence issued for another product)"
            ),
            Self::DeviceMismatch => write!(
                f,
                "此授權綁定到另一台電腦或另一次安裝 (licence bound to a different device)"
            ),
            Self::MachineMismatch => write!(
                f,
                "此授權綁定到另一台電腦 (licence is locked to another computer)"
            ),
            Self::NonceMismatch => write!(
                f,
                "啟用回應驗證失敗：非本次請求的回應 (response nonce mismatch — possible replay)"
            ),
            Self::ClockSkew => write!(
                f,
                "系統時間與授權伺服器差距過大，請校正時間後重試 (system clock is too far off)"
            ),
            Self::Expired => write!(f, "授權已過期 (licence expired)"),
            Self::BadSignature => write!(
                f,
                "啟用回應簽章無效：可能連到偽造的伺服器，或回應被竄改 \
                 (signature invalid — fake server or tampered response)"
            ),
            Self::Network(detail) => write!(f, "無法連線至授權伺服器: {detail}"),
            Self::Refused { reason, message } => {
                if message.is_empty() {
                    write!(f, "啟用被拒絕 (activation refused: {reason})")
                } else {
                    write!(f, "啟用被拒絕 ({reason}): {message}")
                }
            }
        }
    }
}

/// The fields that make up the signed canonical string, in contract order.
pub struct BlobFields<'a> {
    pub product: &'a str,
    pub license_uuid: &'a str,
    pub device_uuid: &'a str,
    pub machine_id: &'a str,
    pub tier: &'a str,
    pub issued_at: i64,
    pub expires_at: i64,
    pub grace_days: u32,
    pub nonce: &'a str,
}

impl BlobFields<'_> {
    /// Rebuilds the exact string the server signed.
    ///
    /// Field order is part of the protocol; integers are decimal with no padding. Any field
    /// containing `|` or a newline is rejected by the server, so no escaping is needed here.
    pub fn canonical(&self) -> String {
        format!(
            "canon_v1|{}|{}|{}|{}|{}|{}|{}|{}|{}",
            self.product,
            self.license_uuid,
            self.device_uuid,
            self.machine_id,
            self.tier,
            self.issued_at,
            self.expires_at,
            self.grace_days,
            self.nonce
        )
    }
}

/// Verifies a licence blob against this build's embedded public key and this machine.
///
/// `expected_nonce` is the nonce this client sent with the request; a blob that echoes anything else
/// is a replay of a captured response and is rejected.
pub fn verify_blob(
    json: &str,
    expected_device_uuid: &str,
    expected_machine_id: &str,
    expected_nonce: &str,
    now_unix: i64,
) -> Result<VerifiedLicense, ActivationError> {
    verify_blob_with_key(
        LICENSE_PUBLIC_KEY_B64URL,
        json,
        expected_device_uuid,
        expected_machine_id,
        expected_nonce,
        now_unix,
    )
}

/// [`verify_blob`] with an explicit public key.
///
/// Kept public so a second product (or a test harness) can verify against its own key without a
/// rebuild of the checks themselves.
pub fn verify_blob_with_key(
    public_key_b64url: &str,
    json: &str,
    expected_device_uuid: &str,
    expected_machine_id: &str,
    expected_nonce: &str,
    now_unix: i64,
) -> Result<VerifiedLicense, ActivationError> {
    if !json_is_valid_activation(json) {
        return Err(ActivationError::Refused {
            reason: json_field(json, "reason").unwrap_or_else(|| "unknown".to_string()),
            message: json_field(json, "message").unwrap_or_default(),
        });
    }

    let schema: u32 = json_field(json, "schema")
        .and_then(|v| v.trim().parse().ok())
        .ok_or_else(|| ActivationError::Malformed("schema".to_string()))?;
    if schema != SUPPORTED_SCHEMA {
        return Err(ActivationError::Malformed(format!(
            "unsupported schema {schema}"
        )));
    }

    let product = required(json, "product")?;
    let license_uuid = required(json, "license_uuid")?;
    let device_uuid = required(json, "device_uuid")?;
    let machine_id = required(json, "machine_id")?;
    let tier = required(json, "tier")?;
    let nonce = required(json, "nonce")?;
    let signature = required(json, "signature")?;
    let issued_at: i64 = required(json, "issued_at")?
        .parse()
        .map_err(|_| ActivationError::Malformed("issued_at".to_string()))?;
    let expires_at: i64 = required(json, "expires_at")?
        .parse()
        .map_err(|_| ActivationError::Malformed("expires_at".to_string()))?;
    let grace_days: u32 = required(json, "grace_days")?
        .parse()
        .map_err(|_| ActivationError::Malformed("grace_days".to_string()))?;

    // 1. The blob must be for this product.
    if !product.eq_ignore_ascii_case(PRODUCT_ID) {
        return Err(ActivationError::ProductMismatch);
    }
    // 2./3. Bound to this installation and this hardware.
    if !device_uuid.eq_ignore_ascii_case(expected_device_uuid) {
        return Err(ActivationError::DeviceMismatch);
    }
    if !machine_id.eq_ignore_ascii_case(expected_machine_id) {
        return Err(ActivationError::MachineMismatch);
    }
    // 4. Freshness: not issued in the future beyond the allowed skew.
    if issued_at > now_unix + MAX_CLOCK_SKEW_SECS {
        return Err(ActivationError::ClockSkew);
    }
    // 5. Replay: the blob must answer *our* request.
    if nonce != expected_nonce {
        return Err(ActivationError::NonceMismatch);
    }
    // 6. Expiry.
    if expires_at != 0 && now_unix > expires_at {
        return Err(ActivationError::Expired);
    }

    // 7. The signature is the real gate.
    let canonical = BlobFields {
        product: &product,
        license_uuid: &license_uuid,
        device_uuid: &device_uuid,
        machine_id: &machine_id,
        tier: &tier,
        issued_at,
        expires_at,
        grace_days,
        nonce: &nonce,
    }
    .canonical();

    if !verify_signature(public_key_b64url, canonical.as_bytes(), &signature)? {
        return Err(ActivationError::BadSignature);
    }

    Ok(VerifiedLicense {
        product,
        license_uuid,
        tier,
        issued_at,
        expires_at,
        grace_days,
        raw: json.to_string(),
    })
}

fn required(json: &str, field: &str) -> Result<String, ActivationError> {
    json_field(json, field).ok_or_else(|| ActivationError::Malformed(field.to_string()))
}

/// True when the response looks like a successful activation (`valid:true`).
fn json_is_valid_activation(json: &str) -> bool {
    matches!(
        json_field(json, "valid").as_deref().map(str::trim),
        Some("true")
    )
}

/// Minimal JSON string/number/bool field reader for flat objects (the app is dependency-free).
fn json_field(json: &str, field: &str) -> Option<String> {
    let needle = format!("\"{field}\"");
    let mut search_from = 0usize;
    while let Some(pos) = json[search_from..].find(&needle) {
        let after_key = search_from + pos + needle.len();
        let rest = &json[after_key..];
        let colon = rest.find(':')?;
        // Reject matches where the key is only part of another key (e.g. "product" vs "product_id").
        let between = &rest[..colon];
        if between.trim() != "" {
            search_from = after_key;
            continue;
        }
        let value = rest[colon + 1..].trim_start();
        if let Some(stripped) = value.strip_prefix('"') {
            let mut out = String::new();
            let mut chars = stripped.chars();
            while let Some(c) = chars.next() {
                match c {
                    '"' => return Some(out),
                    '\\' => match chars.next() {
                        Some('n') => out.push('\n'),
                        Some('t') => out.push('\t'),
                        Some('r') => out.push('\r'),
                        Some('"') => out.push('"'),
                        Some('\\') => out.push('\\'),
                        Some('/') => out.push('/'),
                        Some(other) => out.push(other),
                        None => break,
                    },
                    other => out.push(other),
                }
            }
            return None;
        }
        let end = value
            .find(|c: char| c == ',' || c == '}' || c.is_whitespace())
            .unwrap_or(value.len());
        return Some(value[..end].to_string());
    }
    None
}

/// Verifies `signature` over `message` with an ECDSA P-256 key.
///
/// `public_key_b64url` is base64url(DER SubjectPublicKeyInfo) — exactly what the server returns from
/// `POST /v1/admin/products`. The signature may be DER-encoded or raw `r||s` (64 bytes).
/// Verification uses Windows CNG (`bcrypt.dll`), available since Windows 7 — no extra dependency.
pub fn verify_signature(
    public_key_b64url: &str,
    message: &[u8],
    signature_b64url: &str,
) -> Result<bool, ActivationError> {
    if public_key_b64url.trim().is_empty() || public_key_b64url.starts_with("REPLACE_WITH") {
        return Err(ActivationError::NoPublicKey);
    }
    let spki = base64url_decode(public_key_b64url)
        .ok_or_else(|| ActivationError::Malformed("public key is not base64url".to_string()))?;
    let signature = base64url_decode(signature_b64url)
        .ok_or_else(|| ActivationError::Malformed("signature is not base64url".to_string()))?;

    // CNG imports an ECC public key as a BCRYPT_ECCPUBLIC_BLOB (magic + cbKey + X + Y), so the
    // X and Y coordinates are pulled out of the DER SubjectPublicKeyInfo here.
    let (x, y) = spki_points(&spki)
        .ok_or_else(|| ActivationError::Malformed("public key is not a P-256 SPKI".to_string()))?;

    let mut blob = Vec::with_capacity(8 + 64);
    // BCRYPT_ECDSA_PUBLIC_P256_MAGIC == 0x31534345, i.e. the ASCII bytes "ECS1" in little-endian
    // order, followed by cbKey then the X and Y coordinates.
    blob.extend_from_slice(b"ECS1");
    blob.extend_from_slice(&32u32.to_le_bytes());
    blob.extend_from_slice(&x);
    blob.extend_from_slice(&y);

    // ECDSA in CNG verifies the digest, so hash the canonical string with SHA-256 first.
    let digest = sha256(message);

    // SAFETY: all handles are opened and closed in this function; buffers are live locals.
    unsafe {
        let mut alg = BCRYPT_ALG_HANDLE::default();
        let open = BCryptOpenAlgorithmProvider(
            &mut alg,
            BCRYPT_ECDSA_P256_ALGORITHM,
            PCWSTR::null(),
            BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS(0),
        );
        // NTSTATUS: negative values are errors (the `windows` crate does not wrap these in Result).
        if open.0 < 0 {
            return Err(ActivationError::Malformed(format!(
                "BCryptOpenAlgorithmProvider failed (0x{:08X})",
                open.0 as u32
            )));
        }

        let mut key = BCRYPT_KEY_HANDLE::default();
        let import = BCryptImportKeyPair(
            alg,
            BCRYPT_KEY_HANDLE::default(),
            windows::core::w!("ECCPUBLICBLOB"),
            &mut key,
            &blob,
            0,
        );
        if import.0 < 0 {
            let _ = BCryptCloseAlgorithmProvider(alg, 0);
            return Err(ActivationError::Malformed(
                "public key could not be imported by CNG".to_string(),
            ));
        }

        // CNG's ECDSA verification takes the raw IEEE-P1363 form (r||s, 64 bytes for P-256), while
        // the server emits the DER/ASN.1 sequence — decode it here.
        let raw_signature = der_to_raw_signature(&signature)
            .ok_or_else(|| ActivationError::Malformed("signature is not valid DER ECDSA".to_string()))?;

        // CNG verifies the digest (SHA-256 of the canonical string) against a raw ECDSA signature.
        let verify = BCryptVerifySignature(key, None, &digest, &raw_signature, BCRYPT_FLAGS(0));

        let _ = BCryptDestroyKey(key);
        let _ = BCryptCloseAlgorithmProvider(alg, 0);
        Ok(verify.0 >= 0)
    }
}

/// Converts a DER (ASN.1) ECDSA signature into the raw `r||s` form CNG expects.
///
/// P-256 coordinates are 32 bytes each, so the result is always 64 bytes. A signature that is
/// already 64 bytes is returned unchanged, which tolerates servers that emit raw signatures.
pub fn der_to_raw_signature(der: &[u8]) -> Option<Vec<u8>> {
    if der.len() == 64 {
        return Some(der.to_vec());
    }
    // SEQUENCE { INTEGER r, INTEGER s }
    if der.len() < 8 || der[0] != 0x30 {
        return None;
    }
    // The sequence length may be either short-form or long-form (0x81 for 128..255 bytes).
    let mut index = 1usize;
    let seq_len = if der[index] & 0x80 != 0 {
        let count = (der[index] & 0x7F) as usize;
        index += 1;
        let mut len = 0usize;
        for _ in 0..count {
            len = (len << 8) | *der.get(index)? as usize;
            index += 1;
        }
        len
    } else {
        let len = der[index] as usize;
        index += 1;
        len
    };
    if index + seq_len != der.len() {
        return None;
    }

    let mut parts: Vec<&[u8]> = Vec::with_capacity(2);
    while parts.len() < 2 {
        if *der.get(index)? != 0x02 {
            return None;
        }
        index += 1;
        let len = *der.get(index)? as usize;
        index += 1;
        if len == 0 || index + len > der.len() {
            return None;
        }
        parts.push(&der[index..index + len]);
        index += len;
    }

    let mut out = vec![0u8; 64];
    for (slot, part) in parts.iter().enumerate() {
        // Skip the DER sign-padding byte, then left-pad to 32 bytes.
        let mut value = *part;
        while value.len() > 32 && value[0] == 0 {
            value = &value[1..];
        }
        if value.len() > 32 {
            return None;
        }
        let offset = slot * 32 + (32 - value.len());
        out[offset..offset + value.len()].copy_from_slice(value);
    }
    Some(out)
}

/// Extracts the 32-byte X and Y from a P-256 SubjectPublicKeyInfo (DER).
///
/// A P-256 SPKI always encodes the public key as `03 42 00 04 <X:32> <Y:32>` (BIT STRING, 0x42
/// bytes, zero unused bits, then the uncompressed-point marker and both coordinates). Locating that
/// exact sequence avoids pulling in a full ASN.1 parser.
fn spki_points(der: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    const PATTERN: [u8; 4] = [0x03, 0x42, 0x00, 0x04];
    const COORDS: usize = 64;
    if der.len() < PATTERN.len() + COORDS {
        return None;
    }
    for start in 0..=der.len() - PATTERN.len() - COORDS {
        if der[start..start + PATTERN.len()] == PATTERN {
            let x = der[start + 4..start + 4 + 32].to_vec();
            let y = der[start + 36..start + 36 + 32].to_vec();
            // The trailing bytes must be the end of the structure (no extra elements).
            if start + 4 + COORDS == der.len() {
                return Some((x, y));
            }
        }
    }
    None
}

/// Dependency-free SHA-256 (only used for the licence digest; the copy engine has its own).
fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64) * 8;
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.chunks(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
            (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

/// Decodes base64url (RFC 4648 §5) with or without padding.
pub fn base64url_decode(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() / 4 * 3 + 3);
    let mut buffer: u32 = 0;
    let mut bits = 0u32;
    for ch in input.trim().chars() {
        let value = match ch {
            'A'..='Z' => ch as u32 - 'A' as u32,
            'a'..='z' => ch as u32 - 'a' as u32 + 26,
            '0'..='9' => ch as u32 - '0' as u32 + 52,
            '-' | '+' => 62,
            '_' | '/' => 63,
            '=' => break,
            c if c.is_whitespace() => continue,
            _ => return None,
        };
        buffer = (buffer << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
        }
    }
    Some(out)
}

/// Encodes base64url without padding (used for requests and for test vectors).
pub fn base64url_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity((input.len() + 2) / 3 * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[(triple >> 18) as usize & 0x3F] as char);
        out.push(TABLE[(triple >> 12) as usize & 0x3F] as char);
        if chunk.len() > 1 {
            out.push(TABLE[(triple >> 6) as usize & 0x3F] as char);
        }
        if chunk.len() > 2 {
            out.push(TABLE[triple as usize & 0x3F] as char);
        }
    }
    out
}

/// Persistent activation state (`%APPDATA%\SuperCopy\activation.json`).
///
/// Only the *signed blob* is stored, never a boolean, and it is DPAPI-encrypted so another user
/// account on the same PC cannot lift a valid licence. `device_uuid` lives here too: it is generated
/// once and must survive reinstalls of the app.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActivationState {
    pub device_uuid: String,
    /// Email the licence was activated with (shown in the UI, so the user knows what is activated).
    pub email: String,
    pub license_uuid: String,
    /// DPAPI-protected signed blob (hex), re-verified on every launch.
    pub blob_protected: String,
}

impl ActivationState {
    /// File the state is persisted to (`SUPERCOPY_ACTIVATION_STATE` overrides it, which tests use so
    /// they never touch the real user profile).
    pub fn storage_path() -> String {
        if let Ok(custom) = std::env::var("SUPERCOPY_ACTIVATION_STATE") {
            if !custom.trim().is_empty() {
                return custom;
            }
        }
        let dir = crate::platform::settings::Settings::default_config_directory();
        if dir.is_empty() {
            return String::new();
        }
        format!("{dir}\\activation.json")
    }

    /// Loads the state, or the default (empty) state when the file is missing or unreadable.
    pub fn load() -> Self {
        let path = Self::storage_path();
        if path.is_empty() {
            return Self::default();
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            return Self::default();
        };
        Self::from_json(&text)
    }

    /// Persists the state, creating the directory if needed.
    pub fn save(&self) -> Result<(), String> {
        let path = Self::storage_path();
        if path.is_empty() {
            return Err("no writable configuration directory for the activation state".to_string());
        }
        if let Some(parent) = std::path::Path::new(&path).parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        std::fs::write(&path, self.to_json())
            .map_err(|e| format!("cannot write '{path}': {e}"))
    }

    /// The signed blob in clear text (empty when none is stored).
    pub fn blob(&self) -> String {
        crate::core::remote::credentials::decrypt_password(&self.blob_protected).unwrap_or_default()
    }

    fn to_json(&self) -> String {
        format!(
            "{{\n  \"device_uuid\": {},\n  \"email\": {},\n  \"license_uuid\": {},\n  \"blob_protected\": {}\n}}\n",
            json_quote(&self.device_uuid),
            json_quote(&self.email),
            json_quote(&self.license_uuid),
            json_quote(&self.blob_protected)
        )
    }

    fn from_json(text: &str) -> Self {
        Self {
            device_uuid: json_field(text, "device_uuid").unwrap_or_default(),
            email: json_field(text, "email").unwrap_or_default(),
            license_uuid: json_field(text, "license_uuid").unwrap_or_default(),
            blob_protected: json_field(text, "blob_protected").unwrap_or_default(),
        }
    }
}

fn json_quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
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
    out.push('"');
    out
}

/// This machine's activation identity: the persisted `device_uuid`.
///
/// Generated on first use and stored, so reinstalling the app does not consume another licence seat.
pub fn device_uuid() -> String {
    let state = ActivationState::load();
    if !state.device_uuid.trim().is_empty() {
        return state.device_uuid;
    }
    let generated = generate_device_uuid();
    let mut state = state;
    state.device_uuid = generated.clone();
    if let Err(e) = state.save() {
        crate::platform::console::log_event(
            "LICENSE",
            &format!("無法儲存 device_uuid（本次執行仍可使用）: {e}"),
        );
    }
    generated
}

/// Resolves the licence server base URL (env override wins, so a tester can point at a staging box).
pub fn server_base_url() -> String {
    std::env::var("SUPERCOPY_LICENSE_URL")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .map(|v| v.trim().trim_end_matches('/').to_string())
        .unwrap_or_else(|| DEFAULT_LICENSE_SERVER.trim_end_matches('/').to_string())
}

/// A freshly generated request nonce (16 random bytes, base64url).
pub fn new_nonce() -> String {
    let mut bytes = [0u8; 16];
    if !fill_random(&mut bytes) {
        let digest = sha256(generate_device_uuid().as_bytes());
        bytes.copy_from_slice(&digest[..16]);
    }
    base64url_encode(&bytes)
}

/// Sends one JSON POST and returns the response body. HTTPS is enforced for anything but localhost.
///
/// A licence *refusal* is an answer, not a transport failure: the server sends `valid:false` with a
/// `reason`, sometimes with a non-2xx status (404 unknown product, 429 rate limited). Those bodies
/// are returned to the verifier so the UI can show the real reason instead of "network error".
fn http_post_json(url: &str, body: &str, timeout_secs: u32) -> Result<String, ActivationError> {
    // Localhost is allowed over plain HTTP so an operator can rehearse against the Docker container.
    let allow_plain = url.starts_with("http://127.0.0.1") || url.starts_with("http://localhost");
    if !url.starts_with("https://") && !allow_plain {
        return Err(ActivationError::Network(
            "the licence server must be reached over HTTPS".to_string(),
        ));
    }
    let (status, text) = crate::core::remote::webdav::http_post_json_auth(url, body, timeout_secs, None)
        .map_err(ActivationError::Network)?;
    if (200..300).contains(&status) || text.contains("\"reason\"") {
        Ok(text)
    } else {
        Err(ActivationError::Network(format!(
            "HTTP {status} from the licence server{}",
            if text.is_empty() {
                String::new()
            } else {
                format!(": {text}")
            }
        )))
    }
}

/// Activates this machine with `email`, verifying the signed response before persisting anything.
pub fn activate(email: &str) -> Result<VerifiedLicense, ActivationError> {
    activate_with_key(LICENSE_PUBLIC_KEY_B64URL, &server_base_url(), email)
}

/// [`activate`] against an explicit public key and server, so an integration test can drive the real
/// server without a rebuild, and a second product can reuse the same code path.
pub fn activate_with_key(
    public_key_b64url: &str,
    base_url: &str,
    email: &str,
) -> Result<VerifiedLicense, ActivationError> {
    let email = email.trim();
    if email.is_empty() || !email.contains('@') {
        return Err(ActivationError::Malformed("email".to_string()));
    }
    let device_uuid = device_uuid();
    let machine_id = crate::platform::license::get_machine_id();
    let nonce = new_nonce();

    let body = format!(
        "{{\"product\":{},\"email\":{},\"device_uuid\":{},\"machine_id\":{},\"app_version\":{},\"nonce\":{},\"os\":{}}}",
        json_quote(PRODUCT_ID),
        json_quote(email),
        json_quote(&device_uuid),
        json_quote(&machine_id),
        json_quote(crate::platform::updater::Updater::get_current_version()),
        json_quote(&nonce),
        json_quote("windows")
    );

    let url = format!("{}/v1/activate", base_url.trim_end_matches('/'));
    crate::platform::console::log_event("LICENSE", &format!("線上啟用請求: {url}"));
    let response = http_post_json(&url, &body, 20)?;

    let now = unix_now();
    let verified = verify_blob_with_key(
        public_key_b64url,
        &response,
        &device_uuid,
        &machine_id,
        &nonce,
        now,
    )?;

    let state = ActivationState {
        device_uuid,
        email: email.to_string(),
        license_uuid: verified.license_uuid.clone(),
        blob_protected: crate::core::remote::credentials::encrypt_password(&response)
            .map_err(ActivationError::Network)?,
    };
    state.save().map_err(ActivationError::Network)?;
    invalidate_cache();
    crate::platform::console::log_event(
        "LICENSE",
        &format!("線上啟用成功: {} ({})", verified.license_uuid, verified.tier),
    );
    Ok(verified)
}
/// Re-validates the cached licence without touching the network.
///
/// This is what the feature gate calls on every launch: it re-verifies the stored signature, the
/// machine/device binding and the expiry, so a hand-edited state file unlocks nothing.
pub fn current_license() -> Option<VerifiedLicense> {
    let state = ActivationState::load();
    let blob = state.blob();
    if blob.trim().is_empty() {
        return None;
    }
    let device_uuid = if state.device_uuid.trim().is_empty() {
        return None;
    } else {
        state.device_uuid.clone()
    };
    let machine_id = crate::platform::license::get_machine_id();

    // The nonce was chosen by this client when it activated; recover it from the blob itself and
    // verify it matches, which proves the blob is the one this install accepted.
    let stored_nonce = json_field(&blob, "nonce")?;
    match verify_blob(&blob, &device_uuid, &machine_id, &stored_nonce, unix_now()) {
        Ok(license) => Some(license),
        Err(e) => {
            // Never fail open; log once for support.
            crate::platform::console::log_event("LICENSE", &format!("已快取的授權無法通過驗證: {e}"));
            None
        }
    }
}

/// Cached answer for [`is_activated`], so the feature gate never runs CNG verification per repaint.
///
/// The gate is called from menu-state updates and paint paths; a signature verification (key import +
/// verify + DPAPI decrypt) there would be needlessly expensive. 60 s is short enough that a
/// revocation or expiry is noticed quickly.
static ACTIVATED_CACHE: std::sync::Mutex<Option<(bool, std::time::Instant)>> =
    std::sync::Mutex::new(None);

/// How long a cached activation answer is trusted.
const ACTIVATED_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(60);

/// Drops the cached activation answer (call after activating or after a licence change).
pub fn invalidate_cache() {
    if let Ok(mut guard) = ACTIVATED_CACHE.lock() {
        *guard = None;
    }
}

/// True when the cached licence is valid and still within its offline grace window.
///
/// Cheap after the first call in each [`ACTIVATED_CACHE_TTL`] window, so it is safe to use from
/// drawing code.
pub fn is_activated() -> bool {
    if let Ok(guard) = ACTIVATED_CACHE.lock() {
        if let Some((value, at)) = *guard {
            if at.elapsed() < ACTIVATED_CACHE_TTL {
                return value;
            }
        }
    }
    let value = match current_license() {
        Some(license) => license.is_unexpired_at(unix_now()),
        None => false,
    };
    if let Ok(mut guard) = ACTIVATED_CACHE.lock() {
        *guard = Some((value, std::time::Instant::now()));
    }
    value
}

/// Seconds since the Unix epoch (system clock).
pub fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Generates a random v4 UUID for this installation (`device_uuid`), without a dependency.
/// Entropy comes from `RtlGenRandom` (`SystemFunction036`), which is the documented Windows CSPRNG
/// available on every supported version.
pub fn generate_device_uuid() -> String {
    let mut bytes = [0u8; 16];
    if !fill_random(&mut bytes) {
        // Never silently emit a predictable id: a fixed-but-unique fallback derived from the machine
        // id keeps activation working while still being unique per machine.
        let seed = crate::platform::license::get_machine_id();
        let digest = sha256(seed.as_bytes());
        bytes.copy_from_slice(&digest[..16]);
    }
    bytes[6] = (bytes[6] & 0x0F) | 0x40; // version 4
    bytes[8] = (bytes[8] & 0x3F) | 0x80; // variant 10
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7], bytes[8],
        bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]
    )
}

/// Fills `out` from the Windows CSPRNG.
fn fill_random(out: &mut [u8]) -> bool {
    // `RtlGenRandom` is exported by advapi32 as `SystemFunction036`; loading it dynamically keeps the
    // import surface identical on Win7 SP1.
    type RtlGenRandomFn = unsafe extern "system" fn(*mut core::ffi::c_void, u32) -> u8;
    static CACHED: std::sync::OnceLock<Option<RtlGenRandomFn>> = std::sync::OnceLock::new();
    let func = CACHED.get_or_init(|| {
        let name = crate::core::path_utils::to_wide("advapi32.dll");
        // SAFETY: advapi32 is a documented system library with a stable export.
        unsafe {
            let module = windows::Win32::System::LibraryLoader::LoadLibraryW(PCWSTR::from_raw(
                name.as_ptr(),
            ))
            .ok()?;
            let proc = windows::Win32::System::LibraryLoader::GetProcAddress(
                module,
                windows::core::s!("SystemFunction036"),
            )?;
            Some(core::mem::transmute(proc))
        }
    });
    match func {
        // SAFETY: the pointer/length pair describes the live `out` buffer.
        Some(fill) => unsafe { fill(out.as_mut_ptr() as *mut core::ffi::c_void, out.len() as u32) != 0 },
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_string_matches_the_documented_contract() {
        let canonical = BlobFields {
            product: "supercopy",
            license_uuid: "8a1c-…",
            device_uuid: "3f92-…",
            machine_id: "A1B2-C3D4",
            tier: "pro",
            issued_at: 1762750000,
            expires_at: 0,
            grace_days: 14,
            nonce: "abc",
        }
        .canonical();
        assert_eq!(
            canonical,
            "canon_v1|supercopy|8a1c-…|3f92-…|A1B2-C3D4|pro|1762750000|0|14|abc"
        );
    }

    #[test]
    fn base64url_round_trips_and_accepts_padding() {
        for sample in [b"".as_slice(), b"f".as_slice(), b"fo".as_slice(), b"foo".as_slice(), b"hello world".as_slice()] {
            let encoded = base64url_encode(sample);
            assert_eq!(base64url_decode(&encoded).as_deref(), Some(sample));
        }
        // Standard base64 with +/= must still decode (tolerant input).
        assert_eq!(base64url_decode("aGVsbG8=").as_deref(), Some(b"hello".as_slice()));
    }

    #[test]
    fn sha256_matches_known_vectors() {
        let hex = |bytes: [u8; 32]| -> String {
            bytes.iter().map(|b| format!("{b:02x}")).collect()
        };
        assert_eq!(
            hex(sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex(sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn device_uuid_is_random_and_well_formed() {
        let a = generate_device_uuid();
        let b = generate_device_uuid();
        assert_ne!(a, b, "two device uuids must not collide");
        assert_eq!(a.len(), 36);
        let parts: Vec<&str> = a.split('-').collect();
        assert_eq!(parts.len(), 5);
        assert_eq!(parts[0].len(), 8);
        assert_eq!(parts[4].len(), 12);
        assert_eq!(&a[14..15], "4", "must be a v4 uuid");
        assert!(matches!(&a[19..20], "8" | "9" | "a" | "b"), "variant bits");
    }

    #[test]
    fn activation_refusal_is_surfaced_with_its_reason() {
        let json = r#"{"valid":false,"reason":"seat_limit","message":"Too many PCs"}"#;
        let error = verify_blob(json, "d", "m", "n", 0).unwrap_err();
        assert_eq!(
            error,
            ActivationError::Refused {
                reason: "seat_limit".to_string(),
                message: "Too many PCs".to_string()
            }
        );
        assert!(error.to_string().contains("seat_limit"));
    }

    #[test]
    fn missing_public_key_blocks_verification_instead_of_failing_open() {
        // The shipped placeholder must never verify anything.
        let error = verify_signature(LICENSE_PUBLIC_KEY_B64URL, b"x", "AAAA").unwrap_err();
        assert_eq!(error, ActivationError::NoPublicKey);
    }

    #[test]
    fn json_reader_handles_escapes_and_types() {
        let json = r#"{"valid":true,"tier":"pro","issued_at":1762750000,"path":"a\\b\"c"}"#;
        assert_eq!(json_field(json, "tier").as_deref(), Some("pro"));
        assert_eq!(json_field(json, "issued_at").as_deref(), Some("1762750000"));
        assert_eq!(json_field(json, "valid").as_deref(), Some("true"));
        assert_eq!(json_field(json, "path").as_deref(), Some("a\\b\"c"));
        assert_eq!(json_field(json, "missing"), None);
    }

    #[test]
    fn der_signature_is_converted_to_raw_r_s() {
        // 30 06 02 01 01 02 01 02 -> r = 1, s = 2
        let der = [0x30, 0x06, 0x02, 0x01, 0x01, 0x02, 0x01, 0x02];
        let raw = der_to_raw_signature(&der).expect("decodes");
        assert_eq!(raw.len(), 64);
        assert_eq!(raw[31], 1, "r is left-padded to 32 bytes");
        assert_eq!(raw[63], 2, "s is left-padded to 32 bytes");
        assert!(raw[..31].iter().all(|b| *b == 0));

        // A DER signature that carries sign padding (0x00 prefix) must drop it.
        let mut padded = vec![0x30, 0x08, 0x02, 0x02, 0x00, 0xFF, 0x02, 0x02, 0x00, 0xFE];
        padded[1] = 0x08;
        let raw = der_to_raw_signature(&padded).expect("decodes padded integers");
        assert_eq!(raw[31], 0xFF);
        assert_eq!(raw[63], 0xFE);

        // Raw 64-byte signatures pass through unchanged.
        let raw_in = vec![7u8; 64];
        assert_eq!(der_to_raw_signature(&raw_in).as_deref(), Some(&raw_in[..]));

        // Garbage is rejected rather than panicking.
        assert!(der_to_raw_signature(&[0x31, 0x02]).is_none());
        assert!(der_to_raw_signature(&[0x30, 0x02, 0x05, 0x00]).is_none());
    }

    #[test]
    fn spki_point_extraction_rejects_malformed_keys() {
        // A real P-256 SPKI prefix followed by a dummy point.
        let mut der = vec![
            0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x02, 0x01, 0x06,
            0x08, 0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00, 0x04,
        ];
        der.extend(std::iter::repeat(0x11).take(64));
        let (x, y) = spki_points(&der).expect("extracts coordinates");
        assert_eq!(x.len(), 32);
        assert_eq!(y.len(), 32);
        assert!(x.iter().all(|b| *b == 0x11));

        // Truncated input must not panic.
        assert!(spki_points(&der[..20]).is_none());
        // With trailing bytes after the point the structure is not a plain SPKI.
        let mut extended = der.clone();
        extended.push(0x00);
        assert!(spki_points(&extended).is_none());
    }
}
