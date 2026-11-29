//! Contract tests for the canonical signed string and the client-side
//! verification checklist. These exercise the same code the app will port.

use std::process::Command;

use serde_json::{json, Value};
use supercopy_license::client_verify::{verify_blob_json, VerifyContext, VerifyError};
use supercopy_license::sign::{
    generate_key, parse_signing_key, sign_claims, verify_blob, LicenseBlob, LicenseClaims, SCHEMA,
};
use supercopy_license::testing::TempDir;

fn claims(product: &str) -> LicenseClaims {
    LicenseClaims {
        product: product.to_string(),
        license_uuid: "8a1c5e7e-3d2f-4c5b-9a51-0f1d2c3b4a59".to_string(),
        device_uuid: "3f92c1d4-5a6b-47c8-9d0e-1f2a3b4c5d6e".to_string(),
        machine_id: "A1B2-C3D4-E5F6".to_string(),
        tier: "pro".to_string(),
        issued_at: 1_762_750_000,
        expires_at: 0,
        grace_days: 14,
        nonce: "bm9uY2UtMTYtYnl0ZXM".to_string(),
    }
}

fn blob_value(blob: &LicenseBlob) -> Value {
    serde_json::to_value(blob).expect("serialise blob")
}

fn context<'a>(product: &'a str) -> VerifyContext<'a> {
    VerifyContext::new(
        product,
        "3f92c1d4-5a6b-47c8-9d0e-1f2a3b4c5d6e",
        "A1B2-C3D4-E5F6",
        "bm9uY2UtMTYtYnl0ZXM",
        1_762_750_100,
    )
}

#[test]
fn canonical_string_and_signature_roundtrip() {
    let key = generate_key().unwrap();
    let signing = parse_signing_key(&key.secret_pem).unwrap();
    let blob = sign_claims(&claims("supercopy"), &signing, &key.key_id).unwrap();
    assert_eq!(blob.schema, SCHEMA);
    assert_eq!(
        claims("supercopy").canonical_string().unwrap(),
        "canon_v1|supercopy|8a1c5e7e-3d2f-4c5b-9a51-0f1d2c3b4a59|3f92c1d4-5a6b-47c8-9d0e-1f2a3b4c5d6e|A1B2-C3D4-E5F6|pro|1762750000|0|14|bm9uY2UtMTYtYnl0ZXM"
    );
    // Signature is base64url (no padding) of a DER ECDSA signature.
    assert!(!blob.signature.contains('='));
    assert!(!blob.signature.contains('+'));
    assert!(!blob.signature.contains('/'));

    verify_blob(&key.public_pem, &blob).unwrap();
    verify_blob(&key.public_key_b64, &blob).unwrap();
    let verified = verify_blob_json(&context("supercopy"), &key.public_pem, &blob_value(&blob))
        .expect("client verification");
    assert_eq!(verified.tier, "pro");
    assert_eq!(verified.grace_days, 14);
}

#[test]
fn tampering_valid_expires_at_or_machine_id_fails_verification() {
    let key = generate_key().unwrap();
    let signing = parse_signing_key(&key.secret_pem).unwrap();
    let blob = sign_claims(&claims("supercopy"), &signing, &key.key_id).unwrap();

    // 1. `valid` flipped to false in a genuine envelope: the client refuses.
    let mut flipped = blob.clone();
    flipped.valid = false;
    assert_eq!(
        verify_blob_json(
            &context("supercopy"),
            &key.public_pem,
            &blob_value(&flipped)
        ),
        Err(VerifyError::NotValid)
    );

    // 2. A refusal envelope has no signature; flipping `valid` to true cannot
    //    produce an acceptable licence.
    let mut refusal = json!({"valid": false, "reason": "not_found", "message": "nope"});
    refusal["valid"] = json!(true);
    assert!(verify_blob_json(&context("supercopy"), &key.public_pem, &refusal).is_err());

    // 3. `expires_at` extended: the canonical string no longer matches.
    let mut extended = blob.clone();
    extended.expires_at = 4_102_444_800;
    assert_eq!(
        verify_blob_json(
            &context("supercopy"),
            &key.public_pem,
            &blob_value(&extended)
        ),
        Err(VerifyError::BadSignature(
            "signature does not verify".to_string()
        ))
    );

    // 4. `machine_id` swapped to move the licence to another PC.
    let mut moved = blob.clone();
    moved.machine_id = "FFFF-FFFF-FFFF".to_string();
    assert_eq!(
        verify_blob_json(&context("supercopy"), &key.public_pem, &blob_value(&moved)),
        Err(VerifyError::MachineMismatch)
    );

    // 5. `tier` upgraded.
    let mut upgraded = blob.clone();
    upgraded.tier = "ultimate".to_string();
    assert!(matches!(
        verify_blob_json(
            &context("supercopy"),
            &key.public_pem,
            &blob_value(&upgraded)
        ),
        Err(VerifyError::BadSignature(_))
    ));
}

#[test]
fn blob_for_another_product_is_rejected() {
    let key = generate_key().unwrap();
    let signing = parse_signing_key(&key.secret_pem).unwrap();
    let blob = sign_claims(&claims("supercopy"), &signing, &key.key_id).unwrap();

    // The client checks `product` before the signature: a blob from product A
    // is not a licence for product B, even when the signature is genuine.
    assert_eq!(
        verify_blob_json(&context("othertool"), &key.public_pem, &blob_value(&blob)),
        Err(VerifyError::ProductMismatch {
            expected: "othertool".to_string(),
            got: "supercopy".to_string(),
        })
    );

    // And product B's key cannot verify product A's blob at all.
    let other = generate_key().unwrap();
    assert!(
        verify_blob_json(&context("supercopy"), &other.public_pem, &blob_value(&blob)).is_err()
    );
}

#[test]
fn nonce_replay_and_clock_skew_are_checked() {
    let key = generate_key().unwrap();
    let signing = parse_signing_key(&key.secret_pem).unwrap();
    let blob = sign_claims(&claims("supercopy"), &signing, &key.key_id).unwrap();

    // Replay under a different nonce is refused.
    let mut ctx = context("supercopy");
    ctx.nonce = "b3RoZXItbm9uY2U";
    assert_eq!(
        verify_blob_json(&ctx, &key.public_pem, &blob_value(&blob)),
        Err(VerifyError::NonceMismatch)
    );

    // A blob issued far in the future is refused.
    let mut ctx = context("supercopy");
    ctx.now = 1_700_000_000;
    assert_eq!(
        verify_blob_json(&ctx, &key.public_pem, &blob_value(&blob)),
        Err(VerifyError::IssuedInTheFuture)
    );

    // An expired blob is refused; expires_at == 0 means perpetual.
    let mut expired_claims = claims("supercopy");
    expired_claims.expires_at = 1_762_750_050;
    let expired = sign_claims(&expired_claims, &signing, &key.key_id).unwrap();
    let mut ctx = context("supercopy");
    ctx.now = 1_762_750_100;
    assert_eq!(
        verify_blob_json(&ctx, &key.public_pem, &blob_value(&expired)),
        Err(VerifyError::Expired)
    );
}

#[test]
fn canonical_strings_reject_pipe_and_newline_injection() {
    for bad in ["pro|max", "pro\nmax", "pro\rmax"] {
        let mut claims = claims("supercopy");
        claims.tier = bad.to_string();
        let signing = parse_signing_key(&generate_key().unwrap().secret_pem).unwrap();
        assert!(sign_claims(&claims, &signing, "kid").is_err());
    }
}

#[test]
fn gen_key_subcommand_creates_a_usable_pair_and_never_prints_the_private_key() {
    let temp = TempDir::new("gen-key-cli");
    let key_dir = temp.path().join("keys");
    let output = Command::new(env!("CARGO_BIN_EXE_supercopy-license"))
        .args([
            "gen-key",
            "--product",
            "supercopy",
            "--out",
            key_dir.to_str().unwrap(),
        ])
        .output()
        .expect("run gen-key");
    assert!(
        output.status.success(),
        "gen-key failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(stdout.contains("public_key: "));
    assert!(stdout.contains("BEGIN PUBLIC KEY"));
    assert!(
        !stdout.contains("BEGIN PRIVATE KEY"),
        "gen-key must not print the private key"
    );

    let mut private_keys = 0;
    let mut public_keys = 0;
    for entry in std::fs::read_dir(&key_dir).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().to_string();
        if name.ends_with(".key.pem") {
            private_keys += 1;
        } else if name.ends_with(".pub.pem") {
            public_keys += 1;
        }
    }
    assert_eq!(private_keys, 1);
    assert_eq!(public_keys, 1);

    let private_name = std::fs::read_dir(&key_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
        .find(|name| name.ends_with(".key.pem"))
        .unwrap();
    let pem = std::fs::read_to_string(key_dir.join(&private_name)).unwrap();
    let signing = parse_signing_key(&pem).expect("private key PEM parses");
    let blob = sign_claims(&claims("supercopy"), &signing, "cli-test").unwrap();

    let public_name = private_name.replace(".key.pem", ".pub.pem");
    let public_pem = std::fs::read_to_string(key_dir.join(public_name)).unwrap();
    verify_blob(&public_pem, &blob).expect("blob signed by the generated key verifies");
}
