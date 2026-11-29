//! Integration test: Updater version comparison, manifest parsing, and SHA-256 validation
//! Port of `tests/test_updater.cpp`.

mod common;
use common::{create_file_with_content, TestTempDir};

use std::sync::atomic::Ordering;
use supercopy::platform::updater::{Updater, UpdaterCancel};

#[test]
fn updater_semantic_version_ordering() {
    assert!(Updater::is_newer_version("1.0.1", "1.0.0"));
    assert!(Updater::is_newer_version("v1.2.0", "1.1.9"));
    assert!(Updater::is_newer_version("2.0.0", "1.99.99"));
    assert!(Updater::is_newer_version("1.0.0", "1.0.0-beta"));
    assert!(Updater::is_newer_version("1.0.0-beta.2", "1.0.0-beta.1"));
    assert!(Updater::is_newer_version("1.0.0-rc.1", "1.0.0-beta.9"));
    assert!(!Updater::is_newer_version("1.0.0", "1.0.0"));
    assert!(!Updater::is_newer_version("1.0.0", "1.0.1"));
    assert!(!Updater::is_newer_version("1.0.0-beta", "1.0.0"));
    assert!(!Updater::is_newer_version("not-a-version", "1.0.0"));
    assert_eq!(Updater::version_from_tag("v2.3.4"), "2.3.4");
    assert_eq!(Updater::version_from_tag("2.3.4"), "2.3.4");
}

#[test]
fn updater_parses_github_latest_release_json() {
    let json = "{\"tag_name\": \"v1.2.3\",\
        \"html_url\": \"https://github.com/example/supercopy/releases/tag/v1.2.3\",\
        \"assets\": [\
        {\"name\": \"checksums.txt\", \"browser_download_url\": \"https://x/checksums.txt\"},\
        {\"name\": \"SuperCopy-win-x64.exe\", \"browser_download_url\": \"https://x/SuperCopy-win-x64.exe\"}\
        ]}";

    let asset = Updater::parse_latest_release_json(json).expect("should parse asset");
    assert_eq!(asset.tag, "v1.2.3");
    assert_eq!(asset.asset_name, "SuperCopy-win-x64.exe");
    assert_eq!(asset.asset_url, "https://x/SuperCopy-win-x64.exe");
}

#[test]
fn updater_sha256_verification() {
    let temp_dir = TestTempDir::new("updater_sha");
    let file = temp_dir.join_str("payload.bin");
    create_file_with_content(&file, b"abc");

    // SHA-256 of "abc" is ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad
    assert!(Updater::verify_sha256(
        &file,
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    ));
    // Case-insensitive
    assert!(Updater::verify_sha256(
        &file,
        "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD"
    ));
    // Wrong hash
    assert!(!Updater::verify_sha256(
        &file,
        "0000000000000000000000000000000000000000000000000000000000000000"
    ));
    // Short hash
    assert!(!Updater::verify_sha256(&file, "short"));
    // Missing file
    let missing = temp_dir.join_str("missing.bin");
    assert!(!Updater::verify_sha256(
        &missing,
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    ));
}

#[test]
fn updater_cancellation_and_offline_safety() {
    let cancel = UpdaterCancel::new();
    cancel.stop.store(true, Ordering::SeqCst);

    let res = Updater::check_for_update("https://example.invalid/latest", "1.0.0", Some(&cancel));
    assert!(res.is_err());
    let error = res.unwrap_err();
    assert!(error.contains("cancelled") || error.contains("cancel"));

    let temp_dir = TestTempDir::new("updater_cancel");
    let dest = temp_dir.join_str("cancelled.exe");
    let res_dl = Updater::download_file("https://example.invalid/x.exe", &dest, Some(&cancel));
    assert!(res_dl.is_err());
    let error_dl = res_dl.unwrap_err();
    assert!(error_dl.contains("cancelled") || error_dl.contains("cancel"));
    assert!(!supercopy::core::path_utils::file_exists(&dest));

    // Non-HTTPS rejection
    let dest2 = temp_dir.join_str("update.exe");
    let res_http = Updater::download_file("http://example.com/update.exe", &dest2, None);
    assert!(res_http.is_err());
    let error_http = res_http.unwrap_err();
    assert!(error_http.contains("HTTPS") || error_http.contains("https"));
}
