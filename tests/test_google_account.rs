//! End-to-end integration tests for:
//! 1. Quick Share `SecureMessage.Header` real-Android Protobuf field numbers (field 5 `iv`, field 6 `public_metadata`)
//! 2. Quick Share Receiver fixes (firewall port range `53320..=53349`, random 16B mDNS salt,
//!    17B Samsung `endpoint_info` compatibility, 26B BLE `0xFE2C` payload, live KeepAlive response
//!    during slow user approval prompt)
//! 3. Quick Share QR Code ECDSA P-256 handshake (`https://quickshare.google/qrcode#key=...` + 64B IEEE P1363)
//! 4. Google OAuth 2.0 PKCE + JSON import + Windows DPAPI storage + loopback code exchange + refresh
//! 5. Google Drive v3 resumable chunked upload, folder listing, and atomic zero-overwrite download

use std::fs;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use supercopy::core::remote::ssh::cng::{EcdsaP256KeyPair, EcdsaPublicKey};
use supercopy::net_transfer::google_account::{
    parse_google_client_secret_json, pkce_code_challenge, GoogleAccountStore, GoogleOAuthEndpoints,
};
use supercopy::net_transfer::google_drive::{
    download_file_safe, ensure_supercopy_folder, list_supercopy_files, upload_files_resumable,
    GoogleDriveEndpoints,
};
use supercopy::net_transfer::quick_share::{
    ble::fast_initiation_service_data,
    mdns::{decode_endpoint_info, encode_endpoint_info, QuickShareDeviceType},
    proto::{self, DecodedOfflineFrame, DecodedSharingFrame, WireReader, WireValue},
    ukey2, QuickShareQrSession, QuickShareServer, QUICK_SHARE_PORT_MAX, QUICK_SHARE_PORT_MIN,
};

fn scratch_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("sc_ga_test_{tag}_{nanos}"));
    let _ = fs::create_dir_all(&dir);
    dir
}

#[test]
fn quick_share_secure_message_header_uses_field5_iv_and_field6_metadata() {
    let iv = [0xA5u8; 16];
    let ct = b"encrypted_payload_bytes";
    let hab = proto::encode_secure_message_header_and_body(&iv, ct);

    // Independently parse HeaderAndBody -> Header and verify exact official securemessage.proto field numbers
    let mut r = WireReader::new(&hab);
    let mut hdr_bytes = Vec::new();
    let mut body_bytes = Vec::new();
    while let Some((f, v)) = r.next_field().unwrap() {
        match (f, v) {
            (1, WireValue::Bytes(b)) => hdr_bytes = b.to_vec(),
            (2, WireValue::Bytes(b)) => body_bytes = b.to_vec(),
            _ => {}
        }
    }
    assert_eq!(body_bytes, ct);

    let mut hr = WireReader::new(&hdr_bytes);
    let mut sig_scheme = 0u64;
    let mut enc_scheme = 0u64;
    let mut field4_present = false;
    let mut field5_iv = Vec::new();
    let mut field6_meta = Vec::new();
    while let Some((f, v)) = hr.next_field().unwrap() {
        match (f, v) {
            (1, WireValue::Varint(s)) => sig_scheme = s,
            (2, WireValue::Varint(e)) => enc_scheme = e,
            (4, _) => field4_present = true,
            (5, WireValue::Bytes(b)) => field5_iv = b.to_vec(),
            (6, WireValue::Bytes(b)) => field6_meta = b.to_vec(),
            _ => {}
        }
    }
    assert_eq!(sig_scheme, 1, "signature_scheme must be HMAC_SHA256 (1)");
    assert_eq!(enc_scheme, 2, "encryption_scheme must be AES_256_CBC (2)");
    assert!(!field4_present, "field 4 (decryption_key_id) must NOT hold IV");
    assert_eq!(field5_iv, iv, "field 5 must carry the 16-byte IV");
    assert!(!field6_meta.is_empty(), "field 6 must carry public_metadata (GcmMetadata)");

    let (decoded_iv, decoded_body) = proto::decode_header_and_body(&hab).expect("decode_header_and_body");
    assert_eq!(decoded_iv, iv);
    assert_eq!(decoded_body, ct);
}

#[test]
fn quick_share_receiver_bind_range_mdns_random_salt_ble_26b_and_keepalive_during_approval() {
    // 1. BLE 0xFE2C Fast Initiation payload matches exact 26-byte Android specification
    let ble = fast_initiation_service_data();
    assert_eq!(ble.len(), 26);
    assert_eq!(&ble[0..7], &[0x2C, 0xFE, 0xFC, 0x12, 0x8E, 0x01, 0x42]);
    assert!(ble[7..16].iter().all(|&b| b == 0));

    // 2. mDNS endpoint_info uses non-zero random 16B salt+key and decodes Samsung 17B header-only payloads
    let ep1 = encode_endpoint_info("My-Win11", QuickShareDeviceType::Laptop);
    let ep2 = encode_endpoint_info("My-Win11", QuickShareDeviceType::Laptop);
    assert!(!ep1[1..17].iter().all(|&b| b == 0), "salt+key must not be all zeros");
    assert_ne!(&ep1[1..17], &ep2[1..17], "salt+key must be randomized per call");
    let samsung_17b = [0x02u8, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
    let (dtype, name) = decode_endpoint_info(&samsung_17b).expect("17-byte Samsung endpoint_info");
    assert_eq!(dtype, QuickShareDeviceType::Phone);
    assert!(name.is_empty(), "17-byte payload returns empty name for mDNS host fallback");

    // 3. Receiver binds inside firewall-friendly range 53320..=53349 and answers KeepAlive during slow approval
    let root = scratch_dir("qs_recv");
    let recv_dir = root.join("recv");
    let srv = QuickShareServer::start(
        "SuperCopy-Recv".to_owned(),
        recv_dir.clone(),
        Ipv4Addr::LOCALHOST,
        &[],
        false,
        Arc::new(|_offer| {
            thread::sleep(Duration::from_millis(900));
            true
        }),
        Arc::new(|_| {}),
    )
    .expect("QuickShareServer start");
    let port = srv.listen_addr.port();
    assert!(
        (QUICK_SHARE_PORT_MIN..=QUICK_SHARE_PORT_MAX).contains(&port),
        "Quick Share port {port} should fall inside firewall allow range {QUICK_SHARE_PORT_MIN}..={QUICK_SHARE_PORT_MAX}"
    );

    // Manually drive an Android sender that sends a KeepAlive while PC's approval dialog is "open"
    let mut stream = TcpStream::connect(srv.listen_addr).expect("connect receiver");
    stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let ep_info = encode_endpoint_info("Pixel-Test", QuickShareDeviceType::Phone);
    let req = proto::encode_connection_request("PX01", "Pixel-Test", &ep_info, 7);
    proto::write_length_prefixed(&mut stream, &req).unwrap();
    let mut sess = ukey2::handshake_client(&mut stream).expect("UKEY2 client");
    proto::write_length_prefixed(&mut stream, &proto::encode_connection_response(true)).unwrap();
    let peer_resp = proto::read_length_prefixed(&mut stream).unwrap();
    assert!(matches!(
        proto::decode_offline_frame(&peer_resp).unwrap(),
        DecodedOfflineFrame::ConnectionResponse { accepted: true }
    ));

    // Exchange PairedKeyEncryption
    let pke = proto::encode_sharing_paired_key_encryption(&[0x11u8; 72], &[0x22u8; 6]);
    let send_bytes = |s: &mut ukey2::Ukey2Session, st: &mut TcpStream, pid: i64, data: &[u8]| {
        s.write_encrypted(
            st,
            &proto::encode_payload_transfer_chunk(pid, proto::PAYLOAD_TYPE_BYTES, data.len() as i64, 0, 0, data),
        )
        .unwrap();
        s.write_encrypted(
            st,
            &proto::encode_payload_transfer_chunk(
                pid,
                proto::PAYLOAD_TYPE_BYTES,
                data.len() as i64,
                data.len() as i64,
                proto::CHUNK_FLAG_LAST,
                &[],
            ),
        )
        .unwrap();
    };
    send_bytes(&mut sess, &mut stream, 10, &pke);
    // Drain receiver's PKE + PKR (2 payloads * 2 chunks = 4 frames)
    for _ in 0..4 {
        let _ = sess.read_encrypted(&mut stream).unwrap();
    }
    send_bytes(&mut sess, &mut stream, 11, &proto::encode_sharing_paired_key_result(3));

    // Send IntroductionFrame; receiver will pause 900ms inside approve()
    let meta = proto::QuickShareFileMeta {
        id: 1,
        payload_id: 500,
        name: "keepalive_ok.txt".to_owned(),
        size: 11,
        mime_type: "text/plain".to_owned(),
    };
    send_bytes(&mut sess, &mut stream, 12, &proto::encode_sharing_introduction(&[meta]));

    // Wait 200ms then send KeepAlive(ack=false) and verify receiver replies KeepAlive(ack=true) BEFORE approval finishes!
    thread::sleep(Duration::from_millis(200));
    sess.write_encrypted(&mut stream, &proto::encode_keep_alive(false)).unwrap();
    let ka_plain = sess.read_encrypted(&mut stream).expect("KeepAlive ack during approval");
    assert!(
        matches!(
            proto::decode_offline_frame(&ka_plain).unwrap(),
            DecodedOfflineFrame::KeepAlive { ack: true }
        ),
        "receiver must answer KeepAlive while waiting for user approval"
    );

    // Wait for ACCEPT SharingResponse after approval completes
    let mut accepted = false;
    let mut acc_bytes = Vec::new();
    for _ in 0..4 {
        let p = sess.read_encrypted(&mut stream).unwrap();
        if let DecodedOfflineFrame::PayloadChunk { body, is_last, .. } =
            proto::decode_offline_frame(&p).unwrap()
        {
            acc_bytes.extend_from_slice(&body);
            if is_last {
                if let DecodedSharingFrame::Response { status } =
                    proto::decode_sharing_frame(&acc_bytes).unwrap()
                {
                    accepted = status == proto::SHARING_RESP_ACCEPT;
                    break;
                }
            }
        }
    }
    assert!(accepted, "receiver should accept after slow approval");

    // Stream file payload
    sess.write_encrypted(
        &mut stream,
        &proto::encode_payload_transfer_chunk(500, proto::PAYLOAD_TYPE_FILE, 11, 0, 0, b"hello_alive"),
    )
    .unwrap();
    sess.write_encrypted(
        &mut stream,
        &proto::encode_payload_transfer_chunk(500, proto::PAYLOAD_TYPE_FILE, 11, 11, proto::CHUNK_FLAG_LAST, &[]),
    )
    .unwrap();
    thread::sleep(Duration::from_millis(200));
    assert_eq!(fs::read(recv_dir.join("keepalive_ok.txt")).unwrap(), b"hello_alive");

    drop(srv);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn quick_share_qr_code_ecdsa_p256_handshake_roundtrip() {
    let kp = EcdsaP256KeyPair::generate().expect("CNG ECDSA P-256 keypair");
    let compressed = kp.compressed_sec1_public_key();
    assert_eq!(compressed.len(), 33);
    assert!(compressed[0] == 0x02 || compressed[0] == 0x03);

    let auth_token = [0x42u8; 32];
    let sig64 = kp
        .sign_ieee_p1363_sha256(&auth_token)
        .expect("IEEE P1363 signature");
    assert_eq!(sig64.len(), 64);

    let pub_key = EcdsaPublicKey::from_point(&kp.uncompressed_sec1_public_key()).unwrap();
    pub_key
        .verify_raw_ieee_p1363_sha256(&auth_token, &sig64)
        .expect("signature must verify with public key");

    let qr_sess = QuickShareQrSession::generate().expect("QuickShareQrSession");
    assert!(qr_sess.url.starts_with("https://quickshare.google/qrcode#key="));

    let pke = proto::encode_sharing_paired_key_encryption_with_qr(
        &[0xAAu8; 72],
        &[0xBBu8; 6],
        Some(&sig64),
    );
    match proto::decode_sharing_frame(&pke).unwrap() {
        DecodedSharingFrame::PairedKeyEncryption { qr_handshake_data } => {
            assert_eq!(qr_handshake_data.as_deref(), Some(sig64.as_slice()));
        }
        other => panic!("unexpected frame {other:?}"),
    }
}

#[test]
fn google_oauth_pkce_json_import_dpapi_store_and_loopback_exchange() {
    let root = scratch_dir("oauth");
    let client_json = r#"{
        "installed": {
            "client_id": "123456-test.apps.googleusercontent.com",
            "client_secret": "GOCSPX-super-secret-value-999"
        }
    }"#;
    let cfg = parse_google_client_secret_json(client_json).expect("parse installed json");
    assert_eq!(cfg.client_id, "123456-test.apps.googleusercontent.com");
    assert_eq!(cfg.client_secret, "GOCSPX-super-secret-value-999");

    let challenge = pkce_code_challenge("test_verifier_string_12345").unwrap();
    assert_eq!(challenge.len(), 43);

    // Local mock OAuth2 + UserInfo HTTP server
    let mock = TcpListener::bind("127.0.0.1:0").unwrap();
    let mock_port = mock.local_addr().unwrap().port();
    let mock_stop = Arc::new(AtomicBool::new(false));
    let mock_stop_bg = Arc::clone(&mock_stop);
    let _ = mock.set_nonblocking(true);
    let mock_handle = thread::spawn(move || {
        while !mock_stop_bg.load(Ordering::Acquire) {
            match mock.accept() {
                Ok((mut s, _)) => {
                    let _ = s.set_nonblocking(false);
                    let mut buf = [0u8; 4096];
                    let n = s.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first = req.lines().next().unwrap_or("");
                    let body = if first.contains("/token") {
                        if req.contains("grant_type=refresh_token") {
                            r#"{"access_token":"refreshed_tok_789","expires_in":3600}"#
                        } else {
                            r#"{"access_token":"init_tok_123","refresh_token":"super_refresh_secret_456","expires_in":3600}"#
                        }
                    } else if first.contains("/userinfo") {
                        r#"{"sub":"sub-1","email":"tester@gmail.com","name":"Lok PC"}"#
                    } else {
                        "{}"
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = s.write_all(resp.as_bytes());
                }
                Err(_) => thread::sleep(Duration::from_millis(20)),
            }
        }
    });

    let store_path = root.join("google_account.json");
    let mut store = GoogleAccountStore::load_from(store_path.clone());
    store.set_client_config(cfg).expect("save client config");

    let endpoints = GoogleOAuthEndpoints {
        auth_url: format!("http://127.0.0.1:{mock_port}/auth"),
        token_url: format!("http://127.0.0.1:{mock_port}/token"),
        userinfo_url: format!("http://127.0.0.1:{mock_port}/userinfo"),
        revoke_url: format!("http://127.0.0.1:{mock_port}/revoke"),
    };
    let cancel = AtomicBool::new(false);
    let profile = store
        .login_with_browser(
            &endpoints,
            |auth_url| {
                // Simulate browser following redirect_uri with code + state
                let query = auth_url.split_once('?').unwrap().1;
                let mut redirect = String::new();
                let mut state = String::new();
                for kv in query.split('&') {
                    if let Some((k, v)) = kv.split_once('=') {
                        if k == "redirect_uri" {
                            redirect = supercopy::net_transfer::google_account::percent_decode(v);
                        } else if k == "state" {
                            state = supercopy::net_transfer::google_account::percent_decode(v);
                        }
                    }
                }
                let host_port = redirect
                    .trim_start_matches("http://")
                    .split('/')
                    .next()
                    .unwrap()
                    .to_owned();
                thread::spawn(move || {
                    let mut cb = TcpStream::connect(&host_port).unwrap();
                    let req = format!(
                        "GET /oauth/callback?code=auth_code_ok&state={state} HTTP/1.1\r\nHost: {host_port}\r\nConnection: close\r\n\r\n"
                    );
                    cb.write_all(req.as_bytes()).unwrap();
                    let mut out = String::new();
                    let _ = cb.read_to_string(&mut out);
                    assert!(out.starts_with("HTTP/1.1 200"));
                });
                Ok(())
            },
            &cancel,
        )
        .expect("OAuth PKCE loopback login");
    assert_eq!(profile.email, "tester@gmail.com");
    assert_eq!(profile.name, "Lok PC");

    // Verify DPAPI encryption on disk (no plaintext refresh_token or client_secret!)
    let raw_disk = fs::read_to_string(&store_path).unwrap();
    assert!(!raw_disk.contains("super_refresh_secret_456"), "refresh_token must be DPAPI encrypted");
    assert!(!raw_disk.contains("GOCSPX-super-secret-value-999"), "client_secret must be DPAPI encrypted");

    // Reload from disk and verify automatic refresh via DPAPI-decrypted refresh_token
    let mut reloaded = GoogleAccountStore::load_from(store_path);
    assert!(reloaded.is_signed_in());
    let tok = reloaded.valid_access_token(&endpoints).expect("refresh access token");
    assert_eq!(tok, "refreshed_tok_789");

    reloaded.sign_out(&endpoints).expect("sign out");
    assert!(!reloaded.is_signed_in());

    mock_stop.store(true, Ordering::Release);
    let _ = mock_handle.join();
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn google_drive_resumable_upload_list_and_non_overwriting_download() {
    let root = scratch_dir("gdrive");
    let src_file = root.join("photo.png");
    let recv_dir = root.join("recv");
    let payload: Vec<u8> = (0..180_000u32).map(|i| (i % 251) as u8).collect();
    fs::write(&src_file, &payload).unwrap();

    let uploaded_store: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
    let up_bg = Arc::clone(&uploaded_store);
    let mock = TcpListener::bind("127.0.0.1:0").unwrap();
    let mock_port = mock.local_addr().unwrap().port();
    let mock_stop = Arc::new(AtomicBool::new(false));
    let mock_stop_bg = Arc::clone(&mock_stop);
    let _ = mock.set_nonblocking(true);

    let mock_handle = thread::spawn(move || {
        while !mock_stop_bg.load(Ordering::Acquire) {
            match mock.accept() {
                Ok((mut s, _)) => {
                    let _ = s.set_nonblocking(false);
                    let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
                    let mut raw = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let header_end;
                    loop {
                        let n = s.read(&mut tmp).unwrap_or(0);
                        if n == 0 {
                            header_end = raw.len();
                            break;
                        }
                        raw.extend_from_slice(&tmp[..n]);
                        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = pos + 4;
                            break;
                        }
                    }
                    let hdr_str = String::from_utf8_lossy(&raw[..header_end]).into_owned();
                    let content_len: usize = hdr_str
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    let mut body = raw[header_end..].to_vec();
                    while body.len() < content_len {
                        let n = s.read(&mut tmp).unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        body.extend_from_slice(&tmp[..n]);
                    }
                    let first = hdr_str.lines().next().unwrap_or("");
                    if first.starts_with("POST /upload/drive/v3/files") {
                        let loc = format!("http://127.0.0.1:{mock_port}/upload_session/u1");
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nLocation: {loc}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        );
                        let _ = s.write_all(resp.as_bytes());
                    } else if first.starts_with("PUT /upload_session/u1") {
                        up_bg.lock().unwrap().extend_from_slice(&body);
                        let json = r#"{"id":"file-abc","name":"photo.png","size":"180000","webViewLink":"https://drive.google.com/file/d/file-abc/view"}"#;
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            json.len(),
                            json
                        );
                        let _ = s.write_all(resp.as_bytes());
                    } else if first.starts_with("GET /drive/v3/files/file-abc?alt=media") {
                        let data = up_bg.lock().unwrap().clone();
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            data.len()
                        );
                        let _ = s.write_all(resp.as_bytes());
                        let _ = s.write_all(&data);
                    } else if first.starts_with("GET /drive/v3/files") && first.contains("in%20parents") {
                        let json = r#"{"files":[{"id":"file-abc","name":"photo.png","mimeType":"image/png","size":"180000","modifiedTime":"2026-12-23T00:00:00Z","webViewLink":"https://drive.google.com/file/d/file-abc/view"}]}"#;
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            json.len(),
                            json
                        );
                        let _ = s.write_all(resp.as_bytes());
                    } else if first.starts_with("GET /drive/v3/files") {
                        let json = r#"{"files":[{"id":"folder-sc-1","name":"SuperCopy"}]}"#;
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            json.len(),
                            json
                        );
                        let _ = s.write_all(resp.as_bytes());
                    } else {
                        let _ = s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    }
                }
                Err(_) => thread::sleep(Duration::from_millis(20)),
            }
        }
    });

    let ep = GoogleDriveEndpoints {
        api_base: format!("http://127.0.0.1:{mock_port}"),
    };
    let cancel = AtomicBool::new(false);
    let fid = ensure_supercopy_folder(&ep, "tok_ok", "SuperCopy").expect("ensure folder");
    assert_eq!(fid, "folder-sc-1");

    let uploaded = upload_files_resumable(
        &ep,
        "tok_ok",
        &fid,
        std::slice::from_ref(&src_file),
        |_, _, _| {},
        &cancel,
    )
    .expect("resumable upload");
    assert_eq!(uploaded.len(), 1);
    assert_eq!(uploaded[0].id, "file-abc");
    assert_eq!(*uploaded_store.lock().unwrap(), payload);

    let list = list_supercopy_files(&ep, "tok_ok", &fid, 20).expect("list files");
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].name, "photo.png");

    // Download twice -> must never overwrite (`photo.png` and `photo (1).png`)
    let p1 = download_file_safe(&ep, "tok_ok", &list[0], &recv_dir, |_, _, _| {}, &cancel)
        .expect("download 1");
    let p2 = download_file_safe(&ep, "tok_ok", &list[0], &recv_dir, |_, _, _| {}, &cancel)
        .expect("download 2");
    assert_eq!(p1.file_name().unwrap(), "photo.png");
    assert_eq!(p2.file_name().unwrap(), "photo (1).png");
    assert_eq!(fs::read(&p1).unwrap(), payload);
    assert_eq!(fs::read(&p2).unwrap(), payload);

    mock_stop.store(true, Ordering::Release);
    let _ = mock_handle.join();
    let _ = fs::remove_dir_all(&root);
}
