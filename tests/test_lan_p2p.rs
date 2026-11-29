use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use supercopy::net_transfer::engine::{
    LanEvent, LanTransferService, OfferDecision, TransferDirection, TransferSummary,
};
use supercopy::net_transfer::udp_transport::LanTransferConfig;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "supercopy_lan_p2p_{name}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn lan_transfer_emits_plan_progress_and_completion_ack() {
    let base = scratch("ack");
    let src_dir = base.join("src");
    let dst_dir = base.join("dst");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(&dst_dir).unwrap();
    let content: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    let src = src_dir.join("payload.bin");
    std::fs::write(&src, &content).unwrap();

    let cfg = LanTransferConfig {
        transport_mode: "tcp".to_string(),
        udp_fallback_tcp: true,
        require_pin: false,
        auto_accept_trusted: true,
        receive_confirm: "auto".to_string(),
        sha256_verify: true,
        resume_scpart: true,
        multicast_enable: false,
        ..LanTransferConfig::default()
    };
    let service = LanTransferService::start_with_config(0, 0, cfg);
    service.set_receive_dir(dst_dir.clone());
    let target = SocketAddrV4::new(Ipv4Addr::LOCALHOST, service.active_port());
    let transfer_id = service.send_files_to_peer(target, vec![src.clone()]);
    assert!(transfer_id > 0, "send must return a transfer id");

    let deadline = Instant::now() + Duration::from_secs(20);
    let mut plan = None;
    let mut progress_events = 0usize;
    let mut send_summary: Option<TransferSummary> = None;
    let mut receive_summary: Option<TransferSummary> = None;
    let mut failure = None;
    while Instant::now() < deadline {
        for event in service.drain_events() {
            match event {
                LanEvent::TransferPlan {
                    files, ..
                } => {
                    assert_eq!(files.len(), 1);
                    assert_eq!(files[0].size, content.len() as u64);
                    plan = Some(files.len());
                }
                LanEvent::FileProgress { file_bytes, .. } => {
                    if file_bytes > 0 {
                        progress_events += 1;
                    }
                }
                LanEvent::TransferCompleted {
                    direction, summary, ..
                } => match direction {
                    TransferDirection::Send => send_summary = Some(summary),
                    TransferDirection::Receive => receive_summary = Some(summary),
                },
                LanEvent::TransferFinished {
                    success: false,
                    message,
                    ..
                } => {
                    failure = Some(message);
                }
                _ => {}
            }
        }
        if send_summary.is_some() && receive_summary.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let plan = plan;
    assert!(plan.is_some(), "no TransferPlan event");
    assert!(progress_events > 0, "no positive FileProgress event");
    let send = send_summary.unwrap_or_else(|| panic!("no sender TransferCompleted: {failure:?}"));
    let receive =
        receive_summary.unwrap_or_else(|| panic!("no receiver TransferCompleted: {failure:?}"));
    assert!(send.success && receive.success);
    assert_eq!(receive.files_total, 1);
    assert_eq!(receive.files_ok, 1);
    assert_eq!(receive.bytes, content.len() as u64);
    assert!(receive.sha256_verified);
    assert_eq!(send.bytes, content.len() as u64);

    let received = dst_dir.join("payload.bin");
    let mut attempts = 0;
    while !received.exists() && attempts < 100 {
        std::thread::sleep(Duration::from_millis(25));
        attempts += 1;
    }
    assert_eq!(std::fs::read(&received).unwrap(), content);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn lan_folder_offer_marks_payload_is_dir() {
    let base = scratch("folder");
    let src_dir = base.join("src");
    let dst_dir = base.join("dst");
    let folder = src_dir.join("folder");
    std::fs::create_dir_all(folder.join("nested")).unwrap();
    std::fs::create_dir_all(&dst_dir).unwrap();
    std::fs::write(folder.join("nested").join("note.txt"), b"folder-data").unwrap();

    let cfg = LanTransferConfig {
        transport_mode: "tcp".to_string(),
        udp_fallback_tcp: true,
        require_pin: false,
        auto_accept_trusted: true,
        receive_confirm: "ask".to_string(),
        sha256_verify: true,
        resume_scpart: true,
        multicast_enable: false,
        ..LanTransferConfig::default()
    };
    let service = LanTransferService::start_with_config(0, 0, cfg);
    service.set_receive_dir(dst_dir.clone());
    let target = SocketAddrV4::new(Ipv4Addr::LOCALHOST, service.active_port());
    service.send_files_to_peer(target, vec![folder.clone()]);

    let deadline = Instant::now() + Duration::from_secs(20);
    let mut incoming_is_dir = None;
    let mut completed = 0usize;
    while Instant::now() < deadline {
        for event in service.drain_events() {
            match event {
                LanEvent::IncomingOffer {
                    session_token,
                    payload_is_dir,
                    ..
                } => {
                    incoming_is_dir = Some(payload_is_dir);
                    service.respond_to_offer(session_token, OfferDecision::Accept);
                }
                LanEvent::TransferCompleted { .. } => completed += 1,
                LanEvent::TransferFinished {
                    success: false,
                    message,
                    ..
                } => panic!("folder transfer failed: {message}"),
                _ => {}
            }
        }
        if completed >= 2 && incoming_is_dir.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(incoming_is_dir, Some(true));
    assert_eq!(completed, 2);
    let received = dst_dir.join("folder").join("nested").join("note.txt");
    assert_eq!(std::fs::read(received).unwrap(), b"folder-data");
    let _ = std::fs::remove_dir_all(&base);
}
