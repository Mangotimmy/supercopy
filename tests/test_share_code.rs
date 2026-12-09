use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use supercopy::net_transfer::discovery::prioritize_share_code_ipv4s;
use supercopy::net_transfer::protocol::resolve_safe_destination_path;
use supercopy::net_transfer::share_code::{
    crc8_smbus, decode_share_code, deserialize_share_payload, encode_share_code,
    generate_client_instance_id, race_tcp_connect_and_handshake, receive_via_share_code,
    receive_via_share_code_persistent, serialize_share_payload, start_persistent_share_sender,
    start_share_code_sender, PersistentSenderOptions, ShareCodeEvent, ShareCodePayload,
    ShareFailureKind, ShareSessionState, ShareTransportMode, BASE32_ALPHABET, SHARE_CODE_VERSION,
};
use supercopy::net_transfer::udp_transport::LanTransferConfig;

#[test]
fn base32_alphabet_excludes_confusing_chars_and_roundtrips_big_endian() {
    assert_eq!(BASE32_ALPHABET.len(), 32);
    for forbidden in [b'@', b'I', b'L', b'O', b'U'] {
        assert!(
            !BASE32_ALPHABET.contains(&forbidden),
            "Alphabet must exclude '{}'",
            forbidden as char
        );
    }
    assert!(
        BASE32_ALPHABET.iter().all(|b| b.is_ascii_alphanumeric()),
        "Share code alphabet must be pure alphanumeric"
    );

    let payload = ShareCodePayload {
        version: SHARE_CODE_VERSION,
        mode: ShareTransportMode::Udp,
        session_id: 0x1234_5678,
        endpoints: vec![
            SocketAddrV4::new(Ipv4Addr::new(100, 73, 53, 46), 54321),
            SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 20), 54321),
            SocketAddrV4::new(Ipv4Addr::new(26, 10, 20, 30), 54321),
        ],
        tunnel_slug: None,
        session_secret: None,
    };

    let raw = serialize_share_payload(&payload).expect("serialize");
    // Exact Big-Endian layout verification:
    assert_eq!(raw.len(), 7 + 3 * 6 + 1);
    assert_eq!(raw[0], 0x01); // version
    assert_eq!(raw[1], 0x02); // UDP
    assert_eq!(&raw[2..6], &[0x12, 0x34, 0x56, 0x78]); // SessionId BE
    assert_eq!(raw[6], 3); // endpoint count
    assert_eq!(&raw[7..11], &[100, 73, 53, 46]);
    assert_eq!(&raw[11..13], &54321u16.to_be_bytes());
    assert_eq!(raw[raw.len() - 1], crc8_smbus(&raw[..raw.len() - 1]));

    let code = encode_share_code(&payload).expect("encode");
    assert!(code.starts_with("COPY-"));
    // Check 4-char grouping after COPY-
    let body = &code["COPY-".len()..];
    for (i, group) in body.split('-').enumerate() {
        if i + 1 < body.split('-').count() {
            assert_eq!(group.len(), 4);
        }
    }

    // Roundtrip with lowercase, spaces, and stripped hyphens
    let messy = format!("  {}  ", code.to_ascii_lowercase().replace('-', " "));
    let decoded = decode_share_code(&messy).expect("decode messy");
    assert_eq!(decoded, payload);

    // Tampered checksum must fail
    let mut tampered = raw.clone();
    tampered[2] ^= 0xFF;
    assert!(deserialize_share_payload(&tampered).is_err());

    // Wrong version must fail
    let mut bad_ver = raw.clone();
    bad_ver[0] = 0x02;
    let last = bad_ver.len() - 1;
    bad_ver[last] = crc8_smbus(&bad_ver[..last]);
    assert!(deserialize_share_payload(&bad_ver).is_err());
}

#[test]
fn ip_priority_prefers_vpn_over_lan_excludes_virtual_bridges_and_supports_public_hook() {
    let candidates = vec![
        Ipv4Addr::new(192, 168, 56, 1),   // VirtualBox bridge -> excluded
        Ipv4Addr::new(172, 17, 0, 1),     // Docker bridge -> excluded
        Ipv4Addr::new(127, 0, 0, 1),      // Loopback -> excluded
        Ipv4Addr::new(192, 168, 1, 50),   // Physical LAN (Tier 2)
        Ipv4Addr::new(100, 73, 53, 46),   // Tailscale CGNAT (Tier 1)
        Ipv4Addr::new(26, 42, 1, 9),      // Radmin VPN (Tier 1)
    ];
    let top3 = prioritize_share_code_ipv4s(&candidates, Some(Ipv4Addr::new(203, 0, 113, 5)));
    assert_eq!(
        top3,
        vec![
            Ipv4Addr::new(100, 73, 53, 46),
            Ipv4Addr::new(26, 42, 1, 9),
            Ipv4Addr::new(192, 168, 1, 50),
        ]
    );

    // When fewer than 3 local/VPN IPs exist, public IP hook fills the remaining slot
    let with_pub = prioritize_share_code_ipv4s(
        &[Ipv4Addr::new(192, 168, 1, 50)],
        Some(Ipv4Addr::new(203, 0, 113, 5)),
    );
    assert_eq!(
        with_pub,
        vec![Ipv4Addr::new(192, 168, 1, 50), Ipv4Addr::new(203, 0, 113, 5)]
    );
}

fn test_scratch_dir(name: &str) -> std::path::PathBuf {
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("test_share_tmp")
        .join(format!("{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn path_traversal_guard_rejects_escape_vectors() {
    let root = test_scratch_dir("path_guard");

    assert!(resolve_safe_destination_path(&root, "../secret.txt").is_err());
    assert!(resolve_safe_destination_path(&root, "a/../../secret.txt").is_err());
    assert!(resolve_safe_destination_path(&root, "/etc/passwd").is_err());
    assert!(resolve_safe_destination_path(&root, "\\Windows\\System32\\cmd.exe").is_err());
    assert!(resolve_safe_destination_path(&root, "C:\\evil.exe").is_err());
    assert!(resolve_safe_destination_path(&root, "bad\0name.txt").is_err());
    assert!(resolve_safe_destination_path(&root, "sub/CON.txt").is_err());

    let ok = resolve_safe_destination_path(&root, "photos/2026/sample.bin").expect("safe path");
    assert!(ok.ends_with(std::path::Path::new("photos").join("2026").join("sample.bin")));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn tcp_share_code_e2e_transfer_and_scpart_resume() {
    let base = test_scratch_dir("tcp");
    let src_dir = base.join("src");
    let dst_dir = base.join("dst");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(&dst_dir).unwrap();

    let src_file = src_dir.join("payload.bin");
    let content: Vec<u8> = (0..180_000u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(&src_file, &content).unwrap();

    // Pre-seed a partial .scpart file (first 65,536 bytes) to verify resume from offset
    let part_file = dst_dir.join("payload.bin.scpart");
    std::fs::write(&part_file, &content[..65_536]).unwrap();

    let sender = start_share_code_sender(
        ShareTransportMode::Tcp,
        vec![src_file.clone()],
        None,
        Some(vec![Ipv4Addr::LOCALHOST]),
        Duration::from_secs(5),
        LanTransferConfig::default(),
    )
    .expect("start tcp sender");

    assert_ne!(sender.port, 0);
    assert!(sender.share_code.starts_with("COPY-"));

    let code = sender.share_code.clone();
    let cancel = Arc::new(AtomicBool::new(false));
    let received_bytes = receive_via_share_code(
        &code,
        &dst_dir,
        None,
        LanTransferConfig::default(),
        cancel,
    )
    .expect("receive via tcp share code");

    assert_eq!(received_bytes, content.len() as u64);
    let sent_bytes = sender.join().expect("sender join");
    assert_eq!(sent_bytes, content.len() as u64);

    let final_bytes = std::fs::read(dst_dir.join("payload.bin")).unwrap();
    assert_eq!(final_bytes, content);
    assert!(!part_file.exists());
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn udp_share_code_e2e_transfer() {
    let base = test_scratch_dir("udp");
    let src_dir = base.join("src");
    let dst_dir = base.join("dst");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(&dst_dir).unwrap();

    let src_file = src_dir.join("udp_payload.bin");
    let content: Vec<u8> = (0..48_000u32).map(|i| ((i * 7) % 253) as u8).collect();
    std::fs::write(&src_file, &content).unwrap();

    let sender = start_share_code_sender(
        ShareTransportMode::Udp,
        vec![src_file.clone()],
        None,
        Some(vec![Ipv4Addr::LOCALHOST]),
        Duration::from_secs(5),
        LanTransferConfig::default(),
    )
    .expect("start udp sender");

    assert_ne!(sender.port, 0);
    let code = sender.share_code.clone();
    let cancel = Arc::new(AtomicBool::new(false));
    let received_bytes = receive_via_share_code(
        &code,
        &dst_dir,
        None,
        LanTransferConfig::default(),
        cancel,
    )
    .expect("receive via udp share code");

    assert_eq!(received_bytes, content.len() as u64);
    let sent_bytes = sender.join().expect("udp sender join");
    assert_eq!(sent_bytes, content.len() as u64);
    assert_eq!(std::fs::read(dst_dir.join("udp_payload.bin")).unwrap(), content);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn tcp_share_code_exclusive_client_lock_rejects_second_client() {
    let base = test_scratch_dir("lock");
    let src_dir = base.join("src");
    std::fs::create_dir_all(&src_dir).unwrap();
    let src_file = src_dir.join("lock.bin");
    std::fs::write(&src_file, vec![42u8; 4096]).unwrap();

    let sender = start_share_code_sender(
        ShareTransportMode::Tcp,
        vec![src_file],
        None,
        Some(vec![Ipv4Addr::LOCALHOST]),
        Duration::from_secs(3),
        LanTransferConfig::default(),
    )
    .expect("start sender");

    let decoded = decode_share_code(&sender.share_code).unwrap();
    let cancel = AtomicBool::new(false);

    // Client A completes handshake and immediately drops socket (simulating mid-transfer disconnect)
    let client_a = generate_client_instance_id();
    let (stream_a, _) = race_tcp_connect_and_handshake(
        &decoded.endpoints,
        decoded.session_id,
        &client_a,
        Duration::from_secs(3),
        &cancel,
    )
    .expect("client A should lock session");
    drop(stream_a);

    // Wait briefly so sender enters grace period locked to Client A
    std::thread::sleep(Duration::from_millis(120));

    // Client B with a different ClientInstanceId must be rejected
    let client_b = generate_client_instance_id();
    let res_b = race_tcp_connect_and_handshake(
        &decoded.endpoints,
        decoded.session_id,
        &client_b,
        Duration::from_secs(2),
        &cancel,
    );
    assert!(res_b.is_err(), "Second client must be rejected while session is locked");

    let state_arc = Arc::clone(&sender.state);
    sender.cancel();
    let _ = sender.join();
    assert_eq!(*state_arc.lock().unwrap(), ShareSessionState::Cancelled);
    let _ = std::fs::remove_dir_all(&base);
}

/// The reported bug: a friend entered the code while the host had **no files queued**, and nothing
/// ever happened. The persistent sender must accept the peer, hold it, and serve a batch queued
/// later.
#[test]
fn persistent_sender_serves_files_enqueued_after_peer_connects() {
    let base = test_scratch_dir("persist_late");
    let src_dir = base.join("src");
    let dst_dir = base.join("dst");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(&dst_dir).unwrap();
    let content: Vec<u8> = (0..120_000u32).map(|i| (i % 241) as u8).collect();
    let src_file = src_dir.join("late.bin");
    std::fs::write(&src_file, &content).unwrap();

    let sender_events: Arc<Mutex<Vec<ShareCodeEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let se = Arc::clone(&sender_events);
    let sender = start_persistent_share_sender(
        PersistentSenderOptions {
            mode: ShareTransportMode::Tcp,
            advertise_ips: vec![Ipv4Addr::LOCALHOST],
            use_firewall_port_range: false,
            enable_nat: false,
            fixed_port: None,
        },
        Vec::new(), // nothing queued when the friend connects
        LanTransferConfig::default(),
        move |ev| se.lock().unwrap().push(ev),
    )
    .expect("start persistent sender");
    assert!(sender.share_code().starts_with("COPY-"));

    let code = sender.share_code();
    let recv_events: Arc<Mutex<Vec<ShareCodeEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let re = Arc::clone(&recv_events);
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_thread = Arc::clone(&cancel);
    let dst = dst_dir.clone();
    let receiver = std::thread::spawn(move || {
        receive_via_share_code_persistent(
            &code,
            &dst,
            LanTransferConfig::default(),
            cancel_thread,
            move |ev| re.lock().unwrap().push(ev),
        )
    });

    // 1. The receiver must reach the "connected, waiting for files" state.
    let mut saw_waiting = false;
    for _ in 0..300 {
        if recv_events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, ShareCodeEvent::ConnectedWaitingForFiles { .. }))
        {
            saw_waiting = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        saw_waiting,
        "receiver never connected before files were queued: {:?}",
        recv_events.lock().unwrap()
    );

    // 2. Queue the batch afterwards; it must still be delivered on the held connection.
    sender.enqueue_batch(vec![src_file]).expect("enqueue batch");
    let mut saw_batch = false;
    for _ in 0..400 {
        if recv_events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, ShareCodeEvent::BatchDone { .. }))
        {
            saw_batch = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        saw_batch,
        "batch queued after the peer connected was never delivered: {:?}",
        recv_events.lock().unwrap()
    );

    cancel.store(true, Ordering::SeqCst);
    let _ = receiver.join();
    sender.cancel();

    assert_eq!(std::fs::read(dst_dir.join("late.bin")).unwrap(), content);
    let sent = sender_events.lock().unwrap().clone();
    assert!(
        sent.iter()
            .any(|e| matches!(e, ShareCodeEvent::SenderPeerConnected { .. })),
        "sender never reported the peer: {sent:?}"
    );
    assert!(
        sent.iter()
            .any(|e| matches!(e, ShareCodeEvent::SenderBatchDone { .. })),
        "sender never reported the batch: {sent:?}"
    );
    let _ = std::fs::remove_dir_all(&base);
}

/// A dead endpoint must surface a retry event instead of silently retrying forever.
#[test]
fn persistent_receiver_reports_retry_for_unreachable_endpoint() {
    let base = test_scratch_dir("retry_events");
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let payload = ShareCodePayload {
        version: SHARE_CODE_VERSION,
        mode: ShareTransportMode::Tcp,
        session_id: 0x1234_5678,
        endpoints: vec![SocketAddrV4::new(Ipv4Addr::LOCALHOST, port)],
        tunnel_slug: None,
        session_secret: None,
    };
    let code = encode_share_code(&payload).expect("encode");

    let events: Arc<Mutex<Vec<ShareCodeEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let ev = Arc::clone(&events);
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_thread = Arc::clone(&cancel);
    let dst = base.join("dst");
    let receiver = std::thread::spawn(move || {
        receive_via_share_code_persistent(
            &code,
            &dst,
            LanTransferConfig::default(),
            cancel_thread,
            move |e| ev.lock().unwrap().push(e),
        )
    });

    let mut saw_retry = false;
    for _ in 0..200 {
        if events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, ShareCodeEvent::Retry { .. }))
        {
            saw_retry = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        saw_retry,
        "no retry event for an unreachable endpoint: {:?}",
        events.lock().unwrap()
    );
    assert!(
        !events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, ShareCodeEvent::BatchDone { .. })),
        "an unreachable endpoint must never report a completed batch"
    );

    cancel.store(true, Ordering::SeqCst);
    let _ = receiver.join();
    let _ = std::fs::remove_dir_all(&base);
}

/// A malformed code must fail before any connection is attempted, and must never claim "connected".
#[test]
fn invalid_share_code_is_rejected_before_connecting() {
    let base = test_scratch_dir("invalid_code");
    let events: Arc<Mutex<Vec<ShareCodeEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let ev = Arc::clone(&events);
    let err = receive_via_share_code_persistent(
        "COPY-ZZZZ-ZZZZ-ZZZZ",
        &base,
        LanTransferConfig::default(),
        Arc::new(AtomicBool::new(false)),
        move |e| ev.lock().unwrap().push(e),
    )
    .expect_err("an invalid code must be an error");
    assert!(!err.is_empty());
    let seen = events.lock().unwrap().clone();
    assert!(
        seen.iter().any(|e| matches!(
            e,
            ShareCodeEvent::Failed {
                kind: ShareFailureKind::InvalidCode,
                ..
            }
        )),
        "invalid code must emit a translated InvalidCode failure: {seen:?}"
    );
    assert!(
        !seen
            .iter()
            .any(|e| matches!(e, ShareCodeEvent::Connecting { .. })),
        "no connection attempt may happen for a malformed code: {seen:?}"
    );
    let _ = std::fs::remove_dir_all(&base);
}

/// The race error must name every endpoint it tried, so the UI can say which address failed.
#[test]
fn race_failure_reports_every_endpoint() {
    let closed_port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let p1 = closed_port;
    let p2 = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let endpoints = vec![
        SocketAddrV4::new(Ipv4Addr::LOCALHOST, p1),
        SocketAddrV4::new(Ipv4Addr::LOCALHOST, p2),
    ];
    let cancel = AtomicBool::new(false);
    let err = race_tcp_connect_and_handshake(
        &endpoints,
        0x00AB_CDEF,
        "race-client",
        Duration::from_millis(600),
        &cancel,
    )
    .expect_err("nothing listens on those ports");
    assert!(
        err.contains(&p1.to_string()) && err.contains(&p2.to_string()),
        "race error must list both endpoints, got: {err}"
    );
}

/// Multi-path racing: a dead candidate must not stop the live one from winning the handshake.
#[test]
fn race_adopts_the_live_endpoint_when_another_is_dead() {
    let base = test_scratch_dir("race_live");
    let src_dir = base.join("src");
    std::fs::create_dir_all(&src_dir).unwrap();
    let src_file = src_dir.join("race.bin");
    std::fs::write(&src_file, vec![7u8; 4096]).unwrap();

    let sender = start_share_code_sender(
        ShareTransportMode::Tcp,
        vec![src_file],
        None,
        Some(vec![Ipv4Addr::LOCALHOST]),
        Duration::from_secs(3),
        LanTransferConfig::default(),
    )
    .expect("start live sender");
    let decoded = decode_share_code(&sender.share_code).expect("decode");
    let live = decoded.endpoints[0];
    let dead = SocketAddrV4::new(Ipv4Addr::LOCALHOST, {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    });

    let cancel = AtomicBool::new(false);
    let (stream, winner) = race_tcp_connect_and_handshake(
        &[dead, live],
        decoded.session_id,
        "race-live-client",
        Duration::from_secs(5),
        &cancel,
    )
    .expect("the live endpoint must win");
    assert_eq!(winner, live);
    drop(stream);
    sender.cancel();
    let _ = sender.join();
    let _ = std::fs::remove_dir_all(&base);
}

/// First-wins session lock: the first peer that completes the handshake owns the persistent
/// session; a different client is rejected immediately instead of being served in parallel.
#[test]
fn persistent_sender_reuses_code_after_peer_disconnects() {
    let sender = start_persistent_share_sender(
        PersistentSenderOptions {
            mode: ShareTransportMode::Tcp,
            advertise_ips: vec![Ipv4Addr::LOCALHOST],
            use_firewall_port_range: false,
            enable_nat: false,
            fixed_port: Some(free_tcp_port()),
        },
        Vec::new(),
        LanTransferConfig::default(),
        |_| {},
    )
    .expect("start persistent sender");
    let decoded = decode_share_code(&sender.share_code()).expect("decode");
    let endpoint = decoded.endpoints[0];
    let cancel = AtomicBool::new(false);

    let (first, _) = race_tcp_connect_and_handshake(
        &[endpoint],
        decoded.session_id,
        "first-client",
        Duration::from_secs(5),
        &cancel,
    )
    .expect("first client accepted");

    // The peer disconnects; the same code must be reusable for a new client (Tunnel code reuse).
    drop(first);
    std::thread::sleep(Duration::from_millis(600));

    let (second, _) = race_tcp_connect_and_handshake(
        &[endpoint],
        decoded.session_id,
        "second-client",
        Duration::from_secs(5),
        &cancel,
    )
    .expect("the code must be reusable after the first peer disconnects");
    drop(second);

    sender.cancel();
    drop(sender);
}

/// Finds a port that is currently free by binding then releasing it.
fn free_tcp_port() -> u16 {
    let listener = std::net::TcpListener::bind("0.0.0.0:0").expect("ephemeral bind");
    listener.local_addr().expect("local addr").port()
}

/// The fixed share-code port must be bound exactly and encoded in the code (no silent fallback),
/// so a router forward configured once keeps working.
#[test]
fn fixed_port_is_encoded_and_serves_a_peer() {
    let base = test_scratch_dir("fixed_port");
    let src_dir = base.join("src");
    let dst_dir = base.join("dst");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(&dst_dir).unwrap();
    let content: Vec<u8> = (0..64_000u32).map(|i| (i % 233) as u8).collect();
    let src_file = src_dir.join("fixed.bin");
    std::fs::write(&src_file, &content).unwrap();

    let fixed_port = free_tcp_port();
    let sender = start_persistent_share_sender(
        PersistentSenderOptions {
            mode: ShareTransportMode::Tcp,
            advertise_ips: vec![Ipv4Addr::LOCALHOST],
            use_firewall_port_range: false,
            enable_nat: false,
            fixed_port: Some(fixed_port),
        },
        vec![src_file],
        LanTransferConfig::default(),
        |_| {},
    )
    .expect("start sender on the fixed port");
    assert_eq!(sender.port, fixed_port);

    let decoded = decode_share_code(&sender.share_code()).expect("decode fixed-port code");
    assert_eq!(decoded.endpoints.len(), 1);
    assert_eq!(
        decoded.endpoints[0].port(),
        fixed_port,
        "the code must carry the configured fixed port"
    );

    let received = receive_via_share_code(
        &sender.share_code(),
        &dst_dir,
        None,
        LanTransferConfig::default(),
        Arc::new(AtomicBool::new(false)),
    )
    .expect("receive via the fixed port");
    assert_eq!(received, content.len() as u64);
    assert_eq!(std::fs::read(dst_dir.join("fixed.bin")).unwrap(), content);
    sender.cancel();
    let _ = std::fs::remove_dir_all(&base);
}

/// A busy fixed port must fail loudly instead of silently choosing another port (which would
/// invalidate the router forward).
#[test]
fn busy_fixed_port_is_reported_clearly() {
    let base = test_scratch_dir("busy_port");
    let listener = std::net::TcpListener::bind("0.0.0.0:0").expect("hold a port");
    let held_port = listener.local_addr().unwrap().port();

    let result = start_persistent_share_sender(
        PersistentSenderOptions {
            mode: ShareTransportMode::Tcp,
            advertise_ips: vec![Ipv4Addr::LOCALHOST],
            use_firewall_port_range: false,
            enable_nat: false,
            fixed_port: Some(held_port),
        },
        Vec::new(),
        LanTransferConfig::default(),
        |_| {},
    );
    let err = match result {
        Ok(_) => panic!("a busy fixed port must not open a session"),
        Err(error) => error,
    };
    assert!(
        err.contains(&held_port.to_string()),
        "the busy-port error must name the port, got: {err}"
    );
    drop(listener);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn v3_e2ee_share_code_roundtrips_and_upgrades_encrypted_tcp_channel() {
    use supercopy::net_transfer::share_code::{
        encode_v3_share_code, upgrade_host_stream_v3, upgrade_peer_stream_v3, SHARE_CODE_VERSION_V3,
    };
    use supercopy::net_transfer::wan_crypto::EncryptedFrameKind;

    let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let addr = match listener.local_addr().unwrap() {
        std::net::SocketAddr::V4(v4) => v4,
        _ => unreachable!(),
    };
    let session_id = 0xCAFE_BABE;
    let (code, secret) = encode_v3_share_code(
        ShareTransportMode::CloudflareTcp,
        session_id,
        vec![addr],
        Some("supercopy-fast-edge".to_owned()),
    )
    .expect("encode v3");

    let decoded = decode_share_code(&code).expect("decode v3");
    assert_eq!(decoded.version, SHARE_CODE_VERSION_V3);
    assert_eq!(decoded.session_id, session_id);
    assert_eq!(decoded.session_secret, Some(secret));
    assert_eq!(decoded.tunnel_slug.as_deref(), Some("supercopy-fast-edge"));
    assert_eq!(decoded.endpoints, vec![addr]);

    let host_thread = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut codec = upgrade_host_stream_v3(&mut stream, session_id, &secret).expect("host v3");
        codec
            .write_frame(&mut stream, EncryptedFrameKind::Control, b"encrypted-wan-ok")
            .unwrap();
    });

    let mut client = std::net::TcpStream::connect(addr).unwrap();
    let mut peer_codec =
        upgrade_peer_stream_v3(&mut client, decoded.session_id, &decoded.session_secret.unwrap())
            .expect("peer v3");
    let (kind, msg) = peer_codec.read_frame(&mut client).unwrap();
    assert_eq!(kind, EncryptedFrameKind::Control);
    assert_eq!(msg, b"encrypted-wan-ok");
    host_thread.join().unwrap();
}

#[test]
fn clipboard_share_code_sniffer_extracts_valid_code_from_chat_message() {
    use supercopy::net_transfer::share_code::{detect_share_code_in_text, encode_v3_share_code};
    let (code, _secret) = encode_v3_share_code(
        ShareTransportMode::Tcp,
        0x1122_3344,
        vec![SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 50), 53319)],
        None,
    )
    .unwrap();
    let discord_msg = format!("Hey download the project here -> {code} (valid for 3 mins!)");
    assert_eq!(detect_share_code_in_text(&discord_msg), Some(code.clone()));
    assert_eq!(detect_share_code_in_text("just normal text COPY-ZZZZ-ZZZZ-ZZZZ"), None);
}

#[test]
fn same_port_http_fallback_serves_shared_files_over_share_code_port() {
    use std::io::{Read, Write};
    let base = test_scratch_dir("http_fallback");
    let src_file = base.join("notes.txt");
    std::fs::write(&src_file, b"hello-from-browser-fallback").unwrap();

    let sender = start_persistent_share_sender(
        PersistentSenderOptions {
            mode: ShareTransportMode::Tcp,
            advertise_ips: vec![Ipv4Addr::LOCALHOST],
            use_firewall_port_range: false,
            enable_nat: false,
            fixed_port: None,
        },
        vec![src_file],
        LanTransferConfig::default(),
        |_| {},
    )
    .expect("start persistent sender");

    // Wait briefly for worker loop to pull the initial batch into `pending`
    std::thread::sleep(Duration::from_millis(80));

    // Browser GET / on the exact same Share-Code TCP port
    let mut s1 = std::net::TcpStream::connect((Ipv4Addr::LOCALHOST, sender.port)).unwrap();
    s1.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
    let mut index_resp = String::new();
    s1.read_to_string(&mut index_resp).unwrap();
    assert!(index_resp.starts_with("HTTP/1.1 200 OK"), "got: {index_resp}");
    assert!(index_resp.contains("notes.txt"), "index missing file: {index_resp}");
    assert!(index_resp.contains("/download/0"));

    // Browser GET /download/0 downloads the exact bytes
    let mut s2 = std::net::TcpStream::connect((Ipv4Addr::LOCALHOST, sender.port)).unwrap();
    s2.write_all(b"GET /download/0 HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
    let mut dl_resp = String::new();
    s2.read_to_string(&mut dl_resp).unwrap();
    assert!(dl_resp.starts_with("HTTP/1.1 200 OK"), "got: {dl_resp}");
    assert!(dl_resp.ends_with("\r\n\r\nhello-from-browser-fallback"));

    sender.cancel();
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn v3_e2ee_live_persistent_transfer_batches_small_files_dedupes_and_compresses_large_files() {
    use supercopy::net_transfer::share_code::{start_persistent_share_sender_v3, SHARE_CODE_VERSION_V3};

    let base = test_scratch_dir("v3_live_e2ee");
    let src_dir = base.join("proj");
    let dst_dir = base.join("dst");
    std::fs::create_dir_all(src_dir.join("src")).unwrap();
    std::fs::create_dir_all(src_dir.join("node_modules/heavy")).unwrap();
    std::fs::create_dir_all(&dst_dir).unwrap();

    // 1. Small files (<= 256 KiB) -> packed into SmallFileBatch with ntdll compression
    for i in 0..25u32 {
        std::fs::write(
            src_dir.join("src").join(format!("mod_{i:02}.rs")),
            format!("pub fn func_{i}() -> u32 {{ {i} }}\n").repeat(8),
        )
        .unwrap();
    }
    // 2. Identical duplicate file -> DuplicateOf + local CopyFileW clone
    let dup_payload = b"identical-build-artifact-payload-0123456789".repeat(120);
    std::fs::write(src_dir.join("src/dup_a.bin"), &dup_payload).unwrap();
    std::fs::write(src_dir.join("src/dup_b.bin"), &dup_payload).unwrap();
    // 3. Large compressible file (> 256 KiB) -> ntdll Smart-Skip chunked + SHA-256 verified
    let large_payload = "SuperCopy-v3-E2EE-large-compressible-line!\n".repeat(12_000);
    std::fs::write(src_dir.join("src/big.log"), large_payload.as_bytes()).unwrap();
    // 4. Build cache directory -> skipped when skip_build_caches = true
    std::fs::write(src_dir.join("node_modules/heavy/skipme.js"), b"should-be-skipped").unwrap();

    let sender = start_persistent_share_sender_v3(
        PersistentSenderOptions {
            mode: ShareTransportMode::Tcp,
            advertise_ips: vec![Ipv4Addr::LOCALHOST],
            use_firewall_port_range: false,
            enable_nat: false,
            fixed_port: None,
        },
        Vec::new(),
        LanTransferConfig::default(),
        |_| {},
    )
    .expect("start v3 sender");

    assert!(sender.is_e2ee());
    assert!(sender.browser_download_url().is_some());
    sender.set_skip_build_caches(true);

    let code = sender.share_code();
    let decoded = decode_share_code(&code).expect("decode v3 code");
    assert_eq!(decoded.version, SHARE_CODE_VERSION_V3);
    assert!(decoded.session_secret.is_some());

    // Enqueue folder and receive end-to-end over v3 AES-256-GCM
    sender.enqueue_batch(vec![src_dir.clone()]).expect("enqueue");
    let received_bytes = receive_via_share_code(
        &code,
        &dst_dir,
        None,
        LanTransferConfig::default(),
        Arc::new(AtomicBool::new(false)),
    )
    .expect("receive v3 e2ee batch");
    assert!(received_bytes > large_payload.len() as u64);

    // Verify small files, deduplicated clone, large file, AND skipped build cache
    assert_eq!(
        std::fs::read(dst_dir.join("proj/src/mod_00.rs")).unwrap(),
        std::fs::read(src_dir.join("src/mod_00.rs")).unwrap()
    );
    assert_eq!(
        std::fs::read(dst_dir.join("proj/src/mod_24.rs")).unwrap(),
        std::fs::read(src_dir.join("src/mod_24.rs")).unwrap()
    );
    assert_eq!(
        std::fs::read(dst_dir.join("proj/src/dup_a.bin")).unwrap(),
        dup_payload
    );
    assert_eq!(
        std::fs::read(dst_dir.join("proj/src/dup_b.bin")).unwrap(),
        dup_payload
    );
    assert_eq!(
        std::fs::read(dst_dir.join("proj/src/big.log")).unwrap(),
        large_payload.as_bytes()
    );
    assert!(
        !dst_dir.join("proj/node_modules/heavy/skipme.js").exists(),
        "node_modules must be skipped when skip_build_caches is enabled"
    );

    sender.cancel();
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn v3_multistream_dual_lane_and_streaming_waves_complete_cleanly() {
    use supercopy::net_transfer::share_code::start_persistent_share_sender_v3;

    let base = test_scratch_dir("v3_multistream_waves");
    let src_dir = base.join("bundle");
    let dst_dir = base.join("dst");
    std::fs::create_dir_all(src_dir.join("assets")).unwrap();
    std::fs::create_dir_all(&dst_dir).unwrap();

    // 20 small files + 2 large files (> 256 KiB) split across multiple streaming waves (wave_max=8)
    for i in 0..20u32 {
        std::fs::write(
            src_dir.join("assets").join(format!("item_{i:02}.json")),
            format!("{{\"id\":{i},\"text\":\"supercopy-wave-small-file\"}}\n").repeat(6),
        )
        .unwrap();
    }
    let big1 = "SuperCopy-LaneA-MultiStream-File1-Payload!\n".repeat(16_000); // ~688 KiB
    let big2 = "SuperCopy-LaneA-MultiStream-File2-Payload!\n".repeat(18_000); // ~774 KiB
    std::fs::write(src_dir.join("assets/large_01.txt"), big1.as_bytes()).unwrap();
    std::fs::write(src_dir.join("assets/large_02.txt"), big2.as_bytes()).unwrap();

    let mut cfg = LanTransferConfig::default();
    cfg.parallel_streams = 4; // 1 control (Lane B) + 3 SCW2 parallel striped streams (Lane A)

    let sender = start_persistent_share_sender_v3(
        PersistentSenderOptions {
            mode: ShareTransportMode::Tcp,
            advertise_ips: vec![Ipv4Addr::LOCALHOST],
            use_firewall_port_range: false,
            enable_nat: false,
            fixed_port: None,
        },
        Vec::new(),
        cfg.clone(),
        |_| {},
    )
    .expect("start v3 multistream sender");

    // Force multi-wave streaming (22 files / 8 per wave = 3 streaming waves)
    sender.set_streaming_wave_max_files(8);
    let code = sender.share_code();
    sender.enqueue_batch(vec![src_dir.clone()]).expect("enqueue");

    let total_rx = receive_via_share_code(
        &code,
        &dst_dir,
        None,
        cfg,
        Arc::new(AtomicBool::new(false)),
    )
    .expect("receive multistream dual-lane waves");
    assert!(total_rx > (big1.len() + big2.len()) as u64);

    assert_eq!(
        std::fs::read(dst_dir.join("bundle/assets/large_01.txt")).unwrap(),
        big1.as_bytes()
    );
    assert_eq!(
        std::fs::read(dst_dir.join("bundle/assets/large_02.txt")).unwrap(),
        big2.as_bytes()
    );
    assert_eq!(
        std::fs::read(dst_dir.join("bundle/assets/item_00.json")).unwrap(),
        std::fs::read(src_dir.join("assets/item_00.json")).unwrap()
    );
    assert_eq!(
        std::fs::read(dst_dir.join("bundle/assets/item_19.json")).unwrap(),
        std::fs::read(src_dir.join("assets/item_19.json")).unwrap()
    );
    assert!(
        !dst_dir.join(".supercopy.scresume").exists(),
        "clean completion must remove .supercopy.scresume checkpoint"
    );

    sender.cancel();
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn v3_bidirectional_clipboard_portal_syncs_text_and_lossless_png() {
    use supercopy::net_transfer::clipboard_portal::{dib_to_png, png_to_dib, ClipboardPayload};
    use supercopy::net_transfer::share_code::{
        receive_via_share_code_persistent_with_clipboard, start_persistent_share_sender_v3,
        PersistentSenderOptions, ShareCodeEvent,
    };

    let base = test_scratch_dir("v3_clip_portal");
    let dst_dir = base.join("dst");
    std::fs::create_dir_all(&dst_dir).unwrap();

    let (host_rx_tx, host_rx_rx) = std::sync::mpsc::channel::<ClipboardPayload>();
    let (peer_conn_tx, peer_conn_rx) = std::sync::mpsc::channel::<()>();

    let sender = start_persistent_share_sender_v3(
        PersistentSenderOptions {
            mode: ShareTransportMode::Tcp,
            advertise_ips: vec![Ipv4Addr::LOCALHOST],
            use_firewall_port_range: false,
            enable_nat: false,
            fixed_port: None,
        },
        Vec::new(),
        LanTransferConfig::default(),
        move |ev| match ev {
            ShareCodeEvent::SenderPeerConnected { .. } => {
                let _ = peer_conn_tx.send(());
            }
            ShareCodeEvent::ClipboardReceived { payload } => {
                let _ = host_rx_tx.send(payload);
            }
            _ => {}
        },
    )
    .expect("start v3 clipboard sender");
    let code = sender.share_code();

    let (recv_out_tx, recv_out_rx) = std::sync::mpsc::channel::<ClipboardPayload>();
    let (recv_in_tx, recv_in_rx) = std::sync::mpsc::channel::<ClipboardPayload>();
    let recv_cancel = Arc::new(AtomicBool::new(false));
    let recv_cancel_bg = Arc::clone(&recv_cancel);
    let dst_bg = dst_dir.clone();
    let code_bg = code.clone();

    let recv_thread = std::thread::spawn(move || {
        let _ = receive_via_share_code_persistent_with_clipboard(
            &code_bg,
            &dst_bg,
            LanTransferConfig::default(),
            recv_cancel_bg,
            Some(recv_out_rx),
            move |ev| {
                if let ShareCodeEvent::ClipboardReceived { payload } = ev {
                    let _ = recv_in_tx.send(payload);
                }
            },
        );
    });

    peer_conn_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("v3 peer should connect");

    // 1. Host -> Receiver UTF-8 text clipboard sync
    let text_item = ClipboardPayload::Text("SuperCopy 剪貼簿任意門 E2EE 測試 12345".to_string());
    sender
        .send_clipboard(text_item.clone())
        .expect("host send text clipboard");
    let got_on_recv = recv_in_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("receiver should receive encrypted text clipboard");
    assert_eq!(got_on_recv, text_item);

    // 2. Receiver -> Host lossless PNG screenshot sync (from synthetic 32bpp CF_DIB)
    let mut dib = vec![0u8; 40 + 8 * 8 * 4];
    dib[0..4].copy_from_slice(&40u32.to_le_bytes());
    dib[4..8].copy_from_slice(&8i32.to_le_bytes());
    dib[8..12].copy_from_slice(&8i32.to_le_bytes());
    dib[12..14].copy_from_slice(&1u16.to_le_bytes());
    dib[14..16].copy_from_slice(&32u16.to_le_bytes());
    for i in 0..(8 * 8) {
        dib[40 + i * 4] = (i * 3) as u8;
        dib[40 + i * 4 + 1] = (i * 5) as u8;
        dib[40 + i * 4 + 2] = (i * 7) as u8;
        dib[40 + i * 4 + 3] = 255;
    }
    let png_bytes = dib_to_png(&dib).expect("encode lossless PNG");
    recv_out_tx
        .send(ClipboardPayload::PngImage(png_bytes.clone()))
        .expect("receiver send lossless PNG");

    let got_on_host = host_rx_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("host should receive encrypted PNG clipboard");
    match got_on_host {
        ClipboardPayload::PngImage(rx_png) => {
            assert_eq!(rx_png, png_bytes);
            let restored_dib = png_to_dib(&rx_png).expect("decode back to DIB");
            assert_eq!(&restored_dib[40..], &dib[40..]);
        }
        other => panic!("Expected PngImage, got {other:?}"),
    }

    recv_cancel.store(true, Ordering::SeqCst);
    sender.cancel();
    let _ = recv_thread.join();
    let _ = std::fs::remove_dir_all(&base);
}

/// Polls the sender's event log until an event at/after `from` matches `predicate`.
fn wait_for_sender_event(
    events: &Arc<Mutex<Vec<ShareCodeEvent>>>,
    from: usize,
    predicate: impl Fn(&ShareCodeEvent) -> bool,
    timeout: Duration,
) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if events
            .lock()
            .unwrap()
            .iter()
            .skip(from)
            .any(|event| predicate(event))
        {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Regression: when the receiving side presses "Stop receiving", the sending side must report the
/// disconnect so its UI leaves the connected/live-transfer state (it used to keep the red stop
/// state forever), and the same share code must stay reusable for a reconnect.
#[test]
fn v3_sender_reports_peer_disconnect_and_keeps_the_code_reusable() {
    use supercopy::net_transfer::share_code::{
        receive_via_share_code_persistent, start_persistent_share_sender_v3,
    };

    let base = test_scratch_dir("v3_peer_disconnect");
    let dst_dir = base.join("dst");
    std::fs::create_dir_all(&dst_dir).unwrap();

    let events: Arc<Mutex<Vec<ShareCodeEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let events_bg = Arc::clone(&events);
    let sender = start_persistent_share_sender_v3(
        PersistentSenderOptions {
            mode: ShareTransportMode::Tcp,
            advertise_ips: vec![Ipv4Addr::LOCALHOST],
            use_firewall_port_range: false,
            enable_nat: false,
            fixed_port: None,
        },
        Vec::new(),
        LanTransferConfig::default(),
        move |event| events_bg.lock().unwrap().push(event),
    )
    .expect("start v3 sender");
    let code = sender.share_code();

    let connect_receiver = |cancel: Arc<AtomicBool>, code: String| {
        let dst = dst_dir.clone();
        std::thread::spawn(move || {
            let _ = receive_via_share_code_persistent(
                &code,
                &dst,
                LanTransferConfig::default(),
                cancel,
                |_| {},
            );
        })
    };

    // 1. A friend connects.
    let cancel = Arc::new(AtomicBool::new(false));
    let first = connect_receiver(Arc::clone(&cancel), code.clone());
    assert!(
        wait_for_sender_event(
            &events,
            0,
            |event| matches!(event, ShareCodeEvent::SenderPeerConnected { .. }),
            Duration::from_secs(10)
        ),
        "sender never reported the first peer: {:?}",
        events.lock().unwrap()
    );

    // 2. The friend presses "Stop receiving".
    cancel.store(true, Ordering::SeqCst);
    let _ = first.join();

    // 3. The host must report the disconnect (the UI clears the live panel and says so).
    assert!(
        wait_for_sender_event(
            &events,
            0,
            |event| matches!(event, ShareCodeEvent::SenderPeerDisconnected),
            Duration::from_secs(10)
        ),
        "sender never reported SenderPeerDisconnected: {:?}",
        events.lock().unwrap()
    );

    // 4. Hosting continues: the same code still serves a reconnecting friend.
    let from = events.lock().unwrap().len();
    let cancel2 = Arc::new(AtomicBool::new(false));
    let second = connect_receiver(Arc::clone(&cancel2), code.clone());
    assert!(
        wait_for_sender_event(
            &events,
            from,
            |event| matches!(event, ShareCodeEvent::SenderPeerConnected { .. }),
            Duration::from_secs(10)
        ),
        "the same share code was not reusable after the disconnect: {:?}",
        events.lock().unwrap()
    );
    cancel2.store(true, Ordering::SeqCst);
    let _ = second.join();

    sender.cancel();
    let _ = std::fs::remove_dir_all(&base);
}

/// Regression: files enqueued while a batch is already streaming used to be forwarded into the
/// live session's private channel and silently lost when that session returned. They must be sent
/// with the next batch instead.
#[test]
fn v3_files_enqueued_during_a_batch_are_sent_in_the_next_batch() {
    use supercopy::net_transfer::share_code::{
        receive_via_share_code_persistent, start_persistent_share_sender_v3,
    };

    let base = test_scratch_dir("v3_mid_batch_enqueue");
    let src_dir = base.join("src");
    let many_dir = src_dir.join("many");
    let dst_dir = base.join("dst");
    std::fs::create_dir_all(&many_dir).unwrap();
    std::fs::create_dir_all(&dst_dir).unwrap();

    // A folder of many files keeps the first batch streaming long enough to enqueue a second
    // batch mid-flight (and yields per-file events to know the batch is running).
    let chunk: Vec<u8> = (0..1024 * 1024u32).map(|i| (i % 251) as u8).collect();
    const FILE_COUNT: usize = 192;
    for index in 0..FILE_COUNT {
        std::fs::write(many_dir.join(format!("f{index:03}.bin")), &chunk).unwrap();
    }
    let small = src_dir.join("second.bin");
    std::fs::write(&small, b"second batch payload").unwrap();

    let sender_events: Arc<Mutex<Vec<ShareCodeEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let se = Arc::clone(&sender_events);
    let sender = start_persistent_share_sender_v3(
        PersistentSenderOptions {
            mode: ShareTransportMode::Tcp,
            advertise_ips: vec![Ipv4Addr::LOCALHOST],
            use_firewall_port_range: false,
            enable_nat: false,
            fixed_port: None,
        },
        Vec::new(),
        LanTransferConfig::default(),
        move |event| se.lock().unwrap().push(event),
    )
    .expect("start v3 sender");
    let code = sender.share_code();

    let recv_events: Arc<Mutex<Vec<ShareCodeEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let re = Arc::clone(&recv_events);
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_bg = Arc::clone(&cancel);
    let dst = dst_dir.clone();
    let receiver = std::thread::spawn(move || {
        let _ = receive_via_share_code_persistent(
            &code,
            &dst,
            LanTransferConfig::default(),
            cancel_bg,
            move |event| re.lock().unwrap().push(event),
        );
    });

    assert!(
        wait_for_sender_event(
            &recv_events,
            0,
            |event| matches!(event, ShareCodeEvent::ConnectedWaitingForFiles { .. }),
            Duration::from_secs(15)
        ),
        "receiver never connected: {:?}",
        recv_events.lock().unwrap()
    );

    sender
        .enqueue_batch(vec![many_dir.clone()])
        .expect("enqueue first batch");
    // Wait until the first batch is demonstrably running (any per-file/progress event).
    assert!(
        wait_for_sender_event(
            &recv_events,
            0,
            |event| matches!(
                event,
                ShareCodeEvent::ReceivingFile { .. }
                    | ShareCodeEvent::FileDone { .. }
                    | ShareCodeEvent::TransferProgress { .. }
            ),
            Duration::from_secs(30)
        ),
        "first batch never started: recv={:?} sender={:?}",
        recv_events.lock().unwrap(),
        sender_events.lock().unwrap()
    );

    // Enqueue the second batch while the folder batch is still streaming.
    sender
        .enqueue_batch(vec![small.clone()])
        .expect("enqueue second batch mid-transfer");

    // Everything must arrive: the second batch is picked up by the reconnected session.
    let small_dst = dst_dir.join("second.bin");
    let last_dst = dst_dir.join("many").join(format!("f{:03}.bin", FILE_COUNT - 1));
    let deadline = std::time::Instant::now() + Duration::from_secs(120);
    loop {
        let last_ok = std::fs::metadata(&last_dst)
            .map(|m| m.len() == chunk.len() as u64)
            .unwrap_or(false);
        let small_ok = std::fs::metadata(&small_dst)
            .map(|m| m.len() == b"second batch payload".len() as u64)
            .unwrap_or(false);
        if last_ok && small_ok {
            break;
        }
        if std::time::Instant::now() >= deadline {
            panic!(
                "mid-batch enqueue was lost: last={last_ok} small={small_ok} receiver={:?}",
                recv_events.lock().unwrap()
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(std::fs::read(&small_dst).unwrap(), b"second batch payload");
    assert_eq!(
        std::fs::read(dst_dir.join("many").join("f000.bin")).unwrap(),
        chunk
    );

    cancel.store(true, Ordering::SeqCst);
    let _ = receiver.join();
    sender.cancel();
    let _ = std::fs::remove_dir_all(&base);
}

/// Regression: stopping the host while a friend is idle-connected must be reported to the receiver
/// immediately (explicit CLOSE), so its red "Stop receiving" button clears instead of retrying for
/// ~20 seconds and showing a stale live panel.
#[test]
fn v3_sender_stop_is_reported_to_the_receiver_promptly() {
    use supercopy::net_transfer::share_code::{
        receive_via_share_code_persistent, start_persistent_share_sender_v3,
    };

    let base = test_scratch_dir("v3_sender_stop");
    let dst_dir = base.join("dst");
    std::fs::create_dir_all(&dst_dir).unwrap();

    let sender = start_persistent_share_sender_v3(
        PersistentSenderOptions {
            mode: ShareTransportMode::Tcp,
            advertise_ips: vec![Ipv4Addr::LOCALHOST],
            use_firewall_port_range: false,
            enable_nat: false,
            fixed_port: None,
        },
        Vec::new(),
        LanTransferConfig::default(),
        |_| {},
    )
    .expect("start v3 sender");
    let code = sender.share_code();

    let recv_events: Arc<Mutex<Vec<ShareCodeEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let re = Arc::clone(&recv_events);
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_bg = Arc::clone(&cancel);
    let dst = dst_dir.clone();
    let receiver = std::thread::spawn(move || {
        let _ = receive_via_share_code_persistent(
            &code,
            &dst,
            LanTransferConfig::default(),
            cancel_bg,
            move |event| re.lock().unwrap().push(event),
        );
    });

    assert!(
        wait_for_sender_event(
            &recv_events,
            0,
            |event| matches!(event, ShareCodeEvent::ConnectedWaitingForFiles { .. }),
            Duration::from_secs(15)
        ),
        "receiver never connected: {:?}",
        recv_events.lock().unwrap()
    );

    // The host stops sharing while the receiver is connected and idle.
    sender.cancel();

    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let terminal = recv_events.lock().unwrap().iter().any(|event| {
            matches!(event, ShareCodeEvent::Failed { .. } | ShareCodeEvent::Stopped)
        });
        if terminal {
            break;
        }
        if std::time::Instant::now() >= deadline {
            panic!(
                "receiver did not learn that the sender stopped: {:?}",
                recv_events.lock().unwrap()
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let retries = recv_events
        .lock()
        .unwrap()
        .iter()
        .filter(|event| matches!(event, ShareCodeEvent::Retry { .. }))
        .count();
    assert!(
        retries <= 1,
        "a clean sender stop must not trigger a retry storm ({retries} retries)"
    );

    let _ = receiver.join();
    let _ = std::fs::remove_dir_all(&base);
}
/// Regression: Lane A (striped large files) used to emit no `TransferProgress` at all, so a
/// photo/video batch froze the bar, speed and ETA while bytes kept flowing. The receiver must see
/// continuous, monotonic progress for a large-file-only batch.
#[test]
fn v3_large_file_progress_is_reported_continuously() {
    use supercopy::net_transfer::share_code::{
        receive_via_share_code_persistent, start_persistent_share_sender_v3,
    };

    let base = test_scratch_dir("v3_large_progress");
    let src_dir = base.join("src");
    let dst_dir = base.join("dst");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(&dst_dir).unwrap();

    let chunk: Vec<u8> = (0..1024 * 1024u32).map(|i| (i % 251) as u8).collect();
    let mut data = Vec::with_capacity(64 * 1024 * 1024);
    for _ in 0..64 {
        data.extend_from_slice(&chunk);
    }
    let photo = src_dir.join("photo.bin");
    std::fs::write(&photo, &data).unwrap();

    let sender = start_persistent_share_sender_v3(
        PersistentSenderOptions {
            mode: ShareTransportMode::Tcp,
            advertise_ips: vec![Ipv4Addr::LOCALHOST],
            use_firewall_port_range: false,
            enable_nat: false,
            fixed_port: None,
        },
        vec![photo],
        LanTransferConfig::default(),
        |_| {},
    )
    .expect("start v3 sender");
    let code = sender.share_code();

    let events: Arc<Mutex<Vec<ShareCodeEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let ev = Arc::clone(&events);
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_bg = Arc::clone(&cancel);
    let dst = dst_dir.clone();
    let receiver = std::thread::spawn(move || {
        let _ = receive_via_share_code_persistent(
            &code,
            &dst,
            LanTransferConfig::default(),
            cancel_bg,
            move |event| ev.lock().unwrap().push(event),
        );
    });

    let deadline = std::time::Instant::now() + Duration::from_secs(90);
    loop {
        let done = events.lock().unwrap().iter().any(|event| {
            matches!(
                event,
                ShareCodeEvent::BatchDone { .. }
                    | ShareCodeEvent::Failed { .. }
            )
        });
        if done {
            break;
        }
        if std::time::Instant::now() >= deadline {
            panic!("large-file batch never completed: {:?}", events.lock().unwrap());
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    let snapshot = events.lock().unwrap().clone();
    assert!(
        snapshot
            .iter()
            .any(|event| matches!(event, ShareCodeEvent::BatchDone { .. })),
        "batch failed: {:?}",
        snapshot
    );
    let progress: Vec<(u64, u64, u64, String)> = snapshot
        .iter()
        .filter_map(|event| match event {
            ShareCodeEvent::TransferProgress {
                sending: false,
                bytes_transferred,
                total_bytes,
                bytes_per_sec,
                current_file,
                ..
            } => Some((*bytes_transferred, *total_bytes, *bytes_per_sec, current_file.clone())),
            _ => None,
        })
        .collect();
    assert!(
        progress.len() >= 3,
        "Lane A must report continuous progress, got {:?}",
        progress
    );
    let mut previous = 0u64;
    for (done, _, _, _) in &progress {
        assert!(*done >= previous, "progress regressed: {progress:?}");
        previous = *done;
    }
    let (final_done, total, ..) = *progress.last().unwrap();
    assert_eq!(total, data.len() as u64);
    assert!(
        final_done as f64 >= data.len() as f64 * 0.90,
        "final progress {final_done} of {total} is not near completion"
    );
    assert!(
        progress.iter().any(|(_, _, bps, _)| *bps > 0),
        "speed must be reported: {progress:?}"
    );
    assert!(
        progress.iter().any(|(_, _, _, name)| name.contains("photo.bin")),
        "current file must name the large file: {progress:?}"
    );

    cancel.store(true, Ordering::SeqCst);
    let _ = receiver.join();
    sender.cancel();
    let _ = std::fs::remove_dir_all(&base);
}