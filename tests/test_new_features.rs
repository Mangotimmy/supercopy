//! End-to-end integration tests for the 6 shortlisted SuperCopy features:
//!   #1  Crash-Safe Resume Journal (`src/core/journal.rs`)
//!   #4  Preview Diff Tree (`src/core/diff_preview.rs`)
//!   #5  Undo / Rollback Transaction Log (`src/core/undo.rs`)
//!   #13 Headless JSON Progress & Exit-Code API (`src/core/json_api.rs`)
//!   #16 Bit-Rot Scrubber & Hash Manifest (`src/core/manifest.rs`)
//!   #17 Network-Aware Auto-Pause (`src/platform/network_monitor.rs`)

mod common;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use common::{compare_file_contents, create_file_with_content, TestTempDir};
use supercopy::core::diff_preview::{compute_diff_preview, DiffAction};
use supercopy::core::engine::CopyEngine;
use supercopy::core::hash::HashAlgo;
use supercopy::core::journal::ResumeJournal;
use supercopy::core::json_api::{
    emit_line, format_completed_event, format_diff_preview_event, format_item_event,
    format_network_event, format_progress_event, format_started_event, HeadlessExitCode,
};
use supercopy::core::manifest::{create_manifest, scrub_manifest};
use supercopy::core::path_utils::{directory_exists, ensure_directory_exists, file_exists};
use supercopy::core::state_machine::EngineState;
use supercopy::core::types::{
    ConflictPolicy, CopyOptions, CopyProgress, ItemState, JobItem, JobKind, TransferMode,
};
use supercopy::core::undo::rollback_transaction;
use supercopy::platform::network_monitor::{NetworkGuard, NetworkMonitorConfig, NetworkTarget};

fn make_item(id: u64, src: &str, dst: &str, size: u64, kind: JobKind) -> JobItem {
    JobItem {
        id,
        source: src.to_owned(),
        destination: dst.to_owned(),
        size,
        kind,
        ..JobItem::default()
    }
}

#[test]
fn feature_1_crash_safe_resume_journal_skips_completed_and_tolerates_torn_line() {
    let temp = TestTempDir::new("feat1_journal");
    let src_dir = temp.join_str("src");
    let dst_dir = temp.join_str("dst");
    ensure_directory_exists(&src_dir);
    ensure_directory_exists(&dst_dir);

    let s1 = format!("{src_dir}\\a.bin");
    let s2 = format!("{src_dir}\\b.bin");
    let s3 = format!("{src_dir}\\c.bin");
    let d1 = format!("{dst_dir}\\a.bin");
    let d2 = format!("{dst_dir}\\b.bin");
    let d3 = format!("{dst_dir}\\c.bin");
    create_file_with_content(&s1, b"alpha-111");
    create_file_with_content(&s2, b"bravo-2222");
    create_file_with_content(&s3, b"charlie-33333");

    // Simulate a previous interrupted run: a.bin and b.bin finished, then power cut left a torn
    // trailing JSON line in the journal before c.bin was copied.
    create_file_with_content(&d1, b"alpha-111");
    create_file_with_content(&d2, b"bravo-2222");
    let journal_path = temp.join_str("run.journal");
    {
        let mut j = ResumeJournal::open_or_create(&journal_path).expect("open journal");
        let mut i1 = make_item(1, &s1, &d1, 9, JobKind::Copy);
        i1.bytes_transferred = 9;
        let mut i2 = make_item(2, &s2, &d2, 10, JobKind::Copy);
        i2.bytes_transferred = 10;
        j.record_completed(&i1).expect("checkpoint 1");
        j.record_completed(&i2).expect("checkpoint 2");
    }
    // Append a torn/truncated line simulating power loss mid-write.
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&journal_path)
            .unwrap();
        f.write_all(b"{\"v\":1,\"src\":\"torn_half_line").unwrap();
    }

    let items = vec![
        make_item(1, &s1, &d1, 9, JobKind::Copy),
        make_item(2, &s2, &d2, 10, JobKind::Copy),
        make_item(3, &s3, &d3, 13, JobKind::Copy),
    ];
    let mut opts = CopyOptions::default();
    opts.conflict = ConflictPolicy::Overwrite;
    opts.resume_journal_path = Some(journal_path.clone());

    let mut engine = CopyEngine::new();
    assert!(engine.start(&items, &opts));
    engine.wait();
    assert_eq!(engine.state(), EngineState::Completed);

    // Only c.bin (13 bytes) should have been copied in the resumed run.
    assert_eq!(engine.progress().completed_files, 1);
    assert_eq!(engine.progress().completed_bytes, 13);
    assert!(compare_file_contents(&s3, &d3));
    assert!(
        !file_exists(&journal_path),
        "journal must be removed automatically after clean completion"
    );
}

#[test]
fn feature_4_preview_diff_tree_classifies_create_update_skip_and_sync_orphans() {
    let temp = TestTempDir::new("feat4_diff");
    let src = temp.join_str("src");
    let dst = temp.join_str("dst");
    ensure_directory_exists(&src);
    ensure_directory_exists(&dst);

    let f_new = format!("{src}\\new.txt");
    let f_same = format!("{src}\\same.txt");
    let f_upd = format!("{src}\\changed.txt");
    let d_same = format!("{dst}\\same.txt");
    let d_upd = format!("{dst}\\changed.txt");
    let d_orphan = format!("{dst}\\orphan.old");

    create_file_with_content(&f_new, b"brand-new");
    create_file_with_content(&f_same, b"identical");
    create_file_with_content(&d_same, b"identical");
    supercopy::core::metadata::copy_timestamps(&f_same, &d_same);
    create_file_with_content(&f_upd, b"updated-longer-payload");
    create_file_with_content(&d_upd, b"old");
    create_file_with_content(&d_orphan, b"stale");

    let items = vec![
        JobItem {
            id: 1,
            source: src.clone(),
            destination: dst.clone(),
            is_directory: true,
            ..JobItem::default()
        },
        make_item(2, &f_new, &format!("{dst}\\new.txt"), 9, JobKind::Copy),
        make_item(3, &f_same, &d_same, 9, JobKind::Copy),
        make_item(4, &f_upd, &d_upd, 22, JobKind::Copy),
    ];

    let mut opts = CopyOptions::default();
    opts.transfer_mode = TransferMode::SyncSizeDate;
    opts.conflict = ConflictPolicy::Overwrite;

    let preview = compute_diff_preview(&items, &opts);
    assert_eq!(preview.to_create, 1);
    assert_eq!(preview.to_update, 1);
    assert_eq!(preview.to_skip, 2); // existing dir + identical file
    assert_eq!(preview.to_delete, 1); // orphan.old
    assert_eq!(preview.bytes_to_transfer, 9 + 22);
    assert_eq!(preview.bytes_saved_by_skip, 9);
    assert!(preview
        .entries
        .iter()
        .any(|e| e.action == DiffAction::DeleteOrphan && e.destination.ends_with("orphan.old")));

    let text = preview.format_text(20);
    assert!(text.contains("Preview: +1 create, ~1 update"));
    let json = preview.to_json();
    assert!(json.contains("\"to_delete\":1"));
    // Preview must never mutate disk.
    assert!(file_exists(&d_orphan));
    assert!(!file_exists(&format!("{dst}\\new.txt")));
}

#[test]
fn feature_5_undo_transaction_log_rolls_back_copy_and_move() {
    let temp = TestTempDir::new("feat5_undo");
    let src = temp.join_str("src");
    let dst = temp.join_str("dst");
    ensure_directory_exists(&src);
    ensure_directory_exists(&dst);

    let copy_src = format!("{src}\\copied.txt");
    let copy_dst_dir = format!("{dst}\\sub");
    let copy_dst = format!("{copy_dst_dir}\\copied.txt");
    let move_src = format!("{src}\\moved.txt");
    let move_dst = format!("{dst}\\moved.txt");
    create_file_with_content(&copy_src, b"copy-data");
    create_file_with_content(&move_src, b"move-data");

    let undo_path = temp.join_str("undo.jsonl");
    let items = vec![
        JobItem {
            id: 1,
            source: src.clone(),
            destination: copy_dst_dir.clone(),
            is_directory: true,
            kind: JobKind::Copy,
            ..JobItem::default()
        },
        make_item(2, &copy_src, &copy_dst, 9, JobKind::Copy),
        make_item(3, &move_src, &move_dst, 9, JobKind::Move),
    ];

    let mut opts = CopyOptions::default();
    opts.conflict = ConflictPolicy::Overwrite;
    opts.undo_log_path = Some(undo_path.clone());

    let mut engine = CopyEngine::new();
    assert!(engine.start(&items, &opts));
    engine.wait();
    assert_eq!(engine.state(), EngineState::Completed);
    assert!(file_exists(&copy_dst));
    assert!(file_exists(&move_dst));
    assert!(!file_exists(&move_src));

    // Dry-run rollback must leave everything untouched.
    let dry = rollback_transaction(&undo_path, true).expect("dry-run rollback");
    assert_eq!(dry.reverted, 3);
    assert!(dry.errors.is_empty());
    assert!(file_exists(&copy_dst));
    assert!(file_exists(&move_dst));

    // Real rollback removes copied file & empty subdir, and restores moved file back to source.
    let report = rollback_transaction(&undo_path, false).expect("rollback");
    assert_eq!(
        report.reverted, 3,
        "rollback reverted {} of 3; errors: {:?}",
        report.reverted, report.errors
    );
    assert!(report.errors.is_empty(), "errors: {:?}", report.errors);
    assert!(!file_exists(&copy_dst));
    assert!(!directory_exists(&copy_dst_dir));
    assert!(file_exists(&move_src));
    assert!(!file_exists(&move_dst));
    assert_eq!(std::fs::read(&move_src).unwrap(), b"move-data");
}

#[test]
fn feature_16_bit_rot_manifest_create_and_scrub_detects_corruption_missing_and_added() {
    let temp = TestTempDir::new("feat16_manifest");
    let backup = temp.join_str("backup");
    ensure_directory_exists(&format!("{backup}\\docs"));

    let f1 = format!("{backup}\\ok.bin");
    let f2 = format!("{backup}\\docs\\corrupt_me.bin");
    let f3 = format!("{backup}\\vanish.bin");
    create_file_with_content(&f1, b"healthy-bytes");
    create_file_with_content(&f2, b"original-good-data");
    create_file_with_content(&f3, b"will-disappear");

    let manifest_path = PathBuf::from(format!("{backup}\\.supercopy-manifest.jsonl"));
    let count = create_manifest(&backup, &manifest_path, HashAlgo::Sha256, None, |_, _, _| {})
        .expect("create manifest");
    assert_eq!(count, 3);

    // Clean scrub passes.
    let clean = scrub_manifest(&backup, &manifest_path, None, |_, _, _| {}).expect("clean scrub");
    assert!(clean.is_clean());
    assert_eq!(clean.verified_ok, 3);
    assert!(clean.added.is_empty());

    // Introduce 1-byte bit-rot, delete f3, and add an untracked file.
    create_file_with_content(&f2, b"original-g00d-data");
    std::fs::remove_file(&f3).unwrap();
    create_file_with_content(&format!("{backup}\\extra.txt"), b"untracked");

    let dirty = scrub_manifest(&backup, &manifest_path, None, |_, _, _| {}).expect("dirty scrub");
    assert!(!dirty.is_clean());
    assert_eq!(dirty.verified_ok, 1);
    assert_eq!(dirty.corrupted.len(), 1);
    assert!(dirty.corrupted[0].relative_path.ends_with("corrupt_me.bin"));
    assert_ne!(
        dirty.corrupted[0].expected_hash,
        dirty.corrupted[0].actual_hash
    );
    assert_eq!(dirty.missing, vec!["vanish.bin".to_owned()]);
    assert_eq!(dirty.added, vec!["extra.txt".to_owned()]);
}

#[test]
fn feature_13_headless_json_api_formats_events_and_masks_passwords() {
    let mut buf = Vec::new();
    emit_line(&mut buf, &format_started_event(2, 1024, "Diff (Size/Date)")).unwrap();

    let mut progress = CopyProgress::default();
    progress.completed_files = 1;
    progress.total_files = 2;
    progress.completed_bytes = 512;
    progress.total_bytes = 1024;
    progress.current_speed_bps = 12_345.6;
    progress.current_file_name = "report.pdf".to_owned();
    emit_line(&mut buf, &format_progress_event(&progress)).unwrap();

    let mut item = make_item(
        1,
        "ftp://alice:SuperSecretPass@nas.local/a.bin",
        r"C:\Out\a.bin",
        512,
        JobKind::Copy,
    );
    item.state = ItemState::Done;
    item.bytes_transferred = 512;
    emit_line(&mut buf, &format_item_event(&item)).unwrap();

    let preview = compute_diff_preview(&[], &CopyOptions::default());
    emit_line(&mut buf, &format_diff_preview_event(&preview)).unwrap();
    emit_line(&mut buf, &format_network_event(false, "sftp://u:pw@host/dir")).unwrap();
    emit_line(
        &mut buf,
        &format_completed_event(EngineState::Completed, &progress, HeadlessExitCode::Success),
    )
    .unwrap();

    let out = String::from_utf8(buf).unwrap();
    assert_eq!(out.lines().count(), 6);
    assert!(out.contains("\"event\":\"started\""));
    assert!(out.contains("\"percent\":50.00"));
    assert!(out.contains("\"exit_code\":0"));
    assert!(
        !out.contains("SuperSecretPass"),
        "JSON events must mask remote passwords: {out}"
    );
    assert_eq!(
        HeadlessExitCode::from_engine_state(EngineState::Cancelled, 0),
        HeadlessExitCode::Cancelled
    );
}

#[test]
fn feature_17_network_guard_auto_pauses_on_drop_and_resumes_on_reconnect() {
    // Target parsing
    assert_eq!(
        NetworkTarget::from_path("sftp://example.com:2222/data"),
        Some(NetworkTarget::Tcp {
            host: "example.com".to_owned(),
            port: 2222
        })
    );
    assert_eq!(
        NetworkTarget::from_path(r"\\fileserver\share\folder\a.txt"),
        Some(NetworkTarget::UncShare {
            root: r"\\fileserver\share\".to_owned()
        })
    );
    assert_eq!(NetworkTarget::from_path(r"C:\Local\file.txt"), None);

    // Deterministic offline -> pause -> online -> resume lifecycle
    let online = Arc::new(AtomicBool::new(true));
    let pauses = Arc::new(AtomicU32::new(0));
    let resumes = Arc::new(AtomicU32::new(0));

    let o = Arc::clone(&online);
    let p = Arc::clone(&pauses);
    let r = Arc::clone(&resumes);

    let guard = NetworkGuard::start_with_probe(
        NetworkMonitorConfig {
            poll_interval: Duration::from_millis(20),
            probe_timeout: Duration::from_millis(20),
            failure_threshold: 2,
        },
        move || o.load(Ordering::SeqCst),
        move || {
            p.fetch_add(1, Ordering::SeqCst);
        },
        move || {
            r.fetch_add(1, Ordering::SeqCst);
        },
    );

    // Drop connectivity and wait for auto-pause.
    online.store(false, Ordering::SeqCst);
    for _ in 0..40 {
        if guard.is_paused_by_network() {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    assert!(guard.is_paused_by_network());
    assert_eq!(pauses.load(Ordering::SeqCst), 1);

    // Restore connectivity and wait for auto-resume.
    online.store(true, Ordering::SeqCst);
    for _ in 0..40 {
        if !guard.is_paused_by_network() {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    assert!(!guard.is_paused_by_network());
    assert_eq!(resumes.load(Ordering::SeqCst), 1);

    // RAII stop joins cleanly.
    guard.stop();
}
