//! Reference client-side verification.
//!
//! This is the checklist an app must implement before it trusts a blob. The
//! SuperCopy client can port this function almost verbatim. Verification never
//! uses the transport identity: the signature is the truth.
//!
//! Order matters and matches the contract:
//! 1. the envelope says `valid: true` and `schema == 1`;
//! 2. `product` is this app's product id;
//! 3. `device_uuid` and `machine_id` match this machine;
//! 4. `nonce` equals the value this app just sent (blocks replay);
//! 5. `issued_at` is not in the future beyond clock skew;
//! 6. `expires_at` is 0 or in the future;
//! 7. the signature verifies against the embedded public key.

use std::fmt;

use serde_json::Value;

use crate::sign::{verify_signature, LicenseBlob, SCHEMA};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VerifyError {
    /// The response is a refusal, or `valid` was tampered with.
    NotValid,
    UnsupportedSchema(u64),
    ProductMismatch {
        expected: String,
        got: String,
    },
    DeviceMismatch,
    MachineMismatch,
    NonceMismatch,
    IssuedInTheFuture,
    Expired,
    BadSignature(String),
    Malformed(String),
}

impl fmt::Display for VerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VerifyError::NotValid => write!(f, "response is not a valid licence blob"),
            VerifyError::UnsupportedSchema(schema) => {
                write!(f, "unsupported blob schema {}", schema)
            }
            VerifyError::ProductMismatch { expected, got } => write!(
                f,
                "licence is for product '{}' but this app is '{}'",
                got, expected
            ),
            VerifyError::DeviceMismatch => write!(f, "licence is bound to another device"),
            VerifyError::MachineMismatch => write!(f, "licence is bound to another machine"),
            VerifyError::NonceMismatch => write!(f, "response nonce does not match the request"),
            VerifyError::IssuedInTheFuture => write!(f, "licence was issued in the future"),
            VerifyError::Expired => write!(f, "licence has expired"),
            VerifyError::BadSignature(detail) => write!(f, "signature check failed: {}", detail),
            VerifyError::Malformed(detail) => write!(f, "malformed licence blob: {}", detail),
        }
    }
}

impl std::error::Error for VerifyError {}

pub struct VerifyContext<'a> {
    pub product: &'a str,
    pub device_uuid: &'a str,
    pub machine_id: &'a str,
    pub nonce: &'a str,
    pub now: i64,
    pub clock_skew_secs: i64,
}

impl<'a> VerifyContext<'a> {
    pub fn new(
        product: &'a str,
        device_uuid: &'a str,
        machine_id: &'a str,
        nonce: &'a str,
        now: i64,
    ) -> VerifyContext<'a> {
        VerifyContext {
            product,
            device_uuid,
            machine_id,
            nonce,
            now,
            clock_skew_secs: 300,
        }
    }
}

/// Verify a JSON licence envelope. On success the parsed blob may be persisted
/// (never persist a bare `is_pro` boolean: persist this signed blob).
pub fn verify_blob_json(
    ctx: &VerifyContext<'_>,
    public_key: &str,
    blob: &Value,
) -> Result<LicenseBlob, VerifyError> {
    if blob.get("valid").and_then(Value::as_bool) != Some(true) {
        return Err(VerifyError::NotValid);
    }
    let schema = blob
        .get("schema")
        .and_then(Value::as_u64)
        .ok_or_else(|| VerifyError::Malformed("missing schema".into()))?;
    if schema != SCHEMA as u64 {
        return Err(VerifyError::UnsupportedSchema(schema));
    }
    let product = string_field(blob, "product")?;
    if product != ctx.product {
        return Err(VerifyError::ProductMismatch {
            expected: ctx.product.to_string(),
            got: product,
        });
    }
    let device_uuid = string_field(blob, "device_uuid")?;
    if device_uuid != ctx.device_uuid {
        return Err(VerifyError::DeviceMismatch);
    }
    let machine_id = string_field(blob, "machine_id")?;
    if machine_id != ctx.machine_id {
        return Err(VerifyError::MachineMismatch);
    }
    let nonce = string_field(blob, "nonce")?;
    if nonce != ctx.nonce {
        return Err(VerifyError::NonceMismatch);
    }
    let issued_at = int_field(blob, "issued_at")?;
    if issued_at > ctx.now.saturating_add(ctx.clock_skew_secs) {
        return Err(VerifyError::IssuedInTheFuture);
    }
    let expires_at = int_field(blob, "expires_at")?;
    if expires_at != 0 && expires_at <= ctx.now {
        return Err(VerifyError::Expired);
    }
    let signature = string_field(blob, "signature")?;
    if signature.is_empty() {
        return Err(VerifyError::BadSignature("signature is empty".into()));
    }

    let parsed = LicenseBlob {
        valid: true,
        schema: schema as u32,
        product,
        license_uuid: string_field(blob, "license_uuid")?,
        device_uuid,
        machine_id,
        tier: string_field(blob, "tier")?,
        issued_at,
        expires_at,
        grace_days: blob
            .get("grace_days")
            .and_then(Value::as_u64)
            .ok_or_else(|| VerifyError::Malformed("missing grace_days".into()))?
            as u32,
        nonce,
        signature,
        algo: blob
            .get("algo")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        key_id: blob
            .get("key_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
    };

    let canonical = parsed
        .claims()
        .canonical_string()
        .map_err(|e| VerifyError::Malformed(e.to_string()))?;
    verify_signature(public_key, &canonical, &parsed.signature)
        .map_err(|e| VerifyError::BadSignature(e.to_string()))?;
    Ok(parsed)
}

fn string_field(blob: &Value, name: &str) -> Result<String, VerifyError> {
    blob.get(name)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| VerifyError::Malformed(format!("missing string field '{}'", name)))
}

fn int_field(blob: &Value, name: &str) -> Result<i64, VerifyError> {
    blob.get(name)
        .and_then(Value::as_i64)
        .ok_or_else(|| VerifyError::Malformed(format!("missing integer field '{}'", name)))
}
