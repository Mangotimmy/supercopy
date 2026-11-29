//! Emits a cross-implementation licence vector for the SuperCopy client.
//!
//! The server signs with the `p256` crate; the app verifies with Windows CNG. This test writes a
//! real signed blob (public key, canonical string, blob JSON) to the directory named by
//! `LICENSE_VECTOR_OUT`, so the app-side test can prove the two implementations agree.
//!
//! Run with:
//! `LICENSE_VECTOR_OUT=<dir> cargo test --release --test emit_vector -- --ignored --nocapture`

use supercopy_license::sign::{self, LicenseClaims};

#[test]
#[ignore]
fn emit_client_verification_vector() {
    let out_dir = match std::env::var("LICENSE_VECTOR_OUT") {
        Ok(dir) => std::path::PathBuf::from(dir),
        Err(_) => {
            eprintln!("LICENSE_VECTOR_OUT not set; nothing emitted");
            return;
        }
    };
    std::fs::create_dir_all(&out_dir).expect("create output directory");

    let generated = sign::generate_key().expect("generate key");
    let signing_key = sign::parse_signing_key(&generated.secret_pem).expect("parse signing key");

    // Exactly the fields the app rebuilds, in contract order.
    let claims = LicenseClaims {
        product: "supercopy".to_string(),
        license_uuid: "8f3a5c2e-1b4d-4c7f-9e21-6a0d3b5c7e91".to_string(),
        device_uuid: "11111111-2222-4333-8444-555555555555".to_string(),
        machine_id: "SC-PROBE-0001".to_string(),
        tier: "pro".to_string(),
        issued_at: 1_762_750_000,
        expires_at: 0,
        grace_days: 14,
        nonce: "probenonce123".to_string(),
    };

    let canonical = claims.canonical_string().expect("canonical");
    let blob = sign::sign_claims(&claims, &signing_key, &generated.key_id).expect("sign");
    let blob_json = serde_json::to_string(&blob).expect("serialize blob");

    // A tampered variant: the tier is changed after signing.
    let tampered = blob_json.replace("\"tier\":\"pro\"", "\"tier\":\"ultimate\"");

    std::fs::write(out_dir.join("pubkey.txt"), &generated.public_key_b64).expect("write pubkey");
    std::fs::write(out_dir.join("canonical.txt"), &canonical).expect("write canonical");
    std::fs::write(out_dir.join("blob.json"), &blob_json).expect("write blob");
    std::fs::write(out_dir.join("blob_tampered.json"), &tampered).expect("write tampered");

    println!("VECTOR canonical = {canonical}");
    println!("VECTOR pubkey    = {}", generated.public_key_b64);
    println!("VECTOR blob      = {blob_json}");
    println!("VECTOR written to {}", out_dir.display());
}
