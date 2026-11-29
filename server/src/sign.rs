//! Licence crypto and the canonical signed string.
//!
//! This module has no HTTP types so it can be unit-tested in isolation.
//!
//! Canonical string (field order is part of the protocol):
//!
//! ```text
//! canon_v1|<product>|<license_uuid>|<device_uuid>|<machine_id>|<tier>|<issued_at>|<expires_at>|<grace_days>|<nonce>
//! ```
//!
//! * Fields are separated by a single `|` and are never escaped. Any field that
//!   contains `|`, CR or LF is rejected, which keeps the encoding unambiguous.
//! * Integers are decimal with no padding and no sign.
//! * Algorithm: ECDSA P-256 / SHA-256 over the UTF-8 bytes of the string.
//! * `signature` in the JSON envelope is base64url (no padding) of the **DER**
//!   encoded signature (`SEQUENCE { r INTEGER, s INTEGER }`). Verification also
//!   accepts the 64-byte `r || s` form, which is what some platforms produce.

use std::fmt;

use p256::ecdsa::signature::{Signer, Verifier};
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use p256::pkcs8::{
    DecodePrivateKey, DecodePublicKey, EncodePrivateKey, EncodePublicKey, LineEnding,
};
use p256::SecretKey;
use serde::{Deserialize, Serialize};

use crate::util::{b64url_decode, b64url_encode};

pub const SCHEMA: u32 = 1;
pub const CANON_PREFIX: &str = "canon_v1";
pub const ALGORITHM: &str = "ecdsa-p256-sha256";
const MAX_FIELD_LEN: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CanonicalError {
    Empty(&'static str),
    ForbiddenChar(&'static str),
    TooLong(&'static str),
    Negative(&'static str),
}

impl fmt::Display for CanonicalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CanonicalError::Empty(field) => {
                write!(f, "field '{}' must not be empty", field)
            }
            CanonicalError::ForbiddenChar(field) => write!(
                f,
                "field '{}' contains an illegal character ('|', CR, LF or other control character)",
                field
            ),
            CanonicalError::TooLong(field) => {
                write!(
                    f,
                    "field '{}' is longer than {} bytes",
                    field, MAX_FIELD_LEN
                )
            }
            CanonicalError::Negative(field) => {
                write!(f, "field '{}' must not be negative", field)
            }
        }
    }
}

impl std::error::Error for CanonicalError {}

/// Validate one string field that is covered by (or travels with) the signature.
pub fn validate_field(name: &'static str, value: &str) -> Result<(), CanonicalError> {
    if value.is_empty() {
        return Err(CanonicalError::Empty(name));
    }
    if value.len() > MAX_FIELD_LEN {
        return Err(CanonicalError::TooLong(name));
    }
    if value.contains('|') || value.contains('\r') || value.contains('\n') {
        return Err(CanonicalError::ForbiddenChar(name));
    }
    if value.chars().any(|c| c.is_control()) {
        return Err(CanonicalError::ForbiddenChar(name));
    }
    Ok(())
}

/// The fields covered by the signature. Deliberately not the JSON envelope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LicenseClaims {
    pub product: String,
    pub license_uuid: String,
    pub device_uuid: String,
    pub machine_id: String,
    pub tier: String,
    pub issued_at: i64,
    pub expires_at: i64,
    pub grace_days: u32,
    pub nonce: String,
}

impl LicenseClaims {
    /// Build the exact byte sequence that is signed.
    pub fn canonical_string(&self) -> Result<String, CanonicalError> {
        validate_field("product", &self.product)?;
        validate_field("license_uuid", &self.license_uuid)?;
        validate_field("device_uuid", &self.device_uuid)?;
        validate_field("machine_id", &self.machine_id)?;
        validate_field("tier", &self.tier)?;
        validate_field("nonce", &self.nonce)?;
        if self.issued_at < 0 {
            return Err(CanonicalError::Negative("issued_at"));
        }
        if self.expires_at < 0 {
            return Err(CanonicalError::Negative("expires_at"));
        }
        Ok(format!(
            "{}|{}|{}|{}|{}|{}|{}|{}|{}|{}",
            CANON_PREFIX,
            self.product,
            self.license_uuid,
            self.device_uuid,
            self.machine_id,
            self.tier,
            self.issued_at,
            self.expires_at,
            self.grace_days,
            self.nonce
        ))
    }

    /// Reconstruct claims from the JSON envelope fields (client + server tests).
    pub fn from_blob(blob: &LicenseBlob) -> LicenseClaims {
        LicenseClaims {
            product: blob.product.clone(),
            license_uuid: blob.license_uuid.clone(),
            device_uuid: blob.device_uuid.clone(),
            machine_id: blob.machine_id.clone(),
            tier: blob.tier.clone(),
            issued_at: blob.issued_at,
            expires_at: blob.expires_at,
            grace_days: blob.grace_days,
            nonce: blob.nonce.clone(),
        }
    }
}

/// The signed JSON envelope returned by `/v1/activate` and `/v1/refresh`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct LicenseBlob {
    pub valid: bool,
    pub schema: u32,
    pub product: String,
    pub license_uuid: String,
    pub device_uuid: String,
    pub machine_id: String,
    pub tier: String,
    pub issued_at: i64,
    pub expires_at: i64,
    pub grace_days: u32,
    pub nonce: String,
    pub signature: String,
    /// Additive field (contract allows new fields): which algorithm to use.
    #[serde(default)]
    pub algo: String,
    /// Additive field: key id, so a rotating client can pick the right public
    /// key while old keys are still accepted.
    #[serde(default)]
    pub key_id: String,
}

impl LicenseBlob {
    pub fn claims(&self) -> LicenseClaims {
        LicenseClaims::from_blob(self)
    }
}

#[derive(Debug)]
pub enum SignError {
    Canonical(CanonicalError),
    Key(String),
}

impl fmt::Display for SignError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SignError::Canonical(e) => write!(f, "{}", e),
            SignError::Key(e) => write!(f, "signing key error: {}", e),
        }
    }
}

impl std::error::Error for SignError {}

impl From<CanonicalError> for SignError {
    fn from(e: CanonicalError) -> SignError {
        SignError::Canonical(e)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum VerifyError {
    BadKey(String),
    BadSignatureEncoding,
    BadSignature,
    Canonical(CanonicalError),
}

impl fmt::Display for VerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VerifyError::BadKey(e) => write!(f, "bad public key: {}", e),
            VerifyError::BadSignatureEncoding => write!(f, "signature is not valid base64url"),
            VerifyError::BadSignature => write!(f, "signature does not verify"),
            VerifyError::Canonical(e) => write!(f, "{}", e),
        }
    }
}

impl std::error::Error for VerifyError {}

impl From<CanonicalError> for VerifyError {
    fn from(error: CanonicalError) -> VerifyError {
        VerifyError::Canonical(error)
    }
}

/// A freshly generated P-256 key pair, with both public encodings the server
/// hands out. The private key is returned as PKCS#8 PEM and written to disk by
/// the key store, never logged.
pub struct GeneratedKey {
    pub key_id: String,
    pub secret_pem: String,
    pub public_pem: String,
    pub public_key_b64: String,
}

/// Key id = first 16 hex chars of sha256(DER SPKI). Stable, non-secret.
pub fn key_id_for(public_key_b64: &str) -> String {
    let der = b64url_decode(public_key_b64).unwrap_or_default();
    crate::util::sha256_hex(&der)[..16].to_string()
}

pub fn generate_key() -> Result<GeneratedKey, SignError> {
    let secret = SecretKey::random(&mut rand::rngs::OsRng);
    let public = secret.public_key();
    let der = public
        .to_public_key_der()
        .map_err(|e| SignError::Key(e.to_string()))?;
    let public_key_b64 = b64url_encode(der.as_bytes());
    let public_pem = public
        .to_public_key_pem(LineEnding::LF)
        .map_err(|e| SignError::Key(e.to_string()))?;
    let secret_pem = secret
        .to_pkcs8_pem(LineEnding::LF)
        .map_err(|e| SignError::Key(e.to_string()))?
        .to_string();
    let key_id = key_id_for(&public_key_b64);
    Ok(GeneratedKey {
        key_id,
        secret_pem,
        public_pem,
        public_key_b64,
    })
}

pub fn parse_signing_key(pem: &str) -> Result<SigningKey, SignError> {
    let secret = SecretKey::from_pkcs8_pem(pem).map_err(|e| SignError::Key(e.to_string()))?;
    Ok(SigningKey::from(&secret))
}

pub fn public_key_from_pem(pem: &str) -> Result<String, SignError> {
    let public =
        p256::PublicKey::from_public_key_pem(pem).map_err(|e| SignError::Key(e.to_string()))?;
    let der = public
        .to_public_key_der()
        .map_err(|e| SignError::Key(e.to_string()))?;
    Ok(b64url_encode(der.as_bytes()))
}

/// Sign the canonical string and return the full JSON envelope.
pub fn sign_claims(
    claims: &LicenseClaims,
    signing: &SigningKey,
    key_id: &str,
) -> Result<LicenseBlob, SignError> {
    let canonical = claims.canonical_string()?;
    let signature: Signature = signing.sign(canonical.as_bytes());
    let der = der_encode_signature(&signature.to_vec());
    Ok(LicenseBlob {
        valid: true,
        schema: SCHEMA,
        product: claims.product.clone(),
        license_uuid: claims.license_uuid.clone(),
        device_uuid: claims.device_uuid.clone(),
        machine_id: claims.machine_id.clone(),
        tier: claims.tier.clone(),
        issued_at: claims.issued_at,
        expires_at: claims.expires_at,
        grace_days: claims.grace_days,
        nonce: claims.nonce.clone(),
        signature: b64url_encode(&der),
        algo: ALGORITHM.to_string(),
        key_id: key_id.to_string(),
    })
}

/// Parse a public key given either as a PEM document or as base64url DER SPKI.
pub fn parse_verifying_key(text: &str) -> Result<VerifyingKey, VerifyError> {
    let trimmed = text.trim();
    if trimmed.contains("BEGIN PUBLIC KEY") {
        let key = p256::PublicKey::from_public_key_pem(trimmed)
            .map_err(|e| VerifyError::BadKey(e.to_string()))?;
        return Ok(VerifyingKey::from(&key));
    }
    let der = b64url_decode(trimmed).ok_or_else(|| VerifyError::BadKey("not base64url".into()))?;
    let key = p256::PublicKey::from_public_key_der(&der)
        .map_err(|e| VerifyError::BadKey(e.to_string()))?;
    Ok(VerifyingKey::from(&key))
}

/// Verify a base64url signature over `canonical`. Accepts DER (what this server
/// emits) and the fixed 64-byte `r || s` encoding (what some clients emit).
pub fn verify_signature(
    public_key: &str,
    canonical: &str,
    signature_b64: &str,
) -> Result<(), VerifyError> {
    let signature_bytes = b64url_decode(signature_b64).ok_or(VerifyError::BadSignatureEncoding)?;
    let raw = if signature_bytes.len() == 64 {
        signature_bytes
    } else {
        der_decode_signature(&signature_bytes).ok_or(VerifyError::BadSignatureEncoding)?
    };
    let signature = Signature::from_slice(&raw).map_err(|_| VerifyError::BadSignature)?;
    let verifying_key = parse_verifying_key(public_key)?;
    verifying_key
        .verify(canonical.as_bytes(), &signature)
        .map_err(|_| VerifyError::BadSignature)
}

/// Convenience: verify a complete JSON envelope against `public_key`.
pub fn verify_blob(public_key: &str, blob: &LicenseBlob) -> Result<(), VerifyError> {
    let canonical = blob.claims().canonical_string()?;
    verify_signature(public_key, &canonical, &blob.signature)
}

fn der_integer(bytes: &[u8]) -> Vec<u8> {
    let mut start = 0;
    while start + 1 < bytes.len() && bytes[start] == 0 {
        start += 1;
    }
    let mut value = bytes[start..].to_vec();
    if !value.is_empty() && value[0] & 0x80 != 0 {
        value.insert(0, 0);
    }
    value
}

/// Minimal DER encoder for `SEQUENCE { r INTEGER, s INTEGER }`. P-256
/// signatures are at most 72 bytes, so short-form lengths always suffice.
pub fn der_encode_signature(raw: &[u8]) -> Vec<u8> {
    assert_eq!(raw.len(), 64, "P-256 signature must be 64 bytes");
    let r = der_integer(&raw[..32]);
    let s = der_integer(&raw[32..]);
    let mut body = Vec::with_capacity(6 + r.len() + s.len());
    body.push(0x02);
    body.push(r.len() as u8);
    body.extend_from_slice(&r);
    body.push(0x02);
    body.push(s.len() as u8);
    body.extend_from_slice(&s);
    let mut out = Vec::with_capacity(body.len() + 2);
    out.push(0x30);
    out.push(body.len() as u8);
    out.extend_from_slice(&body);
    out
}

/// Inverse of [`der_encode_signature`], returning `r || s` padded to 32+32.
pub fn der_decode_signature(der: &[u8]) -> Option<Vec<u8>> {
    if der.len() < 8 || der[0] != 0x30 {
        return None;
    }
    let content_len = der[1] as usize;
    if content_len + 2 != der.len() {
        return None;
    }
    let mut pos = 2usize;
    let mut raw = Vec::with_capacity(64);
    for _ in 0..2 {
        if *der.get(pos)? != 0x02 {
            return None;
        }
        let len = *der.get(pos + 1)? as usize;
        pos += 2;
        let value = der.get(pos..pos + len)?;
        pos += len;
        let mut v = value.to_vec();
        while v.len() > 32 && v.first() == Some(&0) {
            v.remove(0);
        }
        if v.is_empty() || v.len() > 32 {
            return None;
        }
        while v.len() < 32 {
            v.insert(0, 0);
        }
        raw.extend_from_slice(&v);
    }
    Some(raw)
}

/// Hex fingerprint of the DER SPKI public key, for operator bookkeeping.
pub fn public_key_fingerprint(public_key_b64: &str) -> String {
    match b64url_decode(public_key_b64) {
        Some(der) => crate::util::sha256_hex(&der),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claims() -> LicenseClaims {
        LicenseClaims {
            product: "supercopy".into(),
            license_uuid: "8a1c5e7e-3d2f-4c5b-9a51-0f1d2c3b4a59".into(),
            device_uuid: "3f92c1d4-5a6b-47c8-9d0e-1f2a3b4c5d6e".into(),
            machine_id: "A1B2-C3D4-E5F6".into(),
            tier: "pro".into(),
            issued_at: 1_762_750_000,
            expires_at: 0,
            grace_days: 14,
            nonce: "bm9uY2UtMTYtYnl0ZXM".into(),
        }
    }

    #[test]
    fn canonical_string_is_exact() {
        assert_eq!(
            claims().canonical_string().unwrap(),
            "canon_v1|supercopy|8a1c5e7e-3d2f-4c5b-9a51-0f1d2c3b4a59|3f92c1d4-5a6b-47c8-9d0e-1f2a3b4c5d6e|A1B2-C3D4-E5F6|pro|1762750000|0|14|bm9uY2UtMTYtYnl0ZXM"
        );
    }

    #[test]
    fn canonical_rejects_pipe_and_newlines() {
        for bad in ["pro|max", "pro\nmax", "pro\rmax"] {
            let mut c = claims();
            c.tier = bad.into();
            assert!(matches!(
                c.canonical_string(),
                Err(CanonicalError::ForbiddenChar("tier"))
            ));
        }
        let mut c = claims();
        c.device_uuid = String::new();
        assert!(matches!(
            c.canonical_string(),
            Err(CanonicalError::Empty("device_uuid"))
        ));
    }

    #[test]
    fn sign_then_verify_roundtrip() {
        let key = generate_key().unwrap();
        let signing = parse_signing_key(&key.secret_pem).unwrap();
        let blob = sign_claims(&claims(), &signing, &key.key_id).unwrap();
        assert!(blob.valid);
        assert_eq!(blob.schema, SCHEMA);
        assert_eq!(blob.algo, ALGORITHM);
        verify_blob(&key.public_pem, &blob).unwrap();
        verify_blob(&key.public_key_b64, &blob).unwrap();
    }

    #[test]
    fn tampering_breaks_the_signature() {
        let key = generate_key().unwrap();
        let signing = parse_signing_key(&key.secret_pem).unwrap();
        let blob = sign_claims(&claims(), &signing, &key.key_id).unwrap();

        let mut tampered = blob.clone();
        tampered.expires_at = 4_102_444_800;
        assert_eq!(
            verify_blob(&key.public_pem, &tampered),
            Err(VerifyError::BadSignature)
        );

        let mut tampered = blob.clone();
        tampered.machine_id = "FFFF-FFFF-FFFF".into();
        assert_eq!(
            verify_blob(&key.public_pem, &tampered),
            Err(VerifyError::BadSignature)
        );

        let mut tampered = blob.clone();
        tampered.tier = "ultimate".into();
        assert_eq!(
            verify_blob(&key.public_pem, &tampered),
            Err(VerifyError::BadSignature)
        );

        // The `valid` flag is outside the canonical string; flipping it in the
        // envelope is caught by the client-side envelope check, not crypto.
        let mut tampered = blob.clone();
        tampered.valid = false;
        assert!(verify_blob(&key.public_pem, &tampered).is_ok());

        // A blob signed by a different product key cannot be verified with ours.
        let other = generate_key().unwrap();
        assert_eq!(
            verify_blob(&other.public_pem, &blob),
            Err(VerifyError::BadSignature)
        );
    }

    #[test]
    fn der_and_raw_encodings_interoperate() {
        let key = generate_key().unwrap();
        let signing = parse_signing_key(&key.secret_pem).unwrap();
        let canonical = claims().canonical_string().unwrap();
        let signature: Signature = signing.sign(canonical.as_bytes());
        let raw = signature.to_vec();
        let der = der_encode_signature(&raw);
        assert_eq!(der_decode_signature(&der).unwrap(), raw);
        verify_signature(&key.public_pem, &canonical, &b64url_encode(&raw)).unwrap();
        verify_signature(&key.public_pem, &canonical, &b64url_encode(&der)).unwrap();
        // Signature over one canonical string must not verify for another.
        assert_eq!(
            verify_signature(&key.public_pem, "canon_v1|other", &b64url_encode(&der)),
            Err(VerifyError::BadSignature)
        );
    }

    #[test]
    fn public_encodings_agree() {
        let key = generate_key().unwrap();
        assert_eq!(
            public_key_from_pem(&key.public_pem).unwrap(),
            key.public_key_b64
        );
        let pem_fp = key.public_key_b64.clone();
        assert_eq!(public_key_fingerprint(&pem_fp).len(), 64);
        assert_eq!(key.key_id.len(), 16);
    }
}
