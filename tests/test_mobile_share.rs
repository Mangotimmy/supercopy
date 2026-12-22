//! End-to-end integration tests for Mobile Hotspot easy passwords/QR, CNG UKEY2 crypto,
//! native bidirectional Android Quick Share, LocalSend v2 (HTTPS + HTTP), and iPhone AirDrop Bridge.

use std::fs;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use supercopy::core::remote::ssh::cng::{
    hkdf_sha256, p256_coord_to_signed_be, Aes256Cbc, EcCurve, EcdhKey,
};
use supercopy::net_transfer::localsend::{
    send_files_to_localsend_peer, LocalSendDeviceInfo, LocalSendEvent, LocalSendPeer,
    LocalSendServer,
};
use supercopy::net_transfer::mobile_share::MobileTrustedStore;
use supercopy::net_transfer::quick_share::{
    safe_unique_dest_path, sanitize_incoming_filename, send_files_to_quick_share_peer,
    QuickShareEvent, QuickShareServer,
};
use supercopy::net_transfer::web_remote::WebRemoteServer;
use supercopy::p2p::{
    format_password_for_display, format_wifi_qr_payload, generate_easy_password,
    validate_hotspot_password,
};

fn scratch_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "supercopy_mobile_share_{tag}_{}_{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn hotspot_easy_password_and_wifi_qr_are_typeable_and_standard() {
    for _ in 0..20 {
        let pw = generate_easy_password().expect("easy password");
        assert_eq!(pw.len(), 8);
        assert!(validate_hotspot_password(&pw).is_ok());
        assert!(!pw.chars().any(|c| matches!(c, '0' | 'O' | 'o' | '1' | 'l' | 'I')));
        assert_eq!(format_password_for_display(&pw).len(), 9);
    }
    assert!(validate_hotspot_password("1234567").is_err());
    assert!(validate_hotspot_password("easy2026").is_ok());
    let qr = format_wifi_qr_payload("SuperCopy-BEEF", "k7m4p9r2");
    assert_eq!(qr, "WIFI:T:WPA;S:SuperCopy-BEEF;P:k7m4p9r2;;");
    assert!(supercopy::net_transfer::http_fallback::encode_qr_code(&qr).is_ok());
}

#[test]
fn cng_aes256_cbc_hkdf_and_p256_ecdh_be32_match_between_peers() {
    let key = [0x42u8; 32];
    let iv = [0x11u8; 16];
    let cbc = Aes256Cbc::new(&key).expect("AES-256-CBC");
    let plain = b"SuperCopy UKEY2 SecureMessage CBC payload test 1234567890!";
    let ct = cbc.encrypt(&iv, plain).expect("encrypt");
    assert_ne!(ct, plain);
    assert_eq!(ct.len() % 16, 0);
    let dec = cbc.decrypt(&iv, &ct).expect("decrypt");
    assert_eq!(dec, plain);

    // RFC 5869 HKDF-SHA256 Test Case 1
    let ikm = [0x0bu8; 22];
    let salt: [u8; 13] = [
        0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c,
    ];
    let info: [u8; 10] = [0xf0, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9];
    let okm = hkdf_sha256(&ikm, &salt, &info, 42).expect("HKDF-SHA256");
    let expected_prefix = [
        0x3c, 0xb2, 0x5f, 0x25, 0xfa, 0xac, 0xd5, 0x7a, 0x90, 0x43, 0x4f, 0x64, 0xd0, 0x36, 0x2f,
        0x2a,
    ];
    assert_eq!(&okm[..16], &expected_prefix);

    // P-256 ECDH with Java signed two's-complement coordinates
    let alice = EcdhKey::generate(EcCurve::P256).expect("alice P256");
    let bob = EcdhKey::generate(EcCurve::P256).expect("bob P256");
    let (ax, ay) = alice.p256_xy().unwrap();
    let (bx, by) = bob.p256_xy().unwrap();
    let s1 = alice
        .shared_secret_p256_be32(&p256_coord_to_signed_be(&bx), &p256_coord_to_signed_be(&by))
        .unwrap();
    let s2 = bob
        .shared_secret_p256_be32(&p256_coord_to_signed_be(&ax), &p256_coord_to_signed_be(&ay))
        .unwrap();
    assert_eq!(s1, s2);
}

#[test]
fn quick_share_loopback_send_receive_duplicate_rename_and_reject() {
    let root = scratch_dir("qs");
    let src_dir = root.join("src");
    let recv_dir = root.join("recv");
    fs::create_dir_all(&src_dir).unwrap();
    fs::create_dir_all(&recv_dir).unwrap();

    let payload = b"Android Quick Share binary test payload! ".repeat(4096); // ~164 KiB (multi-chunk)
    let src_file = src_dir.join("holiday_photo.jpg");
    fs::write(&src_file, &payload).unwrap();

    // Pre-create a file with the same name in receive dir to verify zero-overwrite auto-rename.
    let preexisting = recv_dir.join("holiday_photo.jpg");
    fs::write(&preexisting, b"EXISTING_USER_FILE_DO_NOT_OVERWRITE").unwrap();

    let seen_pin = Arc::new(Mutex::new(String::new()));
    let seen_pin_srv = Arc::clone(&seen_pin);
    let completed = Arc::new(Mutex::new(Vec::<PathBuf>::new()));
    let completed_srv = Arc::clone(&completed);
    let allow_flag = Arc::new(AtomicBool::new(true));
    let allow_srv = Arc::clone(&allow_flag);

    let server = QuickShareServer::start(
        "SuperCopy-Host".to_owned(),
        recv_dir.clone(),
        Ipv4Addr::LOCALHOST,
        &[],
        false, // disable mDNS in isolated loopback test
        Arc::new(move |offer| {
            *seen_pin_srv.lock().unwrap() = offer.auth_pin.clone();
            allow_srv.load(std::sync::atomic::Ordering::Acquire)
        }),
        Arc::new(move |ev| {
            if let QuickShareEvent::IncomingCompleted { saved_paths, .. } = ev {
                completed_srv.lock().unwrap().extend(saved_paths);
            }
        }),
    )
    .expect("QuickShareServer start");

    let client_pin = Arc::new(Mutex::new(String::new()));
    let client_pin_cb = Arc::clone(&client_pin);
    let cancel = AtomicBool::new(false);
    let sent_bytes = send_files_to_quick_share_peer(
        server.listen_addr,
        "Pixel-9-Test",
        std::slice::from_ref(&src_file),
        |pin| *client_pin_cb.lock().unwrap() = pin.to_owned(),
        |_, _, _| {},
        &cancel,
    )
    .expect("Quick Share loopback send");
    assert_eq!(sent_bytes, payload.len() as u64);

    // Wait briefly for server completion callback
    for _ in 0..40 {
        if !completed.lock().unwrap().is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }

    assert_eq!(
        *client_pin.lock().unwrap(),
        *seen_pin.lock().unwrap(),
        "4-digit UKEY2 PIN must match identically on sender and receiver"
    );
    assert_eq!(
        fs::read(&preexisting).unwrap(),
        b"EXISTING_USER_FILE_DO_NOT_OVERWRITE",
        "preexisting file must NEVER be overwritten"
    );
    let saved = completed.lock().unwrap().clone();
    assert_eq!(saved.len(), 1);
    assert_eq!(
        saved[0].file_name().and_then(|n| n.to_str()),
        Some("holiday_photo (1).jpg")
    );
    assert_eq!(fs::read(&saved[0]).unwrap(), payload);

    // Verify rejection path
    allow_flag.store(false, std::sync::atomic::Ordering::Release);
    let rej = send_files_to_quick_share_peer(
        server.listen_addr,
        "Pixel-9-Test",
        std::slice::from_ref(&src_file),
        |_| {},
        |_, _, _| {},
        &cancel,
    );
    assert!(rej.is_err());

    drop(server);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn localsend_v2_https_and_http_loopback_send_receive_and_reject() {
    let root = scratch_dir("ls");
    let src_dir = root.join("src");
    let recv_dir = root.join("recv");
    fs::create_dir_all(&src_dir).unwrap();
    fs::create_dir_all(&recv_dir).unwrap();

    let payload = b"LocalSend v2 iPhone/Mac/Android payload check ".repeat(2048);
    let src_file = src_dir.join("report.pdf");
    fs::write(&src_file, &payload).unwrap();

    let completed = Arc::new(Mutex::new(Vec::<PathBuf>::new()));
    let completed_srv = Arc::clone(&completed);
    let allow_flag = Arc::new(AtomicBool::new(true));
    let allow_srv = Arc::clone(&allow_flag);

    let server = LocalSendServer::start(
        "SuperCopy-LS".to_owned(),
        recv_dir.clone(),
        Ipv4Addr::LOCALHOST,
        0,
        true,  // self-signed Schannel HTTPS enabled + same-port HTTP auto-detect
        false, // no multicast in isolated loopback test
        Arc::new(move |_| allow_srv.load(std::sync::atomic::Ordering::Acquire)),
        Arc::new(move |ev| {
            if let LocalSendEvent::IncomingCompleted { saved_paths, .. } = ev {
                completed_srv.lock().unwrap().extend(saved_paths);
            }
        }),
    )
    .expect("LocalSendServer start");

    let client_info = LocalSendDeviceInfo {
        alias: "iPhone-Test".to_owned(),
        device_model: "iPhone".to_owned(),
        device_type: "mobile".to_owned(),
        fingerprint: "TESTCLIENTFP".to_owned(),
        port: 53317,
        protocol: server.device_info.protocol.clone(),
    };
    let cancel = AtomicBool::new(false);

    assert_eq!(
        server.device_info.protocol, "https",
        "LocalSend v2 server must activate Windows Schannel HTTPS on loopback"
    );
    // 1. Send over primary protocol (HTTPS via Windows Schannel self-signed cert)
    let peer_primary = LocalSendPeer {
        alias: server.device_info.alias.clone(),
        version: "2.0".to_owned(),
        device_model: "Windows".to_owned(),
        device_type: "desktop".to_owned(),
        fingerprint: server.device_info.fingerprint.clone(),
        ip: Ipv4Addr::LOCALHOST,
        port: server.listen_addr.port(),
        protocol: server.device_info.protocol.clone(),
    };
    let sent1 = send_files_to_localsend_peer(
        &peer_primary,
        &client_info,
        std::slice::from_ref(&src_file),
        |_, _, _| {},
        &cancel,
    )
    .expect("LocalSend HTTPS/primary send");
    assert_eq!(sent1, payload.len() as u64);

    // 2. Send again over plain HTTP to the SAME port (verifies auto-detect + unique auto-rename)
    let mut peer_http = peer_primary.clone();
    peer_http.protocol = "http".to_owned();
    let sent2 = send_files_to_localsend_peer(
        &peer_http,
        &client_info,
        std::slice::from_ref(&src_file),
        |_, _, _| {},
        &cancel,
    )
    .expect("LocalSend HTTP same-port send");
    assert_eq!(sent2, payload.len() as u64);

    assert_eq!(fs::read(recv_dir.join("report.pdf")).unwrap(), payload);
    assert_eq!(fs::read(recv_dir.join("report (1).pdf")).unwrap(), payload);

    // 3. Reject returns HTTP 403 error
    allow_flag.store(false, std::sync::atomic::Ordering::Release);
    let rej = send_files_to_localsend_peer(
        &peer_http,
        &client_info,
        std::slice::from_ref(&src_file),
        |_, _, _| {},
        &cancel,
    );
    assert!(rej.is_err());

    drop(server);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ios_airdrop_bridge_token_auth_setup_page_and_safe_upload() {
    let root = scratch_dir("ios");
    let mut srv = WebRemoteServer::start(root.clone(), None).expect("WebRemoteServer start");
    let addr = format!("127.0.0.1:{}", srv.port);

    // 1. Unauthorized upload without token -> 401
    {
        let mut s = TcpStream::connect(&addr).unwrap();
        let req = "POST /api/airdrop-bridge/upload HTTP/1.1\r\nHost: localhost\r\nContent-Length: 4\r\n\r\ntest";
        s.write_all(req.as_bytes()).unwrap();
        let mut resp = String::new();
        let _ = s.read_to_string(&mut resp);
        assert!(resp.starts_with("HTTP/1.1 401"), "unexpected {resp}");
    }

    // 2. Setup page with PIN -> 200 HTML containing Share Sheet guide
    {
        let mut s = TcpStream::connect(&addr).unwrap();
        let req = format!(
            "GET /airdrop-setup?pin={} HTTP/1.1\r\nHost: localhost\r\n\r\n",
            srv.pin
        );
        s.write_all(req.as_bytes()).unwrap();
        let mut resp = String::new();
        let _ = s.read_to_string(&mut resp);
        assert!(resp.starts_with("HTTP/1.1 200"), "unexpected {resp}");
        assert!(resp.contains("/api/airdrop-bridge/upload"));
    }

    // 3. Authorized upload with path traversal attempt in X-File-Name -> neutralized & non-overwriting
    let body = b"IMG_FROM_IPHONE_SHORTCUT_BYTES";
    for _ in 0..2 {
        let mut s = TcpStream::connect(&addr).unwrap();
        let req = format!(
            "POST /api/airdrop-bridge/upload HTTP/1.1\r\nHost: localhost\r\nX-SuperCopy-Token: {}\r\nX-File-Name: ..\\..\\evil\\photo.heic\r\nContent-Length: {}\r\n\r\n",
            srv.pin,
            body.len()
        );
        s.write_all(req.as_bytes()).unwrap();
        s.write_all(body).unwrap();
        s.flush().unwrap();
        let mut resp = String::new();
        let _ = s.read_to_string(&mut resp);
        assert!(resp.starts_with("HTTP/1.1 200"), "unexpected {resp}");
    }
    assert_eq!(fs::read(root.join("photo.heic")).unwrap(), body);
    assert_eq!(fs::read(root.join("photo (1).heic")).unwrap(), body);

    // 4. Filename sanitization + MobileTrustedStore round-trip
    assert_eq!(sanitize_incoming_filename("../../CON.txt"), "_CON.txt");
    let _ = safe_unique_dest_path(&root, "CON.txt").unwrap();

    let trust_path = root.join("trust.json");
    let mut store = MobileTrustedStore::load_from(trust_path.clone());
    assert!(!store.is_trusted("quick_share", "EP01"));
    store.trust("quick_share", "EP01", "Pixel 9");
    let reloaded = MobileTrustedStore::load_from(trust_path);
    assert!(reloaded.is_trusted("quick_share", "EP01"));
    assert_eq!(reloaded.count(), 1);

    srv.shutdown();
    let _ = fs::remove_dir_all(&root);
}
