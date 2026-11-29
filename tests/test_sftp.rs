//! SFTP v3 protocol unit tests (no network) and an env-gated live test.
//!
//! Live test (never part of CI):
//! ```text
//! SUPERCOPY_SFTP_LIVE_HOST=100.73.53.46 SUPERCOPY_SFTP_LIVE_USER=mangoau \
//! cargo test --release --test test_sftp -- --ignored --nocapture live_sftp_v3_reference_nas
//! ```
//! The password may come from `SUPERCOPY_SFTP_LIVE_PASSWORD` or the saved site (DPAPI).

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

mod common;

use common::TestTempDir;
use supercopy::core::engine::{failure_details, CopyEngine};
use supercopy::core::path_utils::is_remote_url;
use supercopy::core::relay::{
    clear_injected_relay_legs, inject_relay_legs, RelayLegs,
};
use supercopy::core::remote::ssh::sftp::{
    decode_packet, encode_packet, parse_attributes, parse_longname, status_error, SftpAttrs,
    SftpClient, FX_FAILURE, FX_NO_SUCH_FILE, FX_OP_UNSUPPORTED, FX_PERMISSION_DENIED,
    FXP_STATUS, ATTR_ACMODTIME, ATTR_PERMISSIONS, ATTR_SIZE,
};
use supercopy::core::remote::ssh::wire;
use supercopy::core::remote::{RemoteEndpoint, SftpEntry};
use supercopy::core::state_machine::EngineState;
use supercopy::core::types::{CopyOptions, JobItem, JobKind, TransferMode};
use windows::Win32::Foundation::HANDLE;

#[test]
fn packet_framing_handles_split_and_hostile_input() {
    let frame = encode_packet(FXP_STATUS, &[0, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
    assert_eq!(frame[..4], (frame.len() as u32 - 4).to_be_bytes());
    let (kind, body, consumed) = decode_packet(&frame).unwrap().unwrap();
    assert_eq!(kind, FXP_STATUS);
    assert_eq!(consumed, frame.len());
    assert_eq!(body.len(), 10);

    // Byte-at-a-time arrival must not be mistaken for a complete frame.
    for split in 0..frame.len() {
        assert!(
            decode_packet(&frame[..split]).unwrap().is_none(),
            "split at {} must be incomplete",
            split
        );
    }
    // Two coalesced frames decode one at a time.
    let mut two = frame.clone();
    two.extend_from_slice(&frame);
    let first = decode_packet(&two).unwrap().unwrap();
    let second = decode_packet(&two[first.2..]).unwrap().unwrap();
    assert_eq!(first.0, second.0);

    // Hostile lengths: zero and oversized are rejected, truncated is merely incomplete.
    assert!(decode_packet(&[0, 0, 0, 0]).is_err());
    assert!(decode_packet(&[0xff, 0xff, 0xff, 0xff]).is_err());
    assert!(decode_packet(&[0, 0, 0, 10, 1]).unwrap().is_none());
}

#[test]
fn longname_fallback_parses_unix_listings() {
    let file = parse_longname("-rw-r--r-- 1 user group 1234 Jan  1 12:00 report.pdf");
    assert!(!file.is_directory && !file.is_symlink);
    assert_eq!(file.size, Some(1234));

    let dir = parse_longname("drwxr-xr-x 2 root wheel 4096 Dec 31 23:59 folder");
    assert!(dir.is_directory);
    assert_eq!(dir.size, Some(4096));

    let link = parse_longname("lrwxrwxrwx 1 root root 7 Jan  1 00:00 link -> target");
    assert!(link.is_symlink && !link.is_directory);

    assert_eq!(parse_longname(""), Default::default());
    assert_eq!(parse_longname("garbage").size, None);
}

#[test]
fn attributes_parse_all_v3_flag_combinations() {
    let mut bytes = Vec::new();
    wire::put_u32(
        &mut bytes,
        ATTR_SIZE | ATTR_PERMISSIONS | ATTR_ACMODTIME,
    );
    wire::put_u64(&mut bytes, 987_654_321);
    wire::put_u32(&mut bytes, 0o100644);
    wire::put_u32(&mut bytes, 100);
    wire::put_u32(&mut bytes, 200);
    let (attrs, consumed) = parse_attributes(&bytes).unwrap();
    assert_eq!(attrs.size, Some(987_654_321));
    assert_eq!(attrs.permissions, Some(0o100644));
    assert_eq!(attrs.atime, Some(100));
    assert_eq!(attrs.mtime, Some(200));
    assert_eq!(consumed, bytes.len());
    assert!(!attrs.is_directory());
    assert_eq!(attrs.mode(), 0o644);

    let mut dir_bytes = Vec::new();
    wire::put_u32(&mut dir_bytes, ATTR_PERMISSIONS);
    wire::put_u32(&mut dir_bytes, 0o040755);
    let (dir, _) = parse_attributes(&dir_bytes).unwrap();
    assert!(dir.is_directory());

    // Empty flags and truncated attribute blocks.
    assert_eq!(parse_attributes(&[0, 0, 0, 0]).unwrap().0, SftpAttrs::default());
    assert!(parse_attributes(&[0, 0, 0, 1]).is_err());
    assert!(parse_attributes(&[]).is_err());
}

/// A prompter that would trust anything: only used to prove *whether* the policy forwards it.
struct TrustAllPrompter;

impl supercopy::core::remote::ssh::HostKeyPrompter for TrustAllPrompter {
    fn decide(
        &mut self,
        _prompt: &supercopy::core::remote::ssh::HostKeyPrompt,
    ) -> supercopy::core::remote::ssh::HostKeyDecision {
        supercopy::core::remote::ssh::HostKeyDecision::TrustAndSave
    }
}

#[test]
fn site_host_key_policy_maps_into_sftp_options() {
    use supercopy::core::remote::ssh::sftp::sftp_options_from;
    use supercopy::core::remote::ssh::HostKeyPolicy;
    use supercopy::core::remote::FtpConnectOptions;

    // Default: ask (prompt) and do not read the user's ~/.ssh/known_hosts.
    let mut ftp = FtpConnectOptions::default();
    assert_eq!(ftp.host_key_policy, 0);
    assert!(!ftp.use_user_known_hosts);
    let ask = sftp_options_from(&ftp, Some(Box::new(TrustAllPrompter)));
    assert_eq!(ask.host_key_policy, HostKeyPolicy::Ask);
    assert!(ask.prompter.is_some(), "ask must forward the UI prompter");
    assert!(!ask.use_user_known_hosts);

    // Strict refuses unknown keys and never needs a prompt.
    ftp.host_key_policy = 2;
    ftp.use_user_known_hosts = true;
    let strict = sftp_options_from(&ftp, Some(Box::new(TrustAllPrompter)));
    assert_eq!(strict.host_key_policy, HostKeyPolicy::Strict);
    assert!(strict.prompter.is_none());
    assert!(strict.use_user_known_hosts);

    // Accept-new stores silently; the prompter must be dropped, not shown.
    ftp.host_key_policy = 1;
    let accept = sftp_options_from(&ftp, Some(Box::new(TrustAllPrompter)));
    assert_eq!(accept.host_key_policy, HostKeyPolicy::AcceptNew);
    assert!(accept.prompter.is_none());

    // Hand-edited JSON values are clamped back to the safe `ask` policy.
    ftp.host_key_policy = 99;
    assert_eq!(ftp.clone().sanitized().host_key_policy, 0);
}

#[test]
fn status_messages_are_honest_and_carry_no_credentials() {
    assert!(status_error(FX_NO_SUCH_FILE, "", "/home/alice/a.txt").contains("not found"));
    assert!(status_error(FX_PERMISSION_DENIED, "", "/a").contains("permission denied"));
    assert!(status_error(FX_OP_UNSUPPORTED, "", "/a").contains("not supported"));
    let failure = status_error(FX_FAILURE, "server says no\u{1b}", "/a");
    assert!(failure.contains("server says no"));
    assert!(!failure.contains('\u{1b}'), "control characters must be filtered");
    for message in [
        status_error(FX_NO_SUCH_FILE, "", "/a"),
        status_error(FX_FAILURE, "bad", "/a"),
    ] {
        assert!(!message.contains("secret"));
        assert!(!message.contains("hunter2"));
    }
}

#[test]
fn sftp_urls_parse_into_the_sftp_endpoint_and_are_remote() {
    match RemoteEndpoint::parse("sftp://alice:secret@nas.example.com/incoming/a.bin") {
        RemoteEndpoint::Sftp {
            host,
            port,
            user,
            pass,
            path,
        } => {
            assert_eq!(host, "nas.example.com");
            assert_eq!(port, 22);
            assert_eq!(user.as_deref(), Some("alice"));
            assert_eq!(pass.as_deref(), Some("secret"));
            assert_eq!(path, "/incoming/a.bin");
        }
        other => panic!("unexpected endpoint {other:?}"),
    }
    match RemoteEndpoint::parse("sftp://nas.example.com:2222/") {
        RemoteEndpoint::Sftp { port, path, .. } => {
            assert_eq!(port, 2222);
            assert_eq!(path, "/");
        }
        other => panic!("unexpected endpoint {other:?}"),
    }
    assert!(RemoteEndpoint::parse("sftp://h/x").is_remote());
    assert!(RemoteEndpoint::parse("sftp://h/x").is_sftp());
    assert!(
        RemoteEndpoint::parse("SFTP://h/x").is_sftp(),
        "scheme detection must be case-insensitive so an uppercase URL never reaches a local API"
    );
    assert!(!RemoteEndpoint::parse("C:\\local").is_remote());
    assert!(is_remote_url("sftp://h/x"));
    // The endpoint debug output contains credentials, but user-facing errors are masked.
    let masked = supercopy::core::remote::mask_url_password("sftp://alice:secret@h/x failed");
    assert!(!masked.contains("secret"));
    assert!(masked.contains("alice:***"));
}

/// Minimal successful relay legs for the engine routing test (no network).
struct OkLegs {
    log: Arc<Mutex<Vec<String>>>,
}

impl RelayLegs for OkLegs {
    fn download(
        &mut self,
        staging_path: &str,
        _cancel: &AtomicBool,
        _pause: Option<HANDLE>,
        progress: &mut dyn FnMut(u64),
    ) -> Result<u64, String> {
        self.log.lock().unwrap().push("download".to_string());
        let payload = b"sftp relay payload";
        std::fs::write(staging_path, payload).map_err(|error| error.to_string())?;
        progress(payload.len() as u64);
        Ok(payload.len() as u64)
    }
    fn upload(
        &mut self,
        staging_path: &str,
        _cancel: &AtomicBool,
        _pause: Option<HANDLE>,
        progress: &mut dyn FnMut(u64),
    ) -> Result<u64, String> {
        self.log.lock().unwrap().push("upload".to_string());
        let bytes = std::fs::read(staging_path).map_err(|error| error.to_string())?;
        progress(bytes.len() as u64);
        Ok(bytes.len() as u64)
    }
    fn delete_source(&mut self) -> Result<(), String> {
        self.log.lock().unwrap().push("delete-source".to_string());
        Ok(())
    }
}

#[test]
fn engine_routes_sftp_remote_to_remote_through_the_relay() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let factory_log = Arc::clone(&log);
    inject_relay_legs(Arc::new(move || {
        Box::new(OkLegs {
            log: Arc::clone(&factory_log),
        })
    }));
    let pairs = [
        (
            "sftp://alice:secret@source.invalid/in/a.bin",
            "ftp://bob:hunter2@destination.invalid/out/b.bin",
        ),
        (
            "ftp://alice:secret@source.invalid/in/a.bin",
            "sftp://bob:hunter2@destination.invalid/out/b.bin",
        ),
        (
            "sftp://alice:secret@source.invalid/in/a.bin",
            "webdavs://bob:hunter2@destination.invalid/out/b.bin",
        ),
        (
            "webdav://alice:secret@source.invalid/in/a.bin",
            "sftp://bob:hunter2@destination.invalid/out/b.bin",
        ),
    ];
    for (index, (source, destination)) in pairs.into_iter().enumerate() {
        let mut engine = CopyEngine::new();
        let item = JobItem {
            id: index as u64 + 1,
            source: source.to_string(),
            destination: destination.to_string(),
            size: 19,
            kind: JobKind::Copy,
            ..Default::default()
        };
        assert!(engine.start(&[item], &CopyOptions::default()));
        engine.wait();
        assert_eq!(
            engine.state(),
            EngineState::Completed,
            "{source} -> {destination}: {:?}",
            failure_details()
        );
    }
    clear_injected_relay_legs();
    assert_eq!(log.lock().unwrap().as_slice(), ["download", "upload", "download", "upload", "download", "upload", "download", "upload"]);
}

#[test]
fn directory_item_dispatches_without_touching_local_apis() {
    // An sftp:// directory must be treated as remote by the engine's routing decision. This is
    // the pure decision the engine uses before any Win32 call; the live test exercises the real
    // remote mkdir/rmdir path.
    let source = RemoteEndpoint::parse("sftp://u@example.invalid/remote/dir");
    let destination = RemoteEndpoint::parse("C:\\local\\dir");
    assert!(source.is_remote());
    assert!(!destination.is_remote());
    assert!(is_remote_url("sftp://u@example.invalid/remote/dir"));
}

#[test]
fn sftp_entry_shape_is_stable() {
    let entry = SftpEntry {
        name: "a.txt".to_string(),
        longname: "-rw-r--r-- 1 u g 3 Jan 1 00:00 a.txt".to_string(),
        is_directory: false,
        is_symlink: false,
        size: 3,
        mtime: 10,
    };
    assert_eq!(entry.size, 3);
    assert!(!entry.is_directory);
}

#[test]
fn local_file_apis_never_see_sftp_paths() {
    // The engine's safety invariant: `is_remote_url` catches every scheme before path_utils'
    // local normalisation is used.
    for url in [
        "sftp://u:p@h/a",
        "ftp://u:p@h/a",
        "ftps://u:p@h/a",
        "webdav://u:p@h/a",
        "webdavs://u:p@h/a",
    ] {
        assert!(is_remote_url(url), "{url}");
    }
    assert!(!is_remote_url("C:\\a\\b"));
    assert!(!is_remote_url("\\\\server\\share"));
}

/// Live SFTP v3 test: client operations plus engine download/upload through the real engine.
#[test]
#[ignore]
fn live_sftp_v3_reference_nas() {
    let host = std::env::var("SUPERCOPY_SFTP_LIVE_HOST").unwrap_or_default();
    if host.is_empty() {
        println!("LIVE: SUPERCOPY_SFTP_LIVE_HOST not set; skipped");
        return;
    }
    let port: u16 = std::env::var("SUPERCOPY_SFTP_LIVE_PORT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(22);
    let user = std::env::var("SUPERCOPY_SFTP_LIVE_USER").expect("SUPERCOPY_SFTP_LIVE_USER");
    let password = match std::env::var("SUPERCOPY_SFTP_LIVE_PASSWORD") {
        Ok(password) => Some(password),
        Err(_) => {
            use supercopy::core::remote::{decrypt_password, load_sites};
            load_sites()
                .into_iter()
                .find(|site| {
                    site.protocol == "sftp"
                        && site.host.eq_ignore_ascii_case(&host)
                        && site.port == port
                })
                .and_then(|site| decrypt_password(&site.encrypted_password).ok())
        }
    };
    let temp = TestTempDir::new("sftp_live");
    let known_hosts = temp.join("known_hosts");
    let options = supercopy::core::remote::ssh::SshOptions {
        host_key_policy: supercopy::core::remote::ssh::HostKeyPolicy::AcceptNew,
        known_hosts_path: Some(known_hosts.clone()),
        timeout_secs: 20,
        ..Default::default()
    };
    std::env::set_var("SUPERCOPY_SFTP_KNOWN_HOSTS", &known_hosts);

    let client = SftpClient::new().expect("client");
    let mut session = match client.connect_with_options(
        &host,
        port,
        &user,
        password.as_deref(),
        options,
    ) {
        Ok(session) => session,
        Err(error) => panic!("live SFTP connect to {host}:{port} failed: {error}"),
    };
    let home = session.home_directory().expect("home directory");
    println!(
        "LIVE: server={} version={} home={} hostkey={}",
        session.server_version_string(),
        session.server_version(),
        home,
        session.host_key_fingerprint()
    );
    let dir = format!("{}/supercopy-sftp-live-{}", home.trim_end_matches('/'), std::process::id());
    session.create_directory_all(&dir).expect("mkdir");
    let payload = b"SuperCopy SFTP v3 live payload\n\x00\x01\x02binary bytes";
    let local_dir = TestTempDir::new("sftp_live_files");
    let local_upload = local_dir.path().join("upload.bin");
    std::fs::write(&local_upload, payload).unwrap();
    let remote_file = format!("{dir}/upload.bin");
    let remote_renamed = format!("{dir}/renamed.bin");
    let uploaded = session
        .upload_file(local_upload.to_str().unwrap(), &remote_file, &AtomicBool::new(false))
        .expect("upload");
    assert_eq!(uploaded, payload.len() as u64);

    let entries = session.list_directory(&dir).expect("list");
    assert!(entries.iter().any(|entry| entry.name == "upload.bin"), "{entries:?}");
    let attrs = session.stat(&remote_file).expect("stat");
    assert_eq!(attrs.size, Some(payload.len() as u64));

    let local_download = local_dir.path().join("download.bin");
    let downloaded = session
        .download_file(&remote_file, local_download.to_str().unwrap(), &AtomicBool::new(false))
        .expect("download");
    assert_eq!(downloaded, payload.len() as u64);
    assert_eq!(std::fs::read(&local_download).unwrap(), payload);

    session.rename_file(&remote_file, &remote_renamed).expect("rename");
    assert!(session.lstat(&remote_file).is_err());
    session.remove_file(&remote_renamed).expect("remove");
    session.remove_directory(&dir).expect("rmdir");
    session.disconnect("live test done");

    // Engine round trip: SFTP -> local and local -> SFTP, with strict host-key checking against
    // the known_hosts entry written above by the TOFU connection.
    use supercopy::core::remote::remember_session_password;
    if let Some(password) = &password {
        remember_session_password(&host, port, &user, password);
    }
    let engine_dir = format!("{}/supercopy-sftp-engine-{}", home.trim_end_matches('/'), std::process::id());
    // Create the engine test directory with a fresh client session (the previous one closed).
    let mut setup = client.connect_with_options(&host, port, &user, password.as_deref(), {
        let mut options = supercopy::core::remote::ssh::SshOptions::default();
        options.host_key_policy = supercopy::core::remote::ssh::HostKeyPolicy::Strict;
        options.known_hosts_path = Some(known_hosts.clone());
        options.timeout_secs = 20;
        options
    }).expect("strict connect");
    setup.create_directory_all(&engine_dir).expect("mkdir engine dir");
    let engine_remote = format!("{engine_dir}/from_engine.bin");
    setup
        .upload_file(local_upload.to_str().unwrap(), &engine_remote, &AtomicBool::new(false))
        .expect("seed engine download source");
    drop(setup);

    let engine_local = local_dir.path().join("engine_download.bin");
    let engine_url = format!("sftp://{}@{}:{}{}", user, host, port, engine_remote);
    let item = JobItem {
        id: 1,
        source: engine_url.clone(),
        destination: engine_local.to_string_lossy().into_owned(),
        size: payload.len() as u64,
        kind: JobKind::Move,
        ..Default::default()
    };
    let mut engine = CopyEngine::new();
    assert!(engine.start(&[item], &CopyOptions::default()));
    engine.wait();
    assert_eq!(
        engine.state(),
        EngineState::Completed,
        "{:?}",
        failure_details()
    );
    assert_eq!(std::fs::read(&engine_local).unwrap(), payload);
    println!("LIVE: engine SFTP -> local OK");
    // Local -> SFTP through the engine, then verify the remote bytes with a fresh session.
    let engine_local_upload = local_dir.path().join("engine_upload.bin");
    std::fs::write(&engine_local_upload, payload).unwrap();
    let remote_from_local = format!("{engine_dir}/from_local.bin");
    let upload_url = format!("sftp://{}@{}:{}{}", user, host, port, remote_from_local);
    let upload_item = JobItem {
        id: 2,
        source: engine_local_upload.to_string_lossy().into_owned(),
        destination: upload_url,
        size: payload.len() as u64,
        kind: JobKind::Copy,
        ..Default::default()
    };
    let mut engine = CopyEngine::new();
    assert!(engine.start(&[upload_item], &CopyOptions::default()));
    engine.wait();
    assert_eq!(
        engine.state(),
        EngineState::Completed,
        "{:?}",
        failure_details()
    );
    println!("LIVE: engine local -> SFTP OK");

    let mut verify = client
        .connect_with_options(&host, port, &user, password.as_deref(), {
            let mut options = supercopy::core::remote::ssh::SshOptions::default();
            options.host_key_policy = supercopy::core::remote::ssh::HostKeyPolicy::Strict;
            options.known_hosts_path = Some(known_hosts.clone());
            options.timeout_secs = 20;
            options
        })
        .expect("verify connect");
    assert_eq!(verify.stat(&remote_from_local).expect("remote stat").size, Some(payload.len() as u64));
    assert!(
        verify.lstat(&engine_remote).is_err(),
        "a Move from SFTP must delete the remote source after the download"
    );
    let downloaded_back = local_dir.path().join("engine_upload_back.bin");
    verify
        .download_file(&remote_from_local, downloaded_back.to_str().unwrap(), &AtomicBool::new(false))
        .expect("download back");
    assert_eq!(std::fs::read(&downloaded_back).unwrap(), payload);

    // Delete mode through the engine: the SFTP source is removed by its transport, not Win32.
    let delete_remote = format!("{engine_dir}/to_delete.bin");
    verify
        .upload_file(local_upload.to_str().unwrap(), &delete_remote, &AtomicBool::new(false))
        .expect("seed delete file");
    let delete_item = JobItem {
        id: 3,
        source: format!("sftp://{}@{}:{}{}", user, host, port, delete_remote),
        destination: String::new(),
        size: payload.len() as u64,
        kind: JobKind::Copy,
        ..Default::default()
    };
    let mut delete_engine = CopyEngine::new();
    let delete_options = CopyOptions {
        transfer_mode: TransferMode::DeleteAll,
        ..Default::default()
    };
    assert!(delete_engine.start(&[delete_item], &delete_options));
    delete_engine.wait();
    assert_eq!(
        delete_engine.state(),
        EngineState::Completed,
        "{:?}",
        failure_details()
    );
    assert!(
        verify.lstat(&delete_remote).is_err(),
        "delete mode must remove the remote SFTP file"
    );
    println!("LIVE: engine SFTP delete mode OK");

    let _ = verify.remove_file(&remote_from_local);
    let _ = verify.remove_file(&engine_remote);
    let _ = verify.remove_directory(&engine_dir);
    verify.disconnect("live engine test done");
}

/// Live acceptance test for the fixed first-connection flow: with the default `ask` policy the
/// transport must call the prompter, save the key to `known_hosts`, and connect; the second
/// connection must be silent (no prompt). Opt-in like the other live test:
///
/// ```text
/// $env:SUPERCOPY_SFTP_LIVE_HOST='100.73.53.46'; $env:SUPERCOPY_SFTP_LIVE_USER='mangoau'
/// cargo test --release --test test_sftp -- --ignored live_sftp_ask_prompt_saves_the_key --nocapture
/// ```
#[test]
#[ignore]
fn live_sftp_ask_prompt_saves_the_key() {
    use supercopy::core::remote::ssh::{HostKeyDecision, HostKeyPrompt, HostKeyPrompter};
    use supercopy::core::remote::FtpConnectOptions;

    let host = std::env::var("SUPERCOPY_SFTP_LIVE_HOST").unwrap_or_default();
    if host.is_empty() {
        println!("LIVE: SUPERCOPY_SFTP_LIVE_HOST not set; skipped");
        return;
    }
    let port: u16 = std::env::var("SUPERCOPY_SFTP_LIVE_PORT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(22);
    let user = std::env::var("SUPERCOPY_SFTP_LIVE_USER").expect("SUPERCOPY_SFTP_LIVE_USER");
    let password = match std::env::var("SUPERCOPY_SFTP_LIVE_PASSWORD") {
        Ok(password) => Some(password),
        Err(_) => {
            use supercopy::core::remote::{decrypt_password, load_sites};
            load_sites()
                .into_iter()
                .find(|site| {
                    site.protocol == "sftp"
                        && site.host.eq_ignore_ascii_case(&host)
                        && site.port == port
                })
                .and_then(|site| decrypt_password(&site.encrypted_password).ok())
        }
    };

    let temp = TestTempDir::new("sftp_ask");
    let known_hosts = temp.join("known_hosts");
    std::env::set_var("SUPERCOPY_SFTP_KNOWN_HOSTS", &known_hosts);

    struct RecordingPrompter {
        seen: Arc<Mutex<Vec<String>>>,
        decision: HostKeyDecision,
    }
    impl HostKeyPrompter for RecordingPrompter {
        fn decide(&mut self, prompt: &HostKeyPrompt) -> HostKeyDecision {
            self.seen.lock().unwrap().push(format!(
                "{}:{} {} {}",
                prompt.host, prompt.port, prompt.key_type, prompt.fingerprint_sha256
            ));
            self.decision
        }
    }
    struct PanicPrompter;
    impl HostKeyPrompter for PanicPrompter {
        fn decide(&mut self, prompt: &HostKeyPrompt) -> HostKeyDecision {
            panic!("a saved host key must not prompt again: {prompt:?}");
        }
    }

    // Default site options: policy 0 (ask), no user known_hosts merge.
    let ftp = FtpConnectOptions::default();
    assert_eq!(ftp.host_key_policy, 0);

    let seen = Arc::new(Mutex::new(Vec::new()));
    let options = supercopy::core::remote::ssh::sftp::sftp_options_from(
        &ftp,
        Some(Box::new(RecordingPrompter {
            seen: seen.clone(),
            decision: HostKeyDecision::TrustAndSave,
        })),
    );
    assert_eq!(
        options.host_key_policy,
        supercopy::core::remote::ssh::HostKeyPolicy::Ask
    );

    let client = SftpClient::new().expect("client");
    let mut session = client
        .connect_with_options(&host, port, &user, password.as_deref(), options)
        .expect("ask + trust-and-save connect");
    let fingerprint = session.host_key_fingerprint().to_string();
    assert!(fingerprint.starts_with("SHA256:"), "{fingerprint}");
    session.disconnect("ask test done");

    let prompts = seen.lock().unwrap();
    assert_eq!(prompts.len(), 1, "the unknown key must prompt once: {prompts:?}");
    assert!(
        prompts[0].contains(&fingerprint),
        "prompt {:?} must name the connected fingerprint {fingerprint}",
        prompts[0]
    );
    drop(prompts);
    let stored = std::fs::read_to_string(&known_hosts).expect("known_hosts must be written");
    assert!(stored.contains(&host), "{stored}");
    assert!(
        stored.contains("ssh-rsa") || stored.contains("ecdsa-sha2-nistp256"),
        "the stored line must carry the key type: {stored}"
    );

    // Second connection: the saved key matches, so even a prompter that panics is never called.
    let options = supercopy::core::remote::ssh::sftp::sftp_options_from(
        &ftp,
        Some(Box::new(PanicPrompter)),
    );
    let mut again = client
        .connect_with_options(&host, port, &user, password.as_deref(), options)
        .expect("second connect must succeed without a prompt");
    again.disconnect("ask test verify done");
    println!("LIVE: ask prompt saved the key and the second connection was silent");
}
