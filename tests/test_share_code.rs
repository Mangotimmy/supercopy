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
            .any(|e| matches!(e, ShareCodeEvent::ConnectedWaitingForFiles))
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
            .any(|e| matches!(e, ShareCodeEvent::SenderPeerConnected)),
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
