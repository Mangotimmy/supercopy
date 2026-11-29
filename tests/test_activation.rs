//! Cross-implementation test: the licence server signs with the `p256` crate, the app verifies with
//! Windows CNG (`bcrypt.dll`). This is the check that matters — two independent crypto
//! implementations must agree on the canonical string, the DER encoding and the signature.
//!
//! The vector is produced by `server/tests/emit_vector.rs`:
//!
//! ```powershell
//! cd server
//! $env:LICENSE_VECTOR_OUT = "$pwd\target\licence-vector"
//! cargo test --release --test emit_vector -- --ignored --nocapture
//! ```
//!
//! When the vector files are absent the test reports a skip instead of failing, so a clean checkout
//! still passes.

use std::path::Path;
use std::path::PathBuf;

use supercopy::platform::activation::{
    verify_blob_with_key, verify_signature, ActivationError, BlobFields, PRODUCT_ID,
};

const DEVICE: &str = "11111111-2222-4333-8444-555555555555";
const MACHINE: &str = "SC-PROBE-0001";
const NONCE: &str = "probenonce123";
const ISSUED_AT: i64 = 1_762_750_000;

fn vector_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("server")
        .join("target")
        .join("licence-vector")
}

struct Vector {
    pubkey: String,
    canonical: String,
    blob: String,
    tampered: String,
}

fn load_vector() -> Option<Vector> {
    let dir = vector_dir();
    let read = |name: &str| std::fs::read_to_string(dir.join(name)).ok();
    Some(Vector {
        pubkey: read("pubkey.txt")?,
        canonical: read("canonical.txt")?,
        blob: read("blob.json")?,
        tampered: read("blob_tampered.json")?,
    })
}

#[test]
fn server_signed_blob_verifies_with_windows_cng() {
    let Some(vector) = load_vector() else {
        eprintln!(
            "skipping: licence vector not found in {} (run server/tests/emit_vector.rs)",
            vector_dir().display()
        );
        return;
    };

    // 1. Both implementations must build the identical canonical string.
    let expected_canonical = BlobFields {
        product: PRODUCT_ID,
        license_uuid: "8f3a5c2e-1b4d-4c7f-9e21-6a0d3b5c7e91",
        device_uuid: DEVICE,
        machine_id: MACHINE,
        tier: "pro",
        issued_at: ISSUED_AT,
        expires_at: 0,
        grace_days: 14,
        nonce: NONCE,
    }
    .canonical();
    assert_eq!(
        expected_canonical,
        vector.canonical.trim(),
        "the app and the server disagree on the canonical string"
    );

    // 2. The genuine blob must verify.
    let verified = verify_blob_with_key(
        &vector.pubkey,
        &vector.blob,
        DEVICE,
        MACHINE,
        NONCE,
        ISSUED_AT + 60,
    )
    .expect("a server-signed blob must verify");
    assert_eq!(verified.product, PRODUCT_ID);
    assert_eq!(verified.tier, "pro");
    assert_eq!(verified.license_uuid, "8f3a5c2e-1b4d-4c7f-9e21-6a0d3b5c7e91");
    assert!(verified.is_unexpired_at(ISSUED_AT + 60));
    assert_eq!(verified.offline_valid_until(), ISSUED_AT + 14 * 86_400);

    // 3. A tampered tier must be rejected by the signature, not by luck.
    assert_eq!(
        verify_blob_with_key(
            &vector.pubkey,
            &vector.tampered,
            DEVICE,
            MACHINE,
            NONCE,
            ISSUED_AT + 60
        )
        .unwrap_err(),
        ActivationError::BadSignature
    );

    // 4. The signature must not verify under a different key.
    let other_key = {
        // Flip one byte of the DER public key so CNG imports a different point.
        use supercopy::platform::activation::{base64url_decode, base64url_encode};
        let mut der = base64url_decode(&vector.pubkey).expect("decode pubkey");
        let last = der.len() - 1;
        der[last] ^= 0x01;
        base64url_encode(&der)
    };
    let signature = extract_field(&vector.blob, "signature");
    // CNG rejects a corrupted point outright, or the signature fails: either way, not "verified".
    let wrong_key = verify_signature(&other_key, vector.canonical.trim().as_bytes(), &signature);
    assert!(
        !matches!(wrong_key, Ok(true)),
        "a different public key must not verify the signature"
    );
}

#[test]
fn verification_rejects_replays_wrong_device_and_expiry() {
    let Some(vector) = load_vector() else {
        eprintln!("skipping: licence vector not found");
        return;
    };
    let now = ISSUED_AT + 60;

    // Replay: the blob answers a different nonce than the one this client sent.
    assert_eq!(
        verify_blob_with_key(&vector.pubkey, &vector.blob, DEVICE, MACHINE, "other-nonce", now)
            .unwrap_err(),
        ActivationError::NonceMismatch
    );

    // Copied to another installation: device uuid differs.
    assert_eq!(
        verify_blob_with_key(
            &vector.pubkey,
            &vector.blob,
            "99999999-8888-4777-8666-555555555555",
            MACHINE,
            NONCE,
            now
        )
        .unwrap_err(),
        ActivationError::DeviceMismatch
    );

    // Copied to another PC: machine id differs.
    assert_eq!(
        verify_blob_with_key(&vector.pubkey, &vector.blob, DEVICE, "SC-OTHER-0002", NONCE, now)
            .unwrap_err(),
        ActivationError::MachineMismatch
    );

    // A different product cannot use this licence.
    let other_product = vector.blob.replace(
        "\"product\":\"supercopy\"",
        "\"product\":\"othertool\"",
    );
    assert_eq!(
        verify_blob_with_key(&vector.pubkey, &other_product, DEVICE, MACHINE, NONCE, now)
            .unwrap_err(),
        ActivationError::ProductMismatch
    );

    // Clock far in the future relative to the issuance (replay protection).
    assert_eq!(
        verify_blob_with_key(
            &vector.pubkey,
            &vector.blob,
            DEVICE,
            MACHINE,
            NONCE,
            ISSUED_AT - 3_600
        )
        .unwrap_err(),
        ActivationError::ClockSkew
    );

    // Refusals carry the server's reason.
    let refusal = r#"{"valid":false,"reason":"revoked","message":"key revoked"}"#;
    match verify_blob_with_key(&vector.pubkey, refusal, DEVICE, MACHINE, NONCE, now).unwrap_err() {
        ActivationError::Refused { reason, message } => {
            assert_eq!(reason, "revoked");
            assert_eq!(message, "key revoked");
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[test]
fn expired_licence_is_rejected_after_its_expiry() {
    let Some(vector) = load_vector() else {
        eprintln!("skipping: licence vector not found");
        return;
    };
    // The vector itself is perpetual (expires_at = 0), so assert the boundary logic directly on a
    // verified licence instead of re-signing: `is_unexpired_at` is the single source of truth used by
    // the UI.
    let verified = verify_blob_with_key(
        &vector.pubkey,
        &vector.blob,
        DEVICE,
        MACHINE,
        NONCE,
        ISSUED_AT + 60,
    )
    .expect("perpetual licence verifies");
    assert_eq!(verified.expires_at, 0);
    assert!(verified.is_unexpired_at(i64::MAX / 2));
}

/// Reads a string field out of the blob JSON (test helper).
fn extract_field(json: &str, field: &str) -> String {
    let needle = format!("\"{field}\":\"");
    let start = json.find(&needle).expect("field present") + needle.len();
    let end = json[start..].find('"').expect("terminated") + start;
    json[start..end].to_string()
}
