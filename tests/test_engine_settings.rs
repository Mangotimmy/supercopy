//! Integration tests for the engine settings that used to be saved/forwarded but inert:
//! NonStop, verify modes, 1980 protocol, large fetch, pre-scan estimate, the file log and the
//! buffer/I-O-unit rule.

mod common;
use common::{compare_file_contents, create_file_with_content, create_file_with_pattern, TestTempDir};

use std::sync::atomic::AtomicBool;
use std::thread;
use std::time::Duration;

use supercopy::core::engine::{
    arm_cancel_after_first_chunk, clear_cancel_after_first_chunk, failure_details,
    reset_verify_mode_stats, verify_mode_stats, CopyEngine,
};
use supercopy::core::hash::{digest, HashAlgo};
use supercopy::core::metadata::set_timestamp_1980;
use supercopy::core::path_utils::{
    combine_path, ensure_directory_exists, estimate_paths, file_exists,
    inject_large_fetch_unavailable, large_fetch_stats, reset_large_fetch_stats,
    scan_directory_with_policy_and_progress_large_fetch,
};
use supercopy::core::state_machine::EngineState;
use supercopy::core::transfer_log::{log_line_count, TransferLog, TransferLogConfig};
use supercopy::core::types::{CopyOptions, JobItem, JobKind, SymlinkPolicy, TransferMode};

fn make_item(id: u64, source: &str, destination: &str, size: u64) -> JobItem {
    JobItem {
        id,
        source: source.to_string(),
        destination: destination.to_string(),
        size,
        kind: JobKind::Copy,
        ..JobItem::default()
    }
}

fn base_options() -> CopyOptions {
    CopyOptions {
        workers: 1,
        buffer_bytes: 64 * 1024,
        small_file_bytes: 0,
        ..CopyOptions::default()
    }
}

/// The verify-mode and large-fetch diagnostics are process-global counters, and this test binary
/// runs its tests in parallel threads. Every test that asserts their exact values must hold this
/// lock; otherwise a concurrently running copy perturbs the snapshot (seen as
/// `perfect_source_rechecks: 4` in a test that never enabled Perfect Verify).
static METRICS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn metrics_lock() -> std::sync::MutexGuard<'static, ()> {
    METRICS_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[test]
fn non_stop_controls_whether_a_failure_stops_the_remaining_queue() {
    let temp = TestTempDir::new("settings_non_stop");
    let missing = temp.join_str("missing-source.bin");
    let good_src = temp.join_str("good_src.bin");
    let good_dst = temp.join_str("good_dst.bin");
    create_file_with_content(&good_src, b"non stop payload");

    // NonStop off (default): the first failure stops scheduling, queued items stay untouched.
    let mut options = base_options();
    options.non_stop = false;
    let mut engine = CopyEngine::new();
    assert!(engine.start(
        &[
            make_item(1, &missing, &temp.join_str("missing-dst.bin"), 10),
            make_item(2, &good_src, &good_dst, 16),
        ],
        &options
    ));
    engine.wait();
    assert_eq!(engine.state(), EngineState::Failed, "{:?}", failure_details());
    assert_eq!(engine.progress().failed_files, 1);
    assert_eq!(engine.progress().completed_files, 0);
    assert!(
        !file_exists(&good_dst),
        "NonStop off must not process the queued item after the failure"
    );

    // NonStop on: the failure is recorded and the next item is still copied.
    let mut options = base_options();
    options.non_stop = true;
    let mut engine = CopyEngine::new();
    assert!(engine.start(
        &[
            make_item(3, &missing, &temp.join_str("missing-dst2.bin"), 10),
            make_item(4, &good_src, &good_dst, 16),
        ],
        &options
    ));
    engine.wait();
    assert_eq!(engine.progress().failed_files, 1);
    assert_eq!(engine.progress().completed_files, 1);
    assert!(file_exists(&good_dst));
    assert!(compare_file_contents(&good_src, &good_dst));
}

#[test]
fn verify_perfect_selects_between_streamed_hash_and_full_recheck() {
    let _metrics = metrics_lock();
    reset_verify_mode_stats();
    let temp = TestTempDir::new("settings_verify_modes");
    let src = temp.join_str("verify_src.bin");
    let size = 512 * 1024 + 7;
    create_file_with_pattern(&src, size);

    // Non-perfect: the source is hashed while copying, only the destination is re-read.
    let mut options = base_options();
    options.verify = true;
    options.verify_perfect = false;
    let dst = temp.join_str("verify_dst_streamed.bin");
    let mut engine = CopyEngine::new();
    assert!(engine.start(&[make_item(1, &src, &dst, size as u64)], &options));
    engine.wait();
    assert_eq!(engine.state(), EngineState::Completed);
    let stats = verify_mode_stats();
    assert_eq!(stats.source_hashes_recorded, 1, "{stats:?}");
    assert_eq!(stats.streamed_hash_compares, 1, "{stats:?}");
    assert_eq!(stats.perfect_source_rechecks, 0, "{stats:?}");

    // Perfect: both source and destination are re-read.
    reset_verify_mode_stats();
    let mut options = base_options();
    options.verify = true;
    options.verify_perfect = true;
    let dst2 = temp.join_str("verify_dst_perfect.bin");
    let mut engine = CopyEngine::new();
    assert!(engine.start(&[make_item(2, &src, &dst2, size as u64)], &options));
    engine.wait();
    assert_eq!(engine.state(), EngineState::Completed);
    let stats = verify_mode_stats();
    assert_eq!(stats.perfect_source_rechecks, 1, "{stats:?}");
    assert_eq!(stats.streamed_hash_compares, 0, "{stats:?}");

    // The 1980 resume path has no streaming hash: non-perfect verify falls back to the full recheck.
    reset_verify_mode_stats();
    let resume_dst = temp.join_str("verify_dst_resume1980.bin");
    create_file_with_content(&resume_dst, &vec![0x5Au8; size]);
    set_timestamp_1980(&resume_dst);
    // Make the destination content identical to the source so the resume verification succeeds.
    std::fs::copy(&src, &resume_dst).expect("copy identical bytes");
    set_timestamp_1980(&resume_dst);
    let mut options = base_options();
    options.transfer_mode = TransferMode::CopyOverwrite;
    options.verify = true;
    options.verify_perfect = false;
    options.resume_1980 = true;
    let mut engine = CopyEngine::new();
    assert!(engine.start(
        &[make_item(3, &src, &resume_dst, size as u64)],
        &options
    ));
    engine.wait();
    assert_eq!(engine.state(), EngineState::Completed, "{:?}", failure_details());
    let stats = verify_mode_stats();
    assert_eq!(stats.full_verify_fallbacks, 1, "{stats:?}");
}

#[test]
fn add_verify_info_writes_the_verification_stream() {
    let _metrics = metrics_lock();
    let temp = TestTempDir::new("settings_verify_info");
    let src = temp.join_str("info_src.bin");
    let dst = temp.join_str("info_dst.bin");
    create_file_with_content(&src, b"verify info payload");

    let mut options = base_options();
    options.verify = true;
    options.add_verify_info = true;
    let mut engine = CopyEngine::new();
    assert!(engine.start(&[make_item(1, &src, &dst, 19)], &options));
    engine.wait();
    assert_eq!(engine.state(), EngineState::Completed);
    let record = std::fs::read(format!("{dst}:sc_verify")).expect(":sc_verify stream");
    let text = String::from_utf8_lossy(&record);
    assert!(text.contains("algo=sha256"), "{text}");
    assert!(text.contains("hash="), "{text}");
}

#[test]
fn resume_1980_skips_the_copy_and_timestamp_1980_until_verified_is_applied() {
    let _metrics = metrics_lock();
    let temp = TestTempDir::new("settings_1980");
    let src = temp.join_str("1980_src.bin");
    create_file_with_content(&src, b"1980 protocol payload");

    // A same-size destination dated 1980 is verified in place, not copied: completed_bytes stays 0.
    let resume_dst = temp.join_str("1980_resume_dst.bin");
    create_file_with_content(&resume_dst, b"1980 protocol payload");
    set_timestamp_1980(&resume_dst);
    let mut options = base_options();
    options.transfer_mode = TransferMode::CopyOverwrite;
    options.verify = true;
    options.resume_1980 = true;
    let mut engine = CopyEngine::new();
    assert!(engine.start(
        &[make_item(1, &src, &resume_dst, 21)],
        &options
    ));
    engine.wait();
    assert_eq!(engine.state(), EngineState::Completed, "{:?}", failure_details());
    assert_eq!(engine.progress().completed_files, 1);
    assert_eq!(
        engine.progress().completed_bytes, 0,
        "resume_1980 must verify the existing 1980 destination instead of copying it"
    );

    // timestamp_1980_until_verified stamps the destination before verification; a successful
    // verification must clear the marker again (a 1980 stamp means "not verified yet", so leaving
    // it behind would make the next resume_1980 run re-verify a finished file).
    let stamp_dst = temp.join_str("1980_stamp_dst.bin");
    let mut options = base_options();
    options.verify = true;
    options.timestamp_1980_until_verified = true;
    options.preserve_timestamps = false;
    let mut engine = CopyEngine::new();
    assert!(engine.start(&[make_item(2, &src, &stamp_dst, 21)], &options));
    engine.wait();
    assert_eq!(engine.state(), EngineState::Completed);
    assert!(
        !supercopy::core::fs_extra::is_dated_1980(&stamp_dst),
        "a verified destination must not keep the 1980 'unverified' marker"
    );

    // With timestamp preservation on, the verified destination carries the source's times.
    let preserved_dst = temp.join_str("1980_preserved_dst.bin");
    let mut options = base_options();
    options.verify = true;
    options.timestamp_1980_until_verified = true;
    options.preserve_timestamps = true;
    let mut engine = CopyEngine::new();
    assert!(engine.start(&[make_item(3, &src, &preserved_dst, 21)], &options));
    engine.wait();
    assert_eq!(engine.state(), EngineState::Completed);
    assert!(!supercopy::core::fs_extra::is_dated_1980(&preserved_dst));
    let source_times = supercopy::core::metadata::get_timestamps(&src).expect("source times");
    let copied_times =
        supercopy::core::metadata::get_timestamps(&preserved_dst).expect("destination times");
    assert_eq!(
        supercopy::core::metadata::filetime_to_unix(&source_times.last_write),
        supercopy::core::metadata::filetime_to_unix(&copied_times.last_write),
        "preserve_timestamps must restore the source's last-write time"
    );
}

#[test]
fn large_fetch_uses_find_first_file_ex_and_falls_back_gracefully() {
    let _metrics = metrics_lock();
    let temp = TestTempDir::new("settings_large_fetch");
    let root = temp.join_str("tree");
    assert!(ensure_directory_exists(&combine_path(&root, "sub")));
    create_file_with_content(&combine_path(&root, "a.bin"), b"a");
    create_file_with_content(&combine_path(&combine_path(&root, "sub"), "b.bin"), b"b");

    reset_large_fetch_stats();
    let mut items = Vec::new();
    let mut next_id = 0u64;
    let mut issues = Vec::new();
    let cancel = AtomicBool::new(false);
    assert!(scan_directory_with_policy_and_progress_large_fetch(
        &root,
        &temp.join_str("dest"),
        JobKind::Copy,
        SymlinkPolicy::Skip,
        &mut items,
        &mut next_id,
        Some(&cancel),
        &mut issues,
        None,
        true,
    ));
    // One item per directory plus one per file (the scanner also emits the `sub` directory).
    assert_eq!(items.len(), 3);
    let stats = large_fetch_stats();
    assert!(
        stats.large_fetch_scans >= 1,
        "large_fetch must call FindFirstFileExW: {stats:?}"
    );
    assert_eq!(stats.fallbacks, 0, "{stats:?}");

    // Forced fallback (old Windows / unsupported volume): enumeration still succeeds.
    reset_large_fetch_stats();
    inject_large_fetch_unavailable(true);
    let mut fallback_items = Vec::new();
    let mut next_id = 0u64;
    assert!(scan_directory_with_policy_and_progress_large_fetch(
        &root,
        &temp.join_str("dest2"),
        JobKind::Copy,
        SymlinkPolicy::Skip,
        &mut fallback_items,
        &mut next_id,
        Some(&cancel),
        &mut issues,
        None,
        true,
    ));
    inject_large_fetch_unavailable(false);
    assert_eq!(fallback_items.len(), 3);
    let stats = large_fetch_stats();
    assert!(stats.fallbacks >= 1, "{stats:?}");
    assert_eq!(stats.large_fetch_scans, 0, "{stats:?}");
}

#[test]
fn estimate_mode_pre_scans_the_source_tree() {
    let _metrics = metrics_lock();
    let temp = TestTempDir::new("settings_estimate");
    let root = temp.join_str("estimate");
    assert!(ensure_directory_exists(&combine_path(&root, "sub")));
    let payload = vec![7u8; 300_000];
    create_file_with_content(&combine_path(&root, "a.bin"), &payload);
    create_file_with_content(&combine_path(&combine_path(&root, "sub"), "b.bin"), b"xyz");

    let estimate = estimate_paths(&[root.clone()], false, None);
    assert_eq!(estimate.files, 2, "{estimate:?}");
    assert_eq!(estimate.bytes, 300_003, "{estimate:?}");
    assert_eq!(estimate.directories, 1, "{estimate:?}");

    // Engine reader: a single directory item has size 0, so only estimate_mode knows the totals.
    let mut options = base_options();
    options.estimate_mode = true;
    let mut engine = CopyEngine::new();
    let mut directory_item = make_item(1, &root, &temp.join_str("estimate_dest"), 0);
    directory_item.is_directory = true;
    assert!(engine.start(&[directory_item], &options));
    engine.wait();
    assert_eq!(engine.state(), EngineState::Completed);
    assert_eq!(engine.progress().total_bytes, 300_003);
    assert!(engine.progress().total_files >= 2);

    // Off: totals remain the scanned item sizes (a directory item is 0 bytes / 1 file).
    let mut options = base_options();
    options.estimate_mode = false;
    let mut engine = CopyEngine::new();
    let mut directory_item = make_item(2, &root, &temp.join_str("estimate_dest2"), 0);
    directory_item.is_directory = true;
    assert!(engine.start(&[directory_item], &options));
    engine.wait();
    assert_eq!(engine.progress().total_bytes, 0);
}

#[test]
fn io_chunk_bytes_documents_the_buffer_vs_io_unit_rule() {
    let mut options = CopyOptions {
        buffer_bytes: 32 * 1024, // clamps up to 256 KiB
        io_unit_bytes: 0,
        ..CopyOptions::default()
    };
    assert_eq!(options.io_chunk_bytes(), 256 * 1024);
    options.buffer_bytes = 2 * 1024 * 1024;
    assert_eq!(options.io_chunk_bytes(), 2 * 1024 * 1024);

    // A non-zero I/O unit wins and is clamped to 256 KiB..64 MiB.
    options.io_unit_bytes = 1024 * 1024;
    assert_eq!(options.io_chunk_bytes(), 1024 * 1024);
    options.io_unit_bytes = 1;
    assert_eq!(options.io_chunk_bytes(), 256 * 1024);
    options.io_unit_bytes = 128 * 1024 * 1024;
    assert_eq!(options.io_chunk_bytes(), 64 * 1024 * 1024);
}

#[test]
fn transfer_log_honours_verbosity_hash_history_and_error_switch() {
    let temp = TestTempDir::new("settings_log");
    let path = temp.join_str("logs/transfer.log");

    // Verbosity 0 = errors only: success lines are suppressed, failures recorded with error_log.
    let config = TransferLogConfig {
        enabled: true,
        path: path.clone(),
        verbosity: 0,
        history_count: 0,
        error_log: true,
        log_src_hash: false,
        log_acl_errors: false,
        log_ads_errors: false,
        hash_algo: HashAlgo::Sha256,
    };
    let mut log = TransferLog::open(config).expect("log open");
    log.record_success("src-success", "dst-success", 10);
    log.record_failure("src-fail", "boom");
    assert_eq!(log_line_count(&path), 1);
    let contents = std::fs::read_to_string(&path).unwrap();
    assert!(contents.contains("ERR source=\"src-fail\""), "{contents}");
    assert!(!contents.contains("src-success"), "{contents}");

    // Verbosity 1 + log_src_hash: one OK line per file with the source hash.
    std::fs::remove_file(&path).ok();
    let payload = b"hash me".to_vec();
    let source = temp.join_str("hash_src.bin");
    create_file_with_content(&source, &payload);
    let config = TransferLogConfig {
        enabled: true,
        path: path.clone(),
        verbosity: 1,
        history_count: 3,
        error_log: true,
        log_src_hash: true,
        log_acl_errors: true,
        log_ads_errors: true,
        hash_algo: HashAlgo::Sha256,
    };
    let mut log = TransferLog::open(config).expect("log open");
    for index in 0..5 {
        log.record_success(&source, &format!("dst-{index}"), 7);
    }
    log.record_acl_error(&source, "denied");
    log.record_ads_error(&source, "stream denied");
    let contents = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        log_line_count(&path),
        3,
        "history_count must cap the file: {contents}"
    );
    assert!(contents.contains("acl error=\"denied\""), "{contents}");
    assert!(contents.contains("ads error=\"stream denied\""), "{contents}");
    let expected_hash = supercopy::core::hash::to_hex(&digest(HashAlgo::Sha256, &payload));
    assert!(contents.contains(&format!("hash=sha256:{expected_hash}")), "{contents}");
    assert!(
        !contents.contains("dst-0"),
        "the oldest lines must be dropped by history_count"
    );
}

#[test]
fn engine_writes_the_transfer_log_when_enabled() {
    let temp = TestTempDir::new("settings_engine_log");
    let path = temp.join_str("engine.log");
    let dst = temp.join_str("logged_dst.bin");
    let size = 64 * 1024 + 5;
    let src = temp.join_str("logged_src.bin");
    create_file_with_pattern(&src, size);
    let missing = temp.join_str("missing-for-log.bin");

    let mut options = base_options();
    options.file_log_enabled = true;
    options.file_log_path = path.clone();
    options.log_verbosity = 1;
    options.history_count = 100;
    options.error_log = true;
    let mut engine = CopyEngine::new();
    assert!(engine.start(
        &[
            make_item(1, &src, &dst, size as u64),
            make_item(2, &missing, &temp.join_str("missing_log_dst.bin"), 4),
        ],
        &options
    ));
    engine.wait();
    let contents = std::fs::read_to_string(&path).expect("engine log written");
    assert!(contents.contains("OK  source="), "{contents}");
    assert!(contents.contains("ERR source="), "{contents}");
    assert!(contents.contains(&format!("bytes={size}")), "{contents}");
}

#[test]
fn direct_io_cancel_seam_is_cleared_and_does_not_affect_other_items() {
    // Guard for the deterministic cancel seam used by the Direct I/O tests: arming it for one item
    // id must not cancel a different item id.
    clear_cancel_after_first_chunk();
    let temp = TestTempDir::new("settings_cancel_seam");
    let src = temp.join_str("seam_src.bin");
    let dst = temp.join_str("seam_dst.bin");
    create_file_with_pattern(&src, 64 * 1024);
    arm_cancel_after_first_chunk(999);
    let mut engine = CopyEngine::new();
    assert!(engine.start(
        &[make_item(1, &src, &dst, 64 * 1024)],
        &base_options()
    ));
    engine.wait();
    clear_cancel_after_first_chunk();
    assert_eq!(engine.state(), EngineState::Completed);
    assert!(file_exists(&dst));
    // Keep the imports used and give the scheduler a moment on slow CI hosts.
    thread::sleep(Duration::from_millis(1));
}

#[test]
fn consent_gate_keeps_the_old_file_or_saves_an_independent_version() {
    let _lock = metrics_lock();
    let temp = TestTempDir::new("versioned_replace");
    let source = temp.join_str("source.bin");
    let dest = temp.join_str("dest.bin");
    create_file_with_content(&source, b"new");
    create_file_with_content(&dest, b"old");
    for small_file_bytes in [0, 65536] {
        let options = CopyOptions {
            transfer_mode: TransferMode::CopyOverwrite,
            conflict: supercopy::core::types::ConflictPolicy::Overwrite,
            preserve_ads: false, verify: false, small_file_bytes,
            ..base_options()
        };
        create_file_with_content(&dest, b"old");
        for (allow, expected) in [(false, b"old"), (true, b"new")] {
            let mut engine = CopyEngine::new();
            engine.set_history_consent(Some(std::sync::Arc::new(move |_| allow)));
            assert!(engine.start(&[make_item(1, &source, &dest, 3)], &options));
            engine.wait();
            assert_eq!(std::fs::read(&dest).unwrap(), expected);
        }
        let versions = temp.join_str(".supercopy_versions");
        for entry in std::fs::read_dir(&versions).unwrap() {
            assert_eq!(std::fs::read(entry.unwrap().path().join("dest.bin")).unwrap(), b"old");
        }
        let mut engine = CopyEngine::new();
        engine.set_history_consent(Some(std::sync::Arc::new(|_| false)));
        assert!(engine.start(&[make_item(1, &source, &dest, 3)], &options));
        engine.wait();
        assert_eq!(engine.progress().skipped_files, 1);
        assert_eq!(engine.state(), EngineState::Completed);
    }
}

#[test]
fn streaming_commits_before_seal_and_keeps_completed_items_on_scan_failure() {
    let _lock = metrics_lock();
    let temp = TestTempDir::new("streaming_early");
    let source = temp.join_str("in.txt");
    let dest = temp.join_str("out.txt");
    create_file_with_content(&source, b"stream");
    let mut engine = CopyEngine::new();
    let options = base_options();
    let mut scanner = engine.start_streaming(&options, 4096).unwrap();
    scanner.scan(&source, &dest).unwrap();
    for _ in 0..500 {
        if scanner.progress().completed_files == 1 { break; }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(!scanner.progress().scan_complete);
    assert_eq!(std::fs::read(&dest).unwrap(), b"stream");
    scanner.fail("injected scan failure");
    engine.wait();
    assert_eq!(engine.state(), EngineState::Failed);
    assert_eq!(engine.progress().completed_files, 1);
    assert_eq!(std::fs::read(&dest).unwrap(), b"stream");
    engine.start_streaming(&options, 4096).unwrap().finish();
    engine.wait();
    assert_eq!(engine.state(), EngineState::Completed);
    assert!(engine.start_streaming(&CopyOptions { transfer_mode: TransferMode::MoveOverwrite,
        ..base_options() }, 4096).is_none());
}


#[test]
fn failed_atomic_replacement_preserves_destination_bytes() {
    use std::os::windows::fs::OpenOptionsExt;

    let temp = TestTempDir::new("locked-overwrite");
    let source = temp.join_str("incoming.bin");
    let dest = temp.join_str("locked.bin");
    create_file_with_content(&source, b"new content");
    create_file_with_content(&dest, b"old content");
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(3) // FILE_SHARE_READ | FILE_SHARE_WRITE. Rename requires FILE_SHARE_DELETE.
        .open(&dest)
        .unwrap();
    for small_file_bytes in [0, 65536] {
        let mut engine = CopyEngine::new();
        let options = CopyOptions {
            transfer_mode: TransferMode::CopyOverwrite,
            conflict: supercopy::core::types::ConflictPolicy::Overwrite,
            small_file_bytes,
            retry_count: 0,
            ..base_options()
        };
        assert!(engine.start(&[make_item(1, &source, &dest, 11)], &options));
        engine.wait();
        assert_eq!(engine.state(), EngineState::Failed);
        assert_eq!(std::fs::read(&dest).unwrap(), b"old content");
    }
    drop(held);
}
