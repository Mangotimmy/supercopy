//! Licence-gated update path, SHA-256-verified download and the licence-status display.
//!
//! Every network test talks to an in-process `TcpListener` on `127.0.0.1` (the same loopback
//! allowance the licence client uses for staging); no live network or licence server is required.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::AtomicUsize;
use std::thread::JoinHandle;

use supercopy::platform::activation::{summarize_license, unix_to_ymd, VerifiedLicense};
use supercopy::platform::settings::Settings;
use supercopy::platform::updater::{
    choose_update_origin, is_valid_sha256_hex, should_check_for_updates_at_startup, UpdateOrigin,
    Updater,
};

static UNIQUE_COUNTER: AtomicUsize = AtomicUsize::new(0);

/// Serves exactly one HTTP/1.1 response and exits.
fn serve_once(body: Vec<u8>, content_type: &str) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind a loopback test server");
    let port = listener.local_addr().expect("loopback address").port();
    let content_type = content_type.to_owned();
    let handle = std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut request = [0u8; 4096];
            let _ = stream.read(&mut request);
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: {content_type}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&body);
        }
    });
    (format!("http://127.0.0.1:{port}"), handle)
}

fn licensed_offer_json() -> String {
    format!(
        r#"{{"entitled":true,"update_available":true,"version":"1.2.0","url":"https://cdn.example.com/SuperCopy-1.2.0-x64.exe","sha256":"{}","size":1504256,"notes_url":"https://example.com/notes/1.2.0","min_version":"1.0.0"}}"#,
        "b".repeat(64)
    )
}

#[test]
fn licence_gated_offer_is_parsed_and_installable() {
    let info = Updater::parse_licensed_update_json(&licensed_offer_json(), "1.0.0")
        .expect("a valid entitled offer must parse");
    assert!(info.checked);
    assert!(info.available, "1.2.0 is newer than 1.0.0");
    assert_eq!(info.latest_version, "1.2.0");
    assert_eq!(info.sha256, "b".repeat(64));
    assert_eq!(info.size, 1_504_256);
    assert_eq!(info.notes_url, "https://example.com/notes/1.2.0");
    assert_eq!(info.min_version, "1.0.0");
    assert_eq!(info.origin, UpdateOrigin::LicenceServer);
    assert_eq!(info.asset_name, "SuperCopy-1.2.0-x64.exe");
    assert!(info.is_installable(), "URL + SHA-256 means it can be installed");

    // A stale flag from a misconfigured release row must never cause a downgrade.
    let stale = licensed_offer_json().replace("\"version\":\"1.2.0\"", "\"version\":\"0.9.0\"");
    let info = Updater::parse_licensed_update_json(&stale, "1.0.0").expect("parses");
    assert!(!info.available, "an older version must not be offered");
}

#[test]
fn not_entitled_response_is_an_honest_error_without_a_url() {
    let json = r#"{"entitled":false,"reason":"expired"}"#;
    let error = Updater::parse_licensed_update_json(json, "1.0.0").unwrap_err();
    assert!(error.contains("expired"), "{error}");
    assert!(!error.contains("http"), "a not-entitled answer must not leak a URL: {error}");

    // No entitlement at all (e.g. no activation) must also fail closed.
    let json = r#"{"entitled":false,"reason":"not_activated"}"#;
    let error = Updater::parse_licensed_update_json(json, "1.0.0").unwrap_err();
    assert!(error.contains("not_activated"), "{error}");
}

#[test]
fn licensed_update_url_encodes_every_query_value() {
    let url = Updater::build_licensed_update_url(
        "https://licence.example.com/",
        "supercopy",
        "uuid/with+odd chars",
        "device@uuid",
        "MACHINE 1",
        "1.0.0",
        "stable",
    );
    assert!(url.starts_with("https://licence.example.com/v1/update/check?"), "{url}");
    assert!(url.contains("product=supercopy"), "{url}");
    assert!(url.contains("license_uuid=uuid%2Fwith%2Bodd%20chars"), "{url}");
    assert!(url.contains("device_uuid=device%40uuid"), "{url}");
    assert!(url.contains("machine_id=MACHINE%201"), "{url}");
    assert!(url.contains("version=1.0.0"), "{url}");
    assert!(url.contains("channel=stable"), "{url}");

    let without_machine =
        Updater::build_licensed_update_url("https://x", "p", "l", "d", "", "1", "beta");
    assert!(!without_machine.contains("machine_id="), "{without_machine}");
}

#[test]
fn origin_prefers_the_licence_server_and_falls_back_to_the_public_feed() {
    assert_eq!(
        choose_update_origin(true, "https://licence.example.com", "https://github.example/latest"),
        Some(UpdateOrigin::LicenceServer),
        "an activated machine uses the licence-gated route"
    );
    assert_eq!(
        choose_update_origin(false, "https://licence.example.com", "https://github.example/latest"),
        Some(UpdateOrigin::PublicFeed),
        "a free install keeps the public feed"
    );
    assert_eq!(
        choose_update_origin(true, "", "https://github.example/latest"),
        Some(UpdateOrigin::PublicFeed),
        "no licence server URL falls back to the public feed"
    );
    assert_eq!(choose_update_origin(false, "", ""), None);
}

#[test]
fn startup_never_checks_the_network_unless_enabled() {
    // Default settings: no startup network at all.
    let defaults = Settings::defaults();
    assert!(!defaults.check_for_updates, "checkForUpdates defaults to off");
    assert!(!should_check_for_updates_at_startup(
        defaults.check_for_updates,
        true,
        false
    ));

    // On, with a source: allowed.
    assert!(should_check_for_updates_at_startup(true, true, false));
    // On but no source: nothing to check.
    assert!(!should_check_for_updates_at_startup(true, false, false));
    // The --selftest harness never touches the network.
    assert!(!should_check_for_updates_at_startup(true, true, true));
}

#[test]
fn licensed_check_works_against_a_loopback_server() {
    let (base, server) = serve_once(licensed_offer_json().into_bytes(), "application/json");
    let info = Updater::check_for_update_licensed(
        &base,
        "supercopy",
        "license-uuid",
        "device-uuid",
        "MACHINE-1",
        "1.0.0",
        "stable",
        None,
    )
    .expect("the licence-gated check must succeed against the local server");
    server.join().expect("test server");
    assert_eq!(info.origin, UpdateOrigin::LicenceServer);
    assert!(info.available);
    assert!(info.is_installable());
    assert_eq!(info.asset_name, "SuperCopy-1.2.0-x64.exe");
}

#[test]
fn the_public_feed_still_works_against_a_loopback_server() {
    let github_json = r#"{
        "tag_name": "v1.3.0",
        "assets": [
            {"name": "SuperCopy-1.3.0-x64.exe", "browser_download_url": "https://x/SuperCopy.exe"}
        ]
    }"#;
    let (base, server) = serve_once(github_json.as_bytes().to_vec(), "application/json");
    let info = Updater::check_for_update(&format!("{base}/latest"), "1.0.0", None)
        .expect("the public feed stays supported for free installs");
    server.join().expect("test server");
    assert_eq!(info.origin, UpdateOrigin::PublicFeed);
    assert!(info.available);
    assert!(
        !info.is_installable(),
        "the public feed has no SHA-256, so it is check-and-notify only"
    );
}

fn scratch_path(label: &str) -> PathBuf {
    let dir = PathBuf::from("target").join(format!(
        "test-update-{}-{}-{}",
        label,
        std::process::id(),
        UNIQUE_COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create the scratch folder");
    dir
}

#[test]
fn download_is_sha256_verified_and_a_mismatch_is_discarded() {
    // SHA-256 of b"hello world".
    const GOOD: &str = "b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9";
    let payload = b"hello world".to_vec();

    let dir = scratch_path("verified");
    let file = dir.join("update.exe");
    let (base, server) = serve_once(payload.clone(), "application/octet-stream");
    Updater::download_and_verify(
        &format!("{base}/file.exe"),
        GOOD,
        file.to_str().unwrap(),
        None,
    )
    .expect("a matching SHA-256 must accept the download");
    server.join().expect("test server");
    assert_eq!(std::fs::read(&file).unwrap(), payload);

    // A mismatch must delete the downloaded file and fail.
    let bad_file = dir.join("bad.exe");
    let bad_hash = "0".repeat(64);
    let (base, server) = serve_once(payload, "application/octet-stream");
    let error = Updater::download_and_verify(
        &format!("{base}/file.exe"),
        &bad_hash,
        bad_file.to_str().unwrap(),
        None,
    )
    .expect_err("a wrong SHA-256 must be refused");
    server.join().expect("test server");
    assert!(error.contains("SHA-256"), "{error}");
    assert!(!bad_file.exists(), "the unverified download must be discarded");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn download_without_a_valid_sha256_is_refused_before_the_network() {
    let dir = scratch_path("no-hash");
    let file = dir.join("update.exe");
    let error = Updater::download_and_verify("https://example.invalid/x.exe", "1234", file.to_str().unwrap(), None)
        .expect_err("a missing/short hash must be refused");
    assert!(error.contains("SHA-256"), "{error}");
    assert!(!file.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn self_replace_script_waits_for_the_pid_and_quotes_both_paths() {
    let script = Updater::build_self_replace_script(
        4321,
        r"C:\Temp\SuperCopy-update-1.2.0\SuperCopy.exe",
        r"C:\Apps\SuperCopy\SuperCopy.exe",
    );
    assert!(script.contains(r#"tasklist /FI "PID eq 4321""#), "{script}");
    assert!(script.contains(r#"move /Y "C:\Temp\SuperCopy-update-1.2.0\SuperCopy.exe" "C:\Apps\SuperCopy\SuperCopy.exe""#), "{script}");
    assert!(script.contains(r#"start "" "C:\Apps\SuperCopy\SuperCopy.exe""#), "{script}");
    assert!(script.contains(r#"del "%~f0""#), "the script must delete itself: {script}");
    assert!(script.contains("goto wait"), "{script}");
}

#[test]
fn staged_path_is_sanitized_and_namespaced_by_version() {
    let path = Updater::staged_update_path("1.2.0-beta+1", r"C:\Temp");
    assert!(path.ends_with(r"SuperCopy-update-1.2.0-beta_1\SuperCopy.exe"), "{path}");
    assert!(is_valid_sha256_hex(&"A".repeat(64)));
    assert!(!is_valid_sha256_hex("abc"));
    assert!(Updater::staged_update_path("1.0.0", "").contains("SuperCopy.exe"));
}

fn verified_license(issued_at: i64, expires_at: i64, grace_days: u32) -> VerifiedLicense {
    VerifiedLicense {
        product: "supercopy".to_owned(),
        license_uuid: "11111111-2222-4333-8444-555555555555".to_owned(),
        tier: "pro".to_owned(),
        issued_at,
        expires_at,
        grace_days,
        raw: String::new(),
    }
}

#[test]
fn licence_summary_surfaces_tier_expiry_and_offline_grace() {
    // Issued 2026-01-01, perpetual, 14-day offline grace.
    let issued = 1_767_225_600; // 2026-01-01T00:00:00Z
    let now = issued + 3 * 86_400; // three days later
    let summary = summarize_license(&verified_license(issued, 0, 14), now);
    assert_eq!(summary.tier, "pro");
    assert!(summary.expiry_text.contains("perpetual"), "{summary:?}");
    assert!(summary.grace_text.contains("offline grace until"), "{summary:?}");
    assert!(summary.grace_text.contains("11 day(s) left"), "{summary:?}");
    assert!(!summary.expired);
    assert!(!summary.offline_grace_expired);

    // A dated licence that is still valid shows its expiry date and remaining days.
    let expires = issued + 30 * 86_400;
    let summary = summarize_license(&verified_license(issued, expires, 14), now);
    assert!(summary.expiry_text.contains("2026-01-31"), "{summary:?}");
    assert!(summary.expiry_text.contains("27 day(s) left"), "{summary:?}");

    // Expired licence.
    let summary = summarize_license(&verified_license(issued, issued + 86_400, 14), now);
    assert!(summary.expired);
    assert!(summary.expiry_text.contains("expired 2026-01-02"), "{summary:?}");

    // Offline grace window passed: the UI must say a reconnect is due.
    let summary = summarize_license(&verified_license(issued, 0, 1), now);
    assert!(summary.offline_grace_expired);
    assert!(summary.grace_text.contains("reconnect"), "{summary:?}");

    // No grace at all.
    let summary = summarize_license(&verified_license(issued, 0, 0), now);
    assert!(summary.grace_text.contains("no offline grace"), "{summary:?}");
    assert!(summary.offline_grace_expired);
}

#[test]
fn unix_dates_are_utc_and_known_correct() {
    assert_eq!(unix_to_ymd(0), (1970, 1, 1));
    assert_eq!(unix_to_ymd(1_767_225_600), (2026, 1, 1));
    assert_eq!(unix_to_ymd(-86_400), (1969, 12, 31));
    assert_eq!(supercopy::platform::activation::format_unix_date(1_767_225_600), "2026-01-01");
    assert_eq!(supercopy::platform::activation::format_unix_date(0), "");
    assert_eq!(supercopy::platform::activation::days_until(100, 40), 0);
    assert_eq!(supercopy::platform::activation::days_until(86_400, 0), 1);
    assert_eq!(supercopy::platform::activation::days_until(0, 50), 0);
}
