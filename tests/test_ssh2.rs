//! SSH2 transport known-answer and parser tests (no network), plus an env-gated live interop test.
//!
//! The live test is `#[ignore]`d and needs a server; it never runs in CI:
//! ```text
//! SUPERCOPY_SSH_LIVE_HOST=100.73.53.46 SUPERCOPY_SSH_LIVE_USER=mangoau \
//! SUPERCOPY_SSH_LIVE_PASSWORD=... cargo test --release --test test_ssh2 -- --ignored --nocapture
//! ```

use std::path::{Path, PathBuf};

mod common;

use common::TestTempDir;

use supercopy::core::remote::ssh::base64;
use supercopy::core::remote::ssh::cng::{self, AesCtr, AesGcm, EcCurve};
use supercopy::core::remote::ssh::hostkey;
use supercopy::core::remote::ssh::kex::{self, KexInit, KexMethod, HostKeyAlgorithm};
use supercopy::core::remote::ssh::keys::{self, KeyKind};
use supercopy::core::remote::ssh::known_hosts::{self, HostKeyMatch, KnownHosts};
use supercopy::core::remote::ssh::transport;
use supercopy::core::remote::ssh::wire;
use supercopy::core::remote::ssh::{
    self, HostKeyDecision, HostKeyPolicy, HostKeyPrompter, HostKeyPrompt, SshOptions, SshSession,
};

const RSA_PRIVATE: &str = "-----BEGIN OPENSSH PRIVATE KEY-----";

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("ssh")
        .join(name)
}

/// Builds a server KEXINIT payload from explicit name lists.
fn server_kexinit(
    kex: &[&str],
    host_keys: &[&str],
    ciphers: &[&str],
    macs: &[&str],
    strict: bool,
) -> Vec<u8> {
    let mut payload = vec![supercopy::core::remote::ssh::MSG_KEXINIT];
    payload.extend_from_slice(&[7u8; 16]);
    wire::put_name_list(&mut payload, kex);
    wire::put_name_list(&mut payload, host_keys);
    wire::put_name_list(&mut payload, ciphers);
    wire::put_name_list(&mut payload, ciphers);
    wire::put_name_list(&mut payload, macs);
    wire::put_name_list(&mut payload, macs);
    wire::put_name_list(&mut payload, &["none"]);
    wire::put_name_list(&mut payload, &["none"]);
    wire::put_name_list(&mut payload, &[]);
    wire::put_name_list(&mut payload, &[]);
    wire::put_bool(&mut payload, false);
    wire::put_u32(&mut payload, 0);
    if strict {
        assert!(kex.iter().any(|name| *name == "kex-strict-s-v00@openssh.com"));
    }
    payload
}

#[test]
fn packet_framing_padding_arithmetic_and_rejects() {
    for block in [8usize, 16] {
        for payload_len in 0..130usize {
            let pad = transport::padding_length(payload_len, block);
            assert!((transport::MIN_PADDING..=transport::MAX_PADDING).contains(&pad));
            assert_eq!((4 + 1 + payload_len + pad) % block, 0);
        }
    }
    for payload_len in [0usize, 1, 15, 16, 31, 1000] {
        let payload: Vec<u8> = (0..payload_len).map(|i| i as u8).collect();
        let body = transport::build_packet_body(&payload, 16).unwrap();
        assert_eq!((4 + body.len()) % 16, 0);
        assert_eq!(transport::open_packet_body(&body).unwrap(), &payload[..]);
        // AEAD framing (RFC 5647 §7.2) aligns the plaintext length instead.
        let aead = transport::build_packet_body_aead(&payload, 16).unwrap();
        assert_eq!(aead.len() % 16, 0);
        assert_eq!(transport::open_packet_body(&aead).unwrap(), &payload[..]);
    }
    // Hostile / truncated bodies.
    assert!(transport::open_packet_body(&[]).is_err());
    assert!(transport::open_packet_body(&[0]).is_err(), "padding 0 < 4");
    assert!(transport::open_packet_body(&[3, 1, 2, 3, 4]).is_err());
    assert!(transport::open_packet_body(&[255, 1]).is_err(), "padding overruns");
    assert!(transport::open_packet_body(&[4, 0, 0, 0, 0]).unwrap().is_empty());
}

#[test]
fn identification_lines_and_cipher_parameters() {
    assert_eq!(
        transport::parse_identification(b"SSH-2.0-OpenSSH_9.5\r"),
        Some("SSH-2.0-OpenSSH_9.5".to_string())
    );
    assert_eq!(
        transport::parse_identification(b"SSH-2.0-SuperCopy_1.0"),
        Some("SSH-2.0-SuperCopy_1.0".to_string())
    );
    assert!(transport::parse_identification(b"SSH-1.99-legacy").is_some());
    assert!(transport::parse_identification(b"pre-banner text").is_none());

    assert_eq!(transport::CipherAlgorithm::Aes256Gcm.key_len(), 32);
    assert_eq!(transport::CipherAlgorithm::Aes256Gcm.mac_len(), 0);
    assert_eq!(transport::CipherAlgorithm::Aes128Ctr.key_len(), 16);
    assert_eq!(transport::CipherAlgorithm::Aes128Ctr.mac_len(), 32);
    assert_eq!(
        transport::MacAlgorithm::from_name("hmac-sha2-256"),
        Some(transport::MacAlgorithm::HmacSha256)
    );
    assert_eq!(transport::MacAlgorithm::from_name("hmac-md5"), None);
}

#[test]
fn kexinit_roundtrip_and_negotiation() {
    let client = KexInit::client(true);
    let parsed = KexInit::parse(&client.raw).unwrap();
    assert_eq!(parsed.raw, client.raw);
    assert!(parsed
        .kex_algorithms
        .iter()
        .any(|name| name == "curve25519-sha256"));
    let without_curve = KexInit::client(false);
    assert!(!without_curve
        .kex_algorithms
        .iter()
        .any(|name| name == "curve25519-sha256"));

    // A server that offers TLS-like favourites plus strict KEX.
    let server = KexInit::parse(&server_kexinit(
        &[
            "curve25519-sha256",
            "ecdh-sha2-nistp256",
            "kex-strict-s-v00@openssh.com",
        ],
        &["ssh-ed25519", "rsa-sha2-256", "ecdsa-sha2-nistp256"],
        &["aes128-ctr", "aes256-gcm@openssh.com"],
        &["hmac-sha2-256"],
        true,
    ))
    .unwrap();
    let negotiated = kex::negotiate(&client, &server).unwrap();
    assert_eq!(negotiated.kex, KexMethod::Curve25519);
    assert_eq!(negotiated.host_key, HostKeyAlgorithm::RsaSha256);
    assert_eq!(
        negotiated.cipher_client_to_server,
        transport::CipherAlgorithm::Aes256Gcm,
        "client preference order wins"
    );
    assert!(negotiated.strict_kex);

    // An ed25519-only server is refused with an actionable message naming its list.
    let ed_only = KexInit::parse(&server_kexinit(
        &["ecdh-sha2-nistp256"],
        &["ssh-ed25519"],
        &["aes256-gcm@openssh.com"],
        &["hmac-sha2-256"],
        false,
    ))
    .unwrap();
    let error = kex::negotiate(&client, &ed_only).unwrap_err();
    assert!(error.contains("ssh-ed25519"), "{error}");
    assert!(error.to_lowercase().contains("rsa") || error.to_lowercase().contains("ecdsa"));

    // A kex the client does not implement is refused with the server's list.
    let old_kex = KexInit::parse(&server_kexinit(
        &["diffie-hellman-group14-sha256"],
        &["rsa-sha2-256"],
        &["aes256-gcm@openssh.com"],
        &["hmac-sha2-256"],
        false,
    ))
    .unwrap();
    let error = kex::negotiate(&client, &old_kex).unwrap_err();
    assert!(error.contains("diffie-hellman-group14-sha256"), "{error}");
}

#[test]
fn mac_and_key_derivation_vectors() {
    // RFC 4231 test case 1.
    assert_eq!(
        cng::hmac_sha256(&[0x0b; 20], &[b"Hi There"]).unwrap(),
        hex("b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7")
    );
    // RFC 4231 test case 2.
    assert_eq!(
        cng::hmac_sha256(b"Jefe", &[b"what do ya want for nothing?"]).unwrap(),
        hex("5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843")
    );

    let k = [0x42u8; 32];
    let h = [0x24u8; 32];
    let session_id = [0x11u8; 32];
    let iv = kex::derive_key(&k, &h, b'A', &session_id, 16).unwrap();
    assert_eq!(iv.len(), 16);
    assert_eq!(iv, kex::derive_key(&k, &h, b'A', &session_id, 16).unwrap());
    assert_ne!(iv, kex::derive_key(&k, &h, b'B', &session_id, 16).unwrap());
    let long = kex::derive_key(&k, &h, b'C', &session_id, 80).unwrap();
    assert_eq!(long.len(), 80);
    assert_eq!(
        &long[..32],
        &kex::derive_key(&k, &h, b'C', &session_id, 32).unwrap()[..]
    );

    let first = kex::exchange_hash(
        "SSH-2.0-client",
        "SSH-2.0-server",
        b"client-kex",
        b"server-kex",
        b"key",
        b"q-c",
        b"q-s",
        b"\x01\x02",
    )
    .unwrap();
    let second = kex::exchange_hash(
        "SSH-2.0-client",
        "SSH-2.0-server",
        b"server-kex",
        b"client-kex",
        b"key",
        b"q-c",
        b"q-s",
        b"\x01\x02",
    )
    .unwrap();
    assert_eq!(first.len(), 32);
    assert_ne!(first, second);
}

#[test]
fn aes_ctr_keystream_known_answer_and_statefulness() {
    // AES-128-ECB, key 000102…0f; the CTR keystream is ECB(counter blocks).
    let key = hex("000102030405060708090a0b0c0d0e0f");
    let mut ctr = AesCtr::new(&key, &[0u8; 16]).unwrap();
    let mut data = vec![0u8; 32];
    ctr.apply_keystream(&mut data).unwrap();
    assert_eq!(
        data,
        hex("c6a13b37878f5b826f4f8162a1c8d8797346139595c0b41e497bbde365f42d0a")
    );

    // The counter continues across calls (one stream per direction).
    let mut ctr = AesCtr::new(&key, &[0u8; 16]).unwrap();
    let mut first = vec![0u8; 16];
    ctr.apply_keystream(&mut first).unwrap();
    let mut second = vec![0u8; 16];
    ctr.apply_keystream(&mut second).unwrap();
    assert_eq!(first, hex("c6a13b37878f5b826f4f8162a1c8d879"));
    assert_eq!(second, hex("7346139595c0b41e497bbde365f42d0a"));

    // ECB block independence, and the counter advances.
    let ecb = AesCtr::new(&key, &[0u8; 16]).unwrap();
    assert_eq!(
        ecb.ecb_encrypt_blocks(&[0u8; 16]).unwrap(),
        hex("c6a13b37878f5b826f4f8162a1c8d879")
    );
    assert_eq!(
        ecb.ecb_encrypt_blocks(&[0u8; 32]).unwrap(),
        hex("c6a13b37878f5b826f4f8162a1c8d879c6a13b37878f5b826f4f8162a1c8d879")
    );
}

#[test]
fn aes_gcm_round_trip_and_tag_tamper() {
    let cipher = AesGcm::new(&[7u8; 32]).unwrap();
    let nonce = [9u8; 12];
    let aad = [0, 0, 0, 12];
    let plaintext = b"SSH packet payload";
    let (ciphertext, tag) = cipher.encrypt(&nonce, &aad, plaintext).unwrap();
    assert_eq!(ciphertext.len(), plaintext.len());
    assert_ne!(ciphertext, plaintext);
    assert_eq!(
        cipher.decrypt(&nonce, &aad, &ciphertext, &tag).unwrap(),
        plaintext
    );
    let mut bad_tag = tag;
    bad_tag[0] ^= 1;
    assert!(cipher.decrypt(&nonce, &aad, &ciphertext, &bad_tag).is_err());
    let mut bad_ct = ciphertext.clone();
    bad_ct[0] ^= 1;
    assert!(cipher.decrypt(&nonce, &aad, &bad_ct, &tag).is_err());
}

#[test]
fn shared_secret_byte_order_rules_are_measured_by_interop() {
    // CNG TRUNCATE is little-endian for both curves (live interop with OpenSSH 8.2 proves the
    // reversed representation is the one whose exchange hash the server signs).
    let raw: Vec<u8> = (0..32).map(|i| i as u8 + 1).collect();
    let mut reversed = raw.clone();
    reversed.reverse();
    assert_eq!(cng::normalize_shared_secret(EcCurve::P256, &raw), reversed);
    assert_eq!(
        cng::normalize_shared_secret(EcCurve::Curve25519, &raw),
        reversed
    );
    assert!(cng::is_all_zero(&[0u8; 32]));
    assert!(!cng::is_all_zero(&[0u8; 31].iter().copied().chain([1]).collect::<Vec<_>>()));
}

#[test]
fn known_hosts_semantics_and_atomic_append() {
    let temp = TestTempDir::new("ssh2_known_hosts");
    let path = temp.join("known_hosts");
    let salt = [1u8, 2, 3, 4, 5];
    let hash = cng::hmac_sha1(&salt, &[b"hashed.example.com"]).unwrap();
    let content = format!(
        "plain.example.com ssh-rsa {}\n\
         *.wild.example.net ssh-rsa {}\n\
         !bad.example.org,*.example.org ssh-rsa {}\n\
         [server.example.com]:2222 ssh-rsa {}\n\
         |1|{}|{} ssh-rsa {}\n\
         @revoked revoked.example.com ssh-rsa {}\n\
         malformed line\n",
        base64::encode(b"AAAA"),
        base64::encode(b"AAAA"),
        base64::encode(b"AAAA"),
        base64::encode(b"AAAA"),
        base64::encode_no_padding(&salt),
        base64::encode_no_padding(&hash),
        base64::encode(b"AAAA"),
        base64::encode(b"REVOKED"),
    );
    std::fs::write(&path, &content).unwrap();
    let store = KnownHosts::load(path.clone());
    assert_eq!(store.entries.len(), 6);
    assert_eq!(store.warnings.len(), 1, "{:?}", store.warnings);
    assert_eq!(
        store.match_key("plain.example.com", 22, b"AAAA"),
        HostKeyMatch::Match { line: 1 }
    );
    assert_eq!(
        store.match_key("host.wild.example.net", 22, b"AAAA"),
        HostKeyMatch::Match { line: 2 }
    );
    assert_eq!(
        store.match_key("ok.example.org", 22, b"AAAA"),
        HostKeyMatch::Match { line: 3 }
    );
    assert_eq!(
        store.match_key("bad.example.org", 22, b"AAAA"),
        HostKeyMatch::NotFound
    );
    assert_eq!(
        store.match_key("hashed.example.com", 22, b"AAAA"),
        HostKeyMatch::Match { line: 5 },
        "entries: {:?} salt_b64={} hash_b64={}",
        store.entries,
        base64::encode_no_padding(&salt),
        base64::encode_no_padding(&hash)
    );
    assert_eq!(
        store.match_key("revoked.example.com", 22, b"REVOKED"),
        HostKeyMatch::Revoked { line: 6 }
    );
    assert!(matches!(
        store.match_key("plain.example.com", 22, b"DIFFERENT"),
        HostKeyMatch::Changed { line: 1, .. }
    ));

    let first = known_hosts::append_entry(&path, "new.example.com", 22, "ssh-rsa", b"NEW").unwrap();
    let second = known_hosts::append_entry(&path, "new.example.com", 22, "ssh-rsa", b"NEW").unwrap();
    assert_eq!(first, second, "duplicate append must be idempotent");
    let store = KnownHosts::load(path.clone());
    assert_eq!(
        store.match_key("new.example.com", 22, b"NEW"),
        HostKeyMatch::Match { line: first }
    );
}

#[test]
fn private_key_fixtures_parse_sign_and_refuse_honestly() {
    assert!(RSA_PRIVATE.starts_with("-----BEGIN"));

    let rsa = keys::parse_private_key_file(&fixture("id_rsa")).unwrap();
    assert_eq!(rsa.kind, KeyKind::Rsa);
    assert_eq!(rsa.bits, 2048);
    assert_eq!(rsa.comment, "supercopy-test-rsa");
    let (algorithm, signature) = rsa.signer.sign(b"data").unwrap();
    assert_eq!(algorithm, "rsa-sha2-256");
    assert_eq!(signature.len(), 256);

    let ecdsa = keys::parse_private_key_file(&fixture("id_ecdsa")).unwrap();
    assert_eq!(ecdsa.kind, KeyKind::EcdsaP256);
    let (algorithm, _signature) = ecdsa.signer.sign(b"data").unwrap();
    assert_eq!(algorithm, "ecdsa-sha2-nistp256");
    assert_eq!(ssh::base64::decode("AA==").unwrap(), vec![0]);

    let encrypted = keys::parse_private_key_file(&fixture("id_rsa_encrypted")).unwrap_err();
    assert!(
        encrypted.contains("密碼保護") || encrypted.contains("passphrase"),
        "{encrypted}"
    );
    assert!(encrypted.contains("ssh-keygen"), "{encrypted}");

    let ed25519 = keys::parse_private_key_file(&fixture("id_ed25519")).unwrap_err();
    assert!(ed25519.contains("Ed25519"), "{ed25519}");
    assert!(ed25519.contains("RSA") || ed25519.contains("ECDSA"), "{ed25519}");

    // Key blobs are the SSH public-key format.
    assert!(rsa.key_blob.starts_with(&[0, 0, 0, 7]));
}

#[test]
fn host_key_parsing_and_signature_algorithm_checks() {
    let mut point = vec![0x04];
    point.extend_from_slice(&[0x11; 64]);
    let ecdsa_blob = hostkey::build_ecdsa_host_key_blob(&point);
    let info = hostkey::parse_host_key(&ecdsa_blob).unwrap();
    assert_eq!(info.key_type, "ecdsa-sha2-nistp256");
    assert_eq!(info.bits, 256);
    assert!(info.fingerprint.starts_with("SHA256:"));

    let mut ed25519 = Vec::new();
    wire::put_str(&mut ed25519, "ssh-ed25519");
    wire::put_string(&mut ed25519, &[0u8; 32]);
    let error = hostkey::parse_host_key(&ed25519).unwrap_err();
    assert!(error.contains("ssh-ed25519") && error.contains("RSA"));

    let mut certificate = Vec::new();
    wire::put_str(&mut certificate, "ssh-rsa-cert-v01@openssh.com");
    assert!(hostkey::parse_host_key(&certificate).unwrap_err().contains("憑證"));

    let rsa_blob = hostkey::build_rsa_host_key_blob(&[0x01, 0x00, 0x01], &[0x7f; 256]);
    let mut signature = Vec::new();
    wire::put_str(&mut signature, "ssh-rsa");
    wire::put_string(&mut signature, &[0u8; 256]);
    let error = hostkey::verify_host_key_signature(
        &rsa_blob,
        &signature,
        HostKeyAlgorithm::RsaSha256,
        &[0x11; 32],
    )
    .unwrap_err();
    assert!(error.contains("rsa-sha2-256"), "{error}");
}

struct FixedPrompter {
    decision: HostKeyDecision,
}

impl HostKeyPrompter for FixedPrompter {
    fn decide(&mut self, _prompt: &HostKeyPrompt) -> HostKeyDecision {
        self.decision
    }
}

#[test]
fn ecdh_agreement_works_for_p256_and_curve25519() {
    use supercopy::core::remote::ssh::cng::EcdhKey;
    for curve in [EcCurve::P256, EcCurve::Curve25519] {
        let a = match EcdhKey::generate(curve) {
            Ok(key) => key,
            Err(_) if curve == EcCurve::Curve25519 => {
                println!("Curve25519 unavailable on this Windows version; skipping");
                continue;
            }
            Err(error) => panic!("{} generation failed: {error}", curve.ssh_kex_name()),
        };
        let b = EcdhKey::generate(curve).unwrap();
        let a_pub = a.public_ssh_bytes().unwrap();
        let b_pub = b.public_ssh_bytes().unwrap();
        assert_eq!(a_pub.len(), if curve == EcCurve::P256 { 65 } else { 32 });
        let ab = a.shared_secret_raw(&b_pub).unwrap();
        let ba = b.shared_secret_raw(&a_pub).unwrap();
        assert_eq!(ab, ba, "{} shared secrets differ", curve.ssh_kex_name());
        assert_eq!(ab.len(), 32);
        assert!(!cng::is_all_zero(&ab));
        assert_eq!(
            a.shared_secret_ssh(&b_pub).unwrap(),
            cng::normalize_shared_secret(curve, &ab)
        );
    }
}

#[test]
fn private_key_signatures_verify_against_the_public_blob() {
    let rsa = keys::parse_private_key_file(&fixture("id_rsa")).unwrap();
    let data = b"SuperCopy SSH userauth signed data";
    let (algorithm, signature) = rsa.signer.sign(data).unwrap();
    assert_eq!(algorithm, "rsa-sha2-256");
    let info = hostkey::parse_host_key(&rsa.key_blob).unwrap();
    let public = cng::RsaPublicKey::from_components(
        info.rsa_exponent.as_deref().unwrap(),
        info.rsa_modulus.as_deref().unwrap(),
    )
    .unwrap();
    let digest = cng::sha256(&[data]).unwrap();
    public
        .verify_digest_sha256(&digest, &signature)
        .expect("RSA signature must verify");

    let ecdsa = keys::parse_private_key_file(&fixture("id_ecdsa")).unwrap();
    let (algorithm, signature) = ecdsa.signer.sign(data).unwrap();
    assert_eq!(algorithm, "ecdsa-sha2-nistp256");
    let info = hostkey::parse_host_key(&ecdsa.key_blob).unwrap();
    let public = cng::EcdsaPublicKey::from_point(info.ecdsa_point.as_deref().unwrap()).unwrap();
    let digest = cng::sha256(&[data]).unwrap();
    public
        .verify_ssh_signature(&digest, &signature)
        .expect("ECDSA signature must verify");
}

#[test]
fn tofu_policies_are_enforced_and_the_prompt_is_bounded() {
    let temp = TestTempDir::new("ssh2_tofu");
    let path = temp.join("known_hosts");
    let mut point = vec![0x04];
    point.extend_from_slice(&[0x44; 64]);
    let info = hostkey::parse_host_key(&hostkey::build_ecdsa_host_key_blob(&point)).unwrap();

    // strict: unknown key is refused with the fingerprint.
    let mut strict = SshOptions {
        host_key_policy: HostKeyPolicy::Strict,
        known_hosts_path: Some(path.clone()),
        ..Default::default()
    };
    let error = ssh::verify_and_trust_host_key("host.example.com", 22, &info, &mut strict)
        .unwrap_err();
    assert!(error.contains(&info.fingerprint), "{error}");

    // ask with no prompter: aborts, never implicitly trusts.
    let mut ask = SshOptions {
        host_key_policy: HostKeyPolicy::Ask,
        known_hosts_path: Some(path.clone()),
        ..Default::default()
    };
    let error =
        ssh::verify_and_trust_host_key("host.example.com", 22, &info, &mut ask).unwrap_err();
    assert!(error.contains("沒有可用的互動提示") || error.contains("no prompt"));
    assert!(!path.exists(), "no file may be written without a decision");

    // ask + TrustOnce: succeeds but does not write.
    let mut once = SshOptions {
        host_key_policy: HostKeyPolicy::Ask,
        known_hosts_path: Some(path.clone()),
        prompter: Some(Box::new(FixedPrompter {
            decision: HostKeyDecision::TrustOnce,
        })),
        ..Default::default()
    };
    let (_, line) =
        ssh::verify_and_trust_host_key("host.example.com", 22, &info, &mut once).unwrap();
    assert_eq!(line, None);
    assert!(!path.exists());
    // The in-process trust-once map makes the second attempt silent.
    assert!(ssh::verify_and_trust_host_key("host.example.com", 22, &info, &mut once).is_ok());

    // accept-new: writes exactly one line, then matches it.
    let mut accept = SshOptions {
        host_key_policy: HostKeyPolicy::AcceptNew,
        known_hosts_path: Some(path.clone()),
        ..Default::default()
    };
    let (_, first) =
        ssh::verify_and_trust_host_key("accept.example.com", 22, &info, &mut accept).unwrap();
    let (_, second) =
        ssh::verify_and_trust_host_key("accept.example.com", 22, &info, &mut accept).unwrap();
    assert_eq!(first, Some(1));
    assert_eq!(second, Some(1), "existing entry must match, not duplicate");

    // Changed key: hard failure naming both fingerprints and the MITM words.
    let mut other = vec![0x04];
    other.extend_from_slice(&[0x55; 64]);
    let other_info = hostkey::parse_host_key(&hostkey::build_ecdsa_host_key_blob(&other)).unwrap();
    let error = ssh::verify_and_trust_host_key("accept.example.com", 22, &other_info, &mut accept)
        .unwrap_err();
    assert!(error.contains(&info.fingerprint), "{error}");
    assert!(error.contains(&other_info.fingerprint), "{error}");
    assert!(error.contains("中間人") || error.to_lowercase().contains("man-in-the-middle"));
    assert!(error.contains("known_hosts"));
}

#[test]
fn platform_gate_is_explicit() {
    match ssh::platform_gate_message() {
        None => assert!(ssh::platform_supported()),
        Some(message) => {
            assert!(message.contains("Windows 8.1"), "{message}");
            assert!(message.contains("SFTP"), "{message}");
        }
    }
    // The SSH module is always compiled, so the app still starts on Win7; only SFTP is gated.
    assert!(ssh::SshOptions::default().timeout_secs >= 5);
}

fn hex(text: &str) -> Vec<u8> {
    assert_eq!(text.len() % 2, 0);
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
        .collect()
}

/// Live interop test: opt-in via environment variables, never part of the default suite.
#[test]
#[ignore]
fn live_ssh2_reference_nas() {
    let host = std::env::var("SUPERCOPY_SSH_LIVE_HOST").unwrap_or_default();
    if host.is_empty() {
        println!("LIVE: SUPERCOPY_SSH_LIVE_HOST not set; skipped");
        return;
    }
    let port: u16 = std::env::var("SUPERCOPY_SSH_LIVE_PORT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(22);
    let user = std::env::var("SUPERCOPY_SSH_LIVE_USER").expect("SUPERCOPY_SSH_LIVE_USER");
    let password = match std::env::var("SUPERCOPY_SSH_LIVE_PASSWORD") {
        Ok(password) => Some(password),
        Err(_) => {
            // Convenience: fall back to the saved site's DPAPI-protected password on this
            // machine, exactly like the FTP live tests do. Missing site = password auth skipped.
            use supercopy::core::remote::{decrypt_password, load_sites};
            load_sites()
                .into_iter()
                .find(|site| site.host.eq_ignore_ascii_case(&host) && site.port == port)
                .and_then(|site| decrypt_password(&site.encrypted_password).ok())
        }
    };
    let key_path = std::env::var("SUPERCOPY_SSH_LIVE_KEY").ok().map(PathBuf::from);
    let live_temp = TestTempDir::new("ssh2_live");
    let known_hosts = live_temp.join("known_hosts");
    let options = SshOptions {
        host_key_policy: HostKeyPolicy::AcceptNew,
        known_hosts_path: Some(known_hosts),
        public_key_path: key_path,
        timeout_secs: 20,
        keepalive_enabled: true,
        keepalive_secs: 15,
        ..Default::default()
    };
    let mut session = match SshSession::connect(&host, port, &user, password.as_deref(), options) {
        Ok(session) => session,
        Err(error) => panic!("live SSH connect to {host}:{port} failed: {error}"),
    };
    println!(
        "LIVE: server={} negotiated {} host-key={} ({}) auth={}",
        session.server_version(),
        ssh::describe_negotiated(session.negotiated()),
        session.host_key().key_type,
        session.host_key().fingerprint_sha256,
        session.auth_method().description()
    );
    assert!(!session.host_key().fingerprint_sha256.is_empty());
    session
        .maintain_keepalive()
        .expect("keepalive must be safe on an active connection");
    let channel = session.open_session_channel().expect("session channel");
    session
        .request_subsystem(channel, "sftp")
        .expect("sftp subsystem");
    println!("LIVE: SFTP subsystem accepted on channel {channel}");
    session.close_channel(channel);
    session.disconnect(supercopy::core::remote::ssh::DISCONNECT_BY_APPLICATION, "test done");
}
