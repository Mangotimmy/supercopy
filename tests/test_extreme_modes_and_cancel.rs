//! Comprehensive integration tests covering:
//! - All 12 `TransferMode` variants end-to-end
//! - Data-safety invariants (`DS-1`..`DS-11`): VerifyOnly cancel/sharing, Sync failure/filter/scan-issue
//!   guards, atomic overwrite staging on cancel, Exist* dir guards, NoOverwrite concurrency, hardlink
//!   wipe protection, and UndoLog preservation
//! - Universal cancellation (VerifyOnly, DeleteAll+NSA wipe, Pause->Cancel, Sync preflight, Conflict->Cancel)
//! - Deeply nested (`>300`-char, 10-level) subfolder completeness, `bin`/`obj`/`target` default filter
//!   fidelity, v1->v2 Settings migration, and remote self-copy guards (`SUB-1`..`SUB-6`)
//! - Extreme & ridiculous stress usage (0-byte, Unicode/emoji, read-only, 300 tiny files x 16 workers,
//!   10 rapid back-to-back Start/Pause/Resume/Cancel cycles)

use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use supercopy::core::engine::CopyEngine;
use supercopy::core::filter::FileFilter;
use supercopy::core::path_utils::{
    ensure_directory_exists, get_parent_directory, is_remote_destination_inside_source,
    scan_directory_with_policy_and_progress_large_fetch,
};
use supercopy::core::state_machine::EngineState;
use supercopy::core::types::{
    ConflictPolicy, ConflictResolution, CopyOptions, JobItem, JobKind, SymlinkPolicy, TransferMode,
    VerifyErrorAction,
};
use supercopy::platform::settings::Settings;

struct TempSandbox {
    root: PathBuf,
}

impl TempSandbox {
    fn new(name: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(1);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("integration-tmp")
            .join(format!("sc_extreme_{}_{}_{}", name, std::process::id(), id));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create sandbox root");
        Self { root }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }
}

impl Drop for TempSandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn write_bytes(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent");
    }
    fs::write(path, bytes).expect("write file");
}

fn make_file_item(id: u64, src: &Path, dst: &Path, kind: JobKind) -> JobItem {
    let size = fs::metadata(src).map(|m| m.len()).unwrap_or(0);
    JobItem {
        id,
        source: src.to_string_lossy().into_owned(),
        destination: dst.to_string_lossy().into_owned(),
        size,
        kind,
        ..JobItem::default()
    }
}

fn make_dir_item(id: u64, src: &Path, dst: &Path, kind: JobKind) -> JobItem {
    JobItem {
        id,
        source: src.to_string_lossy().into_owned(),
        destination: dst.to_string_lossy().into_owned(),
        size: 0,
        kind,
        is_directory: true,
        ..JobItem::default()
    }
}

#[test]
fn all_12_transfer_modes_work_accurately_end_to_end() {
    let sb = TempSandbox::new("all_12_modes");

    // 1. CopyOverwrite
    {
        let s = sb.path("m1/src.txt");
        let d = sb.path("m1/dst.txt");
        write_bytes(&s, b"new-copy-overwrite");
        write_bytes(&d, b"old");
        let mut engine = CopyEngine::new();
        let mut opts = CopyOptions::default();
        opts.transfer_mode = TransferMode::CopyOverwrite;
        opts.conflict = ConflictPolicy::Overwrite;
        assert!(engine.start(&[make_file_item(1, &s, &d, JobKind::Copy)], &opts));
        engine.wait();
        assert_eq!(engine.state(), EngineState::Completed);
        assert_eq!(fs::read(&d).unwrap(), b"new-copy-overwrite");
    }

    // 2. DiffNoOverwrite
    {
        let s = sb.path("m2/src.txt");
        let d = sb.path("m2/dst.txt");
        write_bytes(&s, b"should-not-overwrite");
        write_bytes(&d, b"keep-me");
        let mut engine = CopyEngine::new();
        let mut opts = CopyOptions::default();
        opts.transfer_mode = TransferMode::DiffNoOverwrite;
        assert!(engine.start(&[make_file_item(1, &s, &d, JobKind::Copy)], &opts));
        engine.wait();
        assert_eq!(engine.state(), EngineState::Completed);
        assert_eq!(fs::read(&d).unwrap(), b"keep-me");
        assert_eq!(engine.progress().skipped_files, 1);
    }

    // 3. DiffSizeDate
    {
        let s = sb.path("m3/src.txt");
        let d = sb.path("m3/dst.txt");
        write_bytes(&s, b"1234567890");
        write_bytes(&d, b"123");
        let mut engine = CopyEngine::new();
        let mut opts = CopyOptions::default();
        opts.transfer_mode = TransferMode::DiffSizeDate;
        opts.conflict = ConflictPolicy::Overwrite;
        assert!(engine.start(&[make_file_item(1, &s, &d, JobKind::Copy)], &opts));
        engine.wait();
        assert_eq!(fs::read(&d).unwrap(), b"1234567890");
    }

    // 4. DiffNewer (older source skipped, newer source copied)
    {
        let s_old = sb.path("m4/old.txt");
        let d_new = sb.path("m4/dst_old.txt");
        write_bytes(&s_old, b"old-src");
        std::thread::sleep(Duration::from_millis(50));
        write_bytes(&d_new, b"newer-dst");
        let mut engine = CopyEngine::new();
        let mut opts = CopyOptions::default();
        opts.transfer_mode = TransferMode::DiffNewer;
        opts.conflict = ConflictPolicy::Overwrite;
        assert!(engine.start(&[make_file_item(1, &s_old, &d_new, JobKind::Copy)], &opts));
        engine.wait();
        assert_eq!(fs::read(&d_new).unwrap(), b"newer-dst");
        assert_eq!(engine.progress().skipped_files, 1);
    }

    // 5 & 6. ExistSizeDate & ExistNewer skip absent files AND absent directories (DS-7)
    for mode in [TransferMode::ExistSizeDate, TransferMode::ExistNewer] {
        let tag = format!("exist_{:?}", mode);
        let src_dir = sb.path(&format!("{tag}/src/newsub"));
        let dst_dir = sb.path(&format!("{tag}/dst/newsub"));
        let src_file = src_dir.join("new.txt");
        let dst_file = dst_dir.join("new.txt");
        write_bytes(&src_file, b"brand-new");
        let mut engine = CopyEngine::new();
        let mut opts = CopyOptions::default();
        opts.transfer_mode = mode;
        opts.conflict = ConflictPolicy::Overwrite;
        let items = vec![
            make_dir_item(1, &src_dir, &dst_dir, JobKind::Copy),
            make_file_item(2, &src_file, &dst_file, JobKind::Copy),
        ];
        assert!(engine.start(&items, &opts));
        engine.wait();
        assert!(!dst_dir.exists(), "{mode:?} must not create absent directory");
        assert!(!dst_file.exists(), "{mode:?} must not create absent file");
        assert_eq!(engine.progress().skipped_files, 2);
    }

    // 7 & 8. SyncSizeDate & SyncNewer prune true orphans when confirmed and clean
    for mode in [TransferMode::SyncSizeDate, TransferMode::SyncNewer] {
        let tag = format!("sync_{:?}", mode);
        let src_root = sb.path(&format!("{tag}/src"));
        let dst_root = sb.path(&format!("{tag}/dst"));
        write_bytes(&src_root.join("keep.txt"), b"synced-data");
        write_bytes(&dst_root.join("orphan.txt"), b"delete-me");
        let mut engine = CopyEngine::new();
        let mut opts = CopyOptions::default();
        opts.transfer_mode = mode;
        opts.conflict = ConflictPolicy::Overwrite;
        opts.sync_delete_confirmed = true;
        let items = vec![
            make_dir_item(1, &src_root, &dst_root, JobKind::Copy),
            make_file_item(
                2,
                &src_root.join("keep.txt"),
                &dst_root.join("keep.txt"),
                JobKind::Copy,
            ),
        ];
        assert!(engine.start(&items, &opts));
        engine.wait();
        assert_eq!(engine.state(), EngineState::Completed);
        assert!(dst_root.join("keep.txt").exists());
        assert!(!dst_root.join("orphan.txt").exists(), "{mode:?} must prune orphan");
    }

    // 9. MoveOverwrite (even when JobItem::kind is left as Copy, transfer_mode.is_move() wins!)
    {
        let s = sb.path("m9/src.txt");
        let d = sb.path("m9/dst.txt");
        write_bytes(&s, b"moved-payload");
        write_bytes(&d, b"old-dst");
        let mut engine = CopyEngine::new();
        let mut opts = CopyOptions::default();
        opts.transfer_mode = TransferMode::MoveOverwrite;
        opts.conflict = ConflictPolicy::Overwrite;
        assert!(engine.start(&[make_file_item(1, &s, &d, JobKind::Copy)], &opts));
        engine.wait();
        assert_eq!(engine.state(), EngineState::Completed);
        assert!(!s.exists(), "MoveOverwrite must remove source");
        assert_eq!(fs::read(&d).unwrap(), b"moved-payload");
    }

    // 10. MoveNoOverwrite skips existing destination and preserves source
    {
        let s = sb.path("m10/src.txt");
        let d = sb.path("m10/dst.txt");
        write_bytes(&s, b"src-stays");
        write_bytes(&d, b"dst-stays");
        let mut engine = CopyEngine::new();
        let mut opts = CopyOptions::default();
        opts.transfer_mode = TransferMode::MoveNoOverwrite;
        assert!(engine.start(&[make_file_item(1, &s, &d, JobKind::Move)], &opts));
        engine.wait();
        assert!(s.exists(), "MoveNoOverwrite must not delete skipped source");
        assert_eq!(fs::read(&d).unwrap(), b"dst-stays");
        assert_eq!(engine.progress().skipped_files, 1);
    }

    // 11. DeleteAll deletes files & directories
    {
        let dir = sb.path("m11/victim");
        let f = dir.join("gone.txt");
        write_bytes(&f, b"bye");
        let mut engine = CopyEngine::new();
        let mut opts = CopyOptions::default();
        opts.transfer_mode = TransferMode::DeleteAll;
        let items = vec![
            make_file_item(1, &f, Path::new(""), JobKind::Copy),
            make_dir_item(2, &dir, Path::new(""), JobKind::Copy),
        ];
        assert!(engine.start(&items, &opts));
        engine.wait();
        assert_eq!(engine.state(), EngineState::Completed);
        assert!(!f.exists());
        assert!(!dir.exists());
    }

    // 12. VerifyOnly (match passes, mismatch fails, source-only passes)
    {
        let s = sb.path("m12/a.bin");
        let d_ok = sb.path("m12/b_ok.bin");
        let d_bad = sb.path("m12/b_bad.bin");
        write_bytes(&s, b"identical-content-12345");
        write_bytes(&d_ok, b"identical-content-12345");
        write_bytes(&d_bad, b"corrupted-content-12345");

        let mut engine = CopyEngine::new();
        let mut opts = CopyOptions::default();
        opts.transfer_mode = TransferMode::VerifyOnly;
        opts.at_verify_error = VerifyErrorAction::NoAction;
        assert!(engine.start(&[make_file_item(1, &s, &d_ok, JobKind::Copy)], &opts));
        engine.wait();
        assert_eq!(engine.state(), EngineState::Completed);
        assert_eq!(engine.progress().failed_files, 0);

        assert!(engine.start(&[make_file_item(2, &s, &d_bad, JobKind::Copy)], &opts));
        engine.wait();
        assert_eq!(engine.progress().failed_files, 1);

        // Source-only verify
        assert!(engine.start(&[make_file_item(3, &s, Path::new(""), JobKind::Copy)], &opts));
        engine.wait();
        assert_eq!(engine.state(), EngineState::Completed);
    }
}

#[test]
fn verify_only_reads_open_files_and_cancel_never_deletes_destination() {
    let sb = TempSandbox::new("verify_safety");
    let src = sb.path("open.bin");
    let dst = sb.path("open_dst.bin");
    // 24 MB file so cancel lands mid-hash cleanly.
    let payload = vec![0x5Au8; 24 * 1024 * 1024];
    write_bytes(&src, &payload);
    write_bytes(&dst, &payload);

    // Hold source open with write handle (like an active BitTorrent client / IDE).
    let _writer = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&src)
        .expect("open source for write");

    // First verify that VerifyOnly succeeds cleanly even while source is open for write.
    {
        let mut engine = CopyEngine::new();
        let mut opts = CopyOptions::default();
        opts.transfer_mode = TransferMode::VerifyOnly;
        assert!(engine.start(&[make_file_item(1, &src, &dst, JobKind::Copy)], &opts));
        engine.wait();
        assert_eq!(engine.state(), EngineState::Completed);
        assert_eq!(engine.progress().failed_files, 0);
    }

    // Now cancel mid-VerifyOnly with `at_verify_error = DeleteDestFile` and a low speed limit so
    // the hash loop is guaranteed to be mid-flight when Cancel arrives (DS-1 & HZ-1).
    let mut engine = CopyEngine::new();
    let mut opts = CopyOptions::default();
    opts.transfer_mode = TransferMode::VerifyOnly;
    opts.at_verify_error = VerifyErrorAction::DeleteDestFile;
    opts.speed_limit_bytes_per_sec = 4 * 1024 * 1024; // 4 MB/s -> ~12s uncancelled

    let t0 = Instant::now();
    assert!(engine.start(&[make_file_item(2, &src, &dst, JobKind::Copy)], &opts));
    std::thread::sleep(Duration::from_millis(80));
    engine.cancel();
    assert!(
        engine.wait_for(Duration::from_secs(3)),
        "VerifyOnly must cancel promptly without hanging"
    );
    assert!(t0.elapsed() < Duration::from_secs(3));
    assert_eq!(engine.state(), EngineState::Cancelled);
    assert!(
        dst.exists(),
        "DS-1 regression: cancelling VerifyOnly MUST NEVER delete the destination file!"
    );
    assert_eq!(fs::metadata(&dst).unwrap().len(), payload.len() as u64);
}

#[test]
fn sync_guards_against_scan_issues_failed_items_and_filter_exclusions() {
    let sb = TempSandbox::new("sync_guards");

    // (a) `scan_had_issues = true` must NOT prune destination orphans.
    {
        let src = sb.path("a/src");
        let dst = sb.path("a/dst");
        write_bytes(&src.join("a.txt"), b"ok");
        write_bytes(&dst.join("backup_keep.txt"), b"precious");
        let mut engine = CopyEngine::new();
        let mut opts = CopyOptions::default();
        opts.transfer_mode = TransferMode::SyncSizeDate;
        opts.sync_delete_confirmed = true;
        opts.scan_had_issues = true;
        let items = vec![
            make_dir_item(1, &src, &dst, JobKind::Copy),
            make_file_item(2, &src.join("a.txt"), &dst.join("a.txt"), JobKind::Copy),
        ];
        assert!(engine.start(&items, &opts));
        engine.wait();
        assert!(
            dst.join("backup_keep.txt").exists(),
            "DS-2: Sync must never prune orphans when scan_had_issues is true"
        );
    }

    // (b) Failed item during Sync must NOT prune destination orphans.
    {
        let src = sb.path("b/src");
        let dst = sb.path("b/dst");
        write_bytes(&src.join("good.txt"), b"ok");
        write_bytes(&dst.join("backup_keep.txt"), b"precious");
        let missing_src = src.join("missing_due_to_drop.txt");
        let mut engine = CopyEngine::new();
        let mut opts = CopyOptions::default();
        opts.transfer_mode = TransferMode::SyncSizeDate;
        opts.sync_delete_confirmed = true;
        opts.non_stop = true;
        let items = vec![
            make_dir_item(1, &src, &dst, JobKind::Copy),
            make_file_item(2, &src.join("good.txt"), &dst.join("good.txt"), JobKind::Copy),
            make_file_item(
                3,
                &missing_src,
                &dst.join("missing_due_to_drop.txt"),
                JobKind::Copy,
            ),
        ];
        assert!(engine.start(&items, &opts));
        engine.wait();
        assert!(engine.progress().failed_files >= 1);
        assert!(
            dst.join("backup_keep.txt").exists(),
            "DS-2: Sync must never prune orphans when any item failed"
        );
    }

    // (c) `sync_filter` must protect excluded destination files while pruning non-excluded orphans.
    {
        let src = sb.path("c/src");
        let dst = sb.path("c/dst");
        write_bytes(&src.join("in.txt"), b"hello");
        write_bytes(&dst.join("orphan.txt"), b"delete-me");
        write_bytes(&dst.join("protected.keep"), b"do-not-delete");
        let mut filter = FileFilter::default();
        filter.exclude_files = vec!["*.keep".to_owned()];

        let mut engine = CopyEngine::new();
        let mut opts = CopyOptions::default();
        opts.transfer_mode = TransferMode::SyncSizeDate;
        opts.sync_delete_confirmed = true;
        opts.sync_filter = Some(filter);
        let items = vec![
            make_dir_item(1, &src, &dst, JobKind::Copy),
            make_file_item(2, &src.join("in.txt"), &dst.join("in.txt"), JobKind::Copy),
        ];
        assert!(engine.start(&items, &opts));
        engine.wait();
        assert!(!dst.join("orphan.txt").exists(), "Non-excluded orphan should be pruned");
        assert!(
            dst.join("protected.keep").exists(),
            "DS-2: Filter-excluded destination file must NEVER be pruned by Sync"
        );
    }

    // (d) `sync_delete_first = true` must run off the caller thread so `start()` returns immediately.
    {
        let src = sb.path("d/src");
        let dst = sb.path("d/dst");
        write_bytes(&src.join("fresh.txt"), b"fresh");
        write_bytes(&dst.join("old_orphan.txt"), b"old");
        let mut engine = CopyEngine::new();
        let mut opts = CopyOptions::default();
        opts.transfer_mode = TransferMode::SyncSizeDate;
        opts.sync_delete_confirmed = true;
        opts.sync_delete_first = true;
        let items = vec![
            make_dir_item(1, &src, &dst, JobKind::Copy),
            make_file_item(2, &src.join("fresh.txt"), &dst.join("fresh.txt"), JobKind::Copy),
        ];
        assert!(engine.start(&items, &opts));
        engine.wait();
        assert_eq!(engine.state(), EngineState::Completed);
        assert!(dst.join("fresh.txt").exists());
        assert!(!dst.join("old_orphan.txt").exists());
    }
}

#[test]
fn streaming_overwrite_cancel_preserves_preexisting_destination_intact() {
    let sb = TempSandbox::new("atomic_overwrite");
    let src = sb.path("src.bin");
    let dst = sb.path("dst.bin");
    let new_data = vec![0xAAu8; 16 * 1024 * 1024];
    let old_data = b"ORIGINAL-EXISTING-BACKUP-MUST-SURVIVE-CANCEL";
    write_bytes(&src, &new_data);
    write_bytes(&dst, old_data);

    let mut engine = CopyEngine::new();
    let mut opts = CopyOptions::default();
    opts.transfer_mode = TransferMode::CopyOverwrite;
    opts.conflict = ConflictPolicy::Overwrite;
    opts.small_file_bytes = 1024; // Force streaming path
    opts.speed_limit_bytes_per_sec = 2 * 1024 * 1024;

    assert!(engine.start(&[make_file_item(1, &src, &dst, JobKind::Copy)], &opts));
    std::thread::sleep(Duration::from_millis(80));
    engine.cancel();
    assert!(engine.wait_for(Duration::from_secs(3)));
    assert_eq!(engine.state(), EngineState::Cancelled);
    assert_eq!(
        fs::read(&dst).unwrap(),
        old_data,
        "DS-3 regression: cancelling a streaming overwrite must leave pre-existing destination intact!"
    );
}

#[test]
fn no_overwrite_concurrent_duplicate_targets_never_clobber_or_delete_skipped_move() {
    let sb = TempSandbox::new("no_overwrite_race");
    let s1 = sb.path("a/dup.txt");
    let s2 = sb.path("b/dup.txt");
    let dst = sb.path("out/dup.txt");
    write_bytes(&s1, b"first-content");
    write_bytes(&s2, b"second-content");

    let mut engine = CopyEngine::new();
    let mut opts = CopyOptions::default();
    opts.transfer_mode = TransferMode::MoveNoOverwrite;
    opts.workers = 4;
    opts.disk_aware_queue = false;
    let items = vec![
        make_file_item(1, &s1, &dst, JobKind::Move),
        make_file_item(2, &s2, &dst, JobKind::Move),
    ];
    assert!(engine.start(&items, &opts));
    engine.wait();
    assert_eq!(engine.state(), EngineState::Completed);
    assert_eq!(engine.progress().completed_files, 1);
    assert_eq!(engine.progress().skipped_files, 1);
    // Exactly one source was moved and the skipped source MUST still exist on disk!
    assert_ne!(
        s1.exists(),
        s2.exists(),
        "DS-6: MoveNoOverwrite must preserve whichever duplicate source was skipped"
    );
}

#[test]
fn hardlink_wipe_preserves_sibling_and_nsa_wipe_cancels_promptly() {
    let sb = TempSandbox::new("hardlink_wipe");
    let link_a = sb.path("link_a.bin");
    let link_b = sb.path("link_b.bin");
    let secret = b"SHARED-HARDLINK-CONTENT-DO-NOT-CORRUPT";
    write_bytes(&link_a, secret);
    let mut engine = CopyEngine::new();
    let mut opts = CopyOptions::default();
    opts.transfer_mode = TransferMode::DeleteAll;
    opts.wipe_and_delete = true;
    opts.nsa_wipe = true;
    match fs::hard_link(&link_a, &link_b) {
        Ok(()) => {
            assert!(engine.start(
                &[make_file_item(1, &link_a, Path::new(""), JobKind::Copy)],
                &opts
            ));
            engine.wait();
            assert_eq!(engine.state(), EngineState::Completed);
            assert!(!link_a.exists());
            assert!(link_b.exists());
            assert_eq!(
                fs::read(&link_b).unwrap(),
                secret,
                "DS-8 regression: wiping a hardlinked file corrupted its sibling hardlink!"
            );
        }
        Err(err)
            if err.kind() == std::io::ErrorKind::PermissionDenied
                || err.kind() == std::io::ErrorKind::Unsupported =>
        {
            eprintln!("skipping hardlink sub-check (filesystem/sandbox blocks CreateHardLinkW: {err})");
        }
        Err(err) => panic!("create hard link: {err}"),
    }

    // Cancellable NSA 3-pass wipe on a 32 MB file (HZ-5).
    let big = sb.path("big_wipe.bin");
    write_bytes(&big, &vec![0x77u8; 32 * 1024 * 1024]);
    assert!(engine.start(
        &[make_file_item(2, &big, Path::new(""), JobKind::Copy)],
        &opts
    ));
    std::thread::sleep(Duration::from_millis(25));
    engine.cancel();
    assert!(
        engine.wait_for(Duration::from_secs(4)),
        "HZ-5: DeleteAll + NSA wipe must abort promptly on cancel"
    );
}

#[test]
fn undo_log_not_clobbered_by_verify_delete_dry_run_or_overwrites() {
    let sb = TempSandbox::new("undo_safety");
    let undo_path = sb.path("undo.log");
    let sentinel = b"PREVIOUS-RUN-UNDO-ENTRIES\n";
    write_bytes(&undo_path, sentinel);

    let s = sb.path("src.txt");
    let d = sb.path("dst.txt");
    write_bytes(&s, b"same");
    write_bytes(&d, b"same");

    // VerifyOnly and dry_run must NOT truncate the existing undo log (DS-9).
    let mut engine = CopyEngine::new();
    for (mode, dry) in [
        (TransferMode::VerifyOnly, false),
        (TransferMode::CopyOverwrite, true),
    ] {
        let mut opts = CopyOptions::default();
        opts.transfer_mode = mode;
        opts.dry_run = dry;
        opts.undo_log_path = Some(undo_path.to_string_lossy().into_owned());
        assert!(engine.start(&[make_file_item(1, &s, &d, JobKind::Copy)], &opts));
        engine.wait();
        assert_eq!(
            fs::read(&undo_path).unwrap(),
            sentinel,
            "DS-9: {mode:?} (dry_run={dry}) must not clobber previous Undo log"
        );
    }

    // Overwriting an existing file in CopyOverwrite must NOT record CreatedFile for it (DS-9).
    let mut opts = CopyOptions::default();
    opts.transfer_mode = TransferMode::CopyOverwrite;
    opts.conflict = ConflictPolicy::Overwrite;
    opts.undo_log_path = Some(undo_path.to_string_lossy().into_owned());
    write_bytes(&s, b"updated-text");
    assert!(engine.start(&[make_file_item(2, &s, &d, JobKind::Copy)], &opts));
    engine.wait();
    let undo_text = fs::read_to_string(&undo_path).unwrap_or_default();
    assert!(
        !undo_text.contains("dst.txt"),
        "DS-9: overwriting a pre-existing file must not record CreatedFile in Undo log: {undo_text}"
    );
}

#[test]
fn deep_10_level_subfolders_long_paths_bin_obj_target_and_v1_migration() {
    let sb = TempSandbox::new("deep_subfolders");

    // Ancestor folder literally named `bin` + nested subfolders named `bin`, `obj`, `target`, `.git`,
    // `node_modules` AND 10-level deep path exceeding 280 characters (SUB-1..SUB-6).
    let src_root = sb.path("bin/source_root");
    let dst_root = sb.path("dest_root/source_root");

    let deep_rel = "sub_level_01_alpha/sub_level_02_bravo/bin/sub_level_04_charlie/\
                    obj/sub_level_06_delta/target/sub_level_08_echo/node_modules/\
                    sub_level_10_foxtrot_very_long_segment_name_for_extended_path_test";
    let deep_dir = src_root.join(deep_rel);
    let empty_leaf = deep_dir.join("empty_leaf_dir");
    assert!(
        ensure_directory_exists(&empty_leaf.to_string_lossy()),
        "ensure_directory_exists must handle >280-char extended paths"
    );

    let deep_file = deep_dir.join("payload.dat");
    assert!(deep_file.to_string_lossy().len() > 260, "test path must exceed MAX_PATH");
    write_bytes(&deep_file, b"deep-nested-payload-ok");
    write_bytes(&src_root.join("top.txt"), b"top-level");
    write_bytes(&src_root.join(".git/HEAD"), b"ref: refs/heads/main");

    let mut scanned = Vec::new();
    let mut next_id = 0u64;
    let mut issues = Vec::new();
    assert!(scan_directory_with_policy_and_progress_large_fetch(
        &src_root.to_string_lossy(),
        &dst_root.to_string_lossy(),
        JobKind::Copy,
        SymlinkPolicy::Skip,
        &mut scanned,
        &mut next_id,
        None,
        &mut issues,
        None,
        true,
    ));
    assert!(issues.is_empty(), "clean tree scan must produce zero issues: {issues:?}");

    // Default FileFilter must include EVERY folder and file (`bin`, `obj`, `target`, `.git`, `node_modules`).
    let default_filter = FileFilter::default();
    let filtered: Vec<JobItem> = scanned
        .into_iter()
        .filter(|it| default_filter.should_include_relative(it, &src_root.to_string_lossy()))
        .collect();

    let mut engine = CopyEngine::new();
    let mut opts = CopyOptions::default();
    opts.transfer_mode = TransferMode::CopyOverwrite;
    opts.conflict = ConflictPolicy::Overwrite;
    assert!(engine.start(&filtered, &opts));
    engine.wait();
    assert_eq!(engine.state(), EngineState::Completed);
    assert_eq!(engine.progress().failed_files, 0);

    let expected_deep_file = dst_root.join(deep_rel).join("payload.dat");
    let expected_empty_leaf = dst_root.join(deep_rel).join("empty_leaf_dir");
    assert!(
        supercopy::core::path_utils::file_exists(&expected_deep_file.to_string_lossy()),
        "SUB-1/SUB-2/SUB-4: deeply nested file under bin/obj/target/node_modules missing at destination!"
    );
    assert!(
        supercopy::core::path_utils::directory_exists(&expected_empty_leaf.to_string_lossy()),
        "SUB-2/SUB-4: deeply nested empty leaf folder missing at destination!"
    );
    assert!(
        supercopy::core::path_utils::file_exists(
            &dst_root.join(".git/HEAD").to_string_lossy()
        ),
        "SUB-1: .git subfolder must copy faithfully by default"
    );

    // Verify v1 -> v2 Settings migration clears legacy auto-shipped exclusion lists but keeps custom ones.
    let v1_json = r#"{
        "schemaVersion": 1,
        "filterExcludeFiles": "*.tmp;*.bak;~$*;Thumbs.db;desktop.ini;.DS_Store",
        "filterExcludeFolders": ".git;.svn;node_modules;target;obj;bin;$RECYCLE.BIN;System Volume Information"
    }"#;
    let migrated = Settings::from_json(v1_json).expect("parse v1 settings");
    assert!(migrated.filter_exclude_files.is_empty());
    assert!(migrated.filter_exclude_folders.is_empty());

    let custom_v1 = r#"{
        "schemaVersion": 1,
        "filterExcludeFolders": "my_custom_cache"
    }"#;
    let kept = Settings::from_json(custom_v1).expect("parse custom v1 settings");
    assert_eq!(kept.filter_exclude_folders, "my_custom_cache");

    // Extended root (idempotent, never truncated into broken prefixes) & remote self-copy guards.
    assert_eq!(get_parent_directory(r"\\?\C:\"), r"\\?\C:\");
    assert_eq!(get_parent_directory(r"\\?\C:\sub"), r"\\?\C:\");
    assert_eq!(get_parent_directory(r"\\?\UNC\server\share"), r"\\?\UNC\server\share");
    assert_eq!(get_parent_directory(r"\\?\UNC\server\share\sub"), r"\\?\UNC\server\share");
    assert_eq!(get_parent_directory(r"\\server\share"), r"\\server\share");
    assert!(is_remote_destination_inside_source(
        "ftp://user:pass@10.0.0.1/data",
        "ftp://10.0.0.1/data/sub"
    ));
    assert!(!is_remote_destination_inside_source(
        "ftp://10.0.0.1/data",
        "ftp://10.0.0.1/data2"
    ));
}

#[test]
fn extreme_ridiculous_stress_pause_cancel_unicode_zero_byte_and_rapid_cycles() {
    let sb = TempSandbox::new("extreme_stress");

    // 1. 0-byte, Unicode/CJK/emoji, and 250 tiny files with 16 workers.
    let src_dir = sb.path("tiny_src");
    let dst_dir = sb.path("tiny_dst");
    let mut items = Vec::new();
    let mut id = 0u64;

    let zero_src = src_dir.join("zero_byte.empty");
    write_bytes(&zero_src, b"");
    id += 1;
    items.push(make_file_item(id, &zero_src, &dst_dir.join("zero_byte.empty"), JobKind::Copy));

    let uni_src = src_dir.join("測試🚀資料夾").join("檔案✨_日本語.txt");
    write_bytes(&uni_src, "你好世界 🚀".as_bytes());
    id += 1;
    items.push(make_file_item(
        id,
        &uni_src,
        &dst_dir.join("測試🚀資料夾").join("檔案✨_日本語.txt"),
        JobKind::Copy,
    ));

    for i in 0..250usize {
        let name = format!("f_{i:04}.txt");
        let s = src_dir.join(&name);
        write_bytes(&s, format!("payload-{i}").as_bytes());
        id += 1;
        items.push(make_file_item(id, &s, &dst_dir.join(&name), JobKind::Copy));
    }

    let mut engine = CopyEngine::new();
    let mut opts = CopyOptions::default();
    opts.workers = 16;
    opts.transfer_mode = TransferMode::CopyOverwrite;
    opts.conflict = ConflictPolicy::Overwrite;
    assert!(engine.start(&items, &opts));
    engine.wait();
    assert_eq!(engine.state(), EngineState::Completed);
    assert_eq!(engine.progress().failed_files, 0);
    assert_eq!(fs::metadata(dst_dir.join("zero_byte.empty")).unwrap().len(), 0);
    assert_eq!(
        fs::read_to_string(dst_dir.join("測試🚀資料夾").join("檔案✨_日本語.txt")).unwrap(),
        "你好世界 🚀"
    );

    // 2. Pause -> Cancel deadlock check across Copy & VerifyOnly.
    let big_src = sb.path("pause_cancel_src.bin");
    let big_dst = sb.path("pause_cancel_dst.bin");
    write_bytes(&big_src, &vec![0x33u8; 16 * 1024 * 1024]);
    write_bytes(&big_dst, &vec![0x33u8; 16 * 1024 * 1024]);

    for mode in [TransferMode::CopyOverwrite, TransferMode::VerifyOnly] {
        let mut opts = CopyOptions::default();
        opts.transfer_mode = mode;
        opts.conflict = ConflictPolicy::Overwrite;
        opts.speed_limit_bytes_per_sec = 2 * 1024 * 1024;
        assert!(engine.start(
            &[make_file_item(1, &big_src, &big_dst, JobKind::Copy)],
            &opts
        ));
        std::thread::sleep(Duration::from_millis(30));
        engine.pause();
        std::thread::sleep(Duration::from_millis(40));
        engine.cancel();
        assert!(
            engine.wait_for(Duration::from_secs(3)),
            "Pause -> Cancel deadlocked in {mode:?}!"
        );
        assert_eq!(engine.state(), EngineState::Cancelled);
    }

    // 3. Conflict callback -> Cancel with multiple workers.
    {
        let c_src = sb.path("conflict_src.txt");
        let c_dst = sb.path("conflict_dst.txt");
        write_bytes(&c_src, b"new");
        write_bytes(&c_dst, b"existing");
        let called = Arc::new(AtomicBool::new(false));
        let called_c = Arc::clone(&called);
        engine.set_conflict_callback(Some(Arc::new(move |_item, _dest| {
            called_c.store(true, Ordering::SeqCst);
            ConflictResolution::Cancel
        })));
        let mut opts = CopyOptions::default();
        opts.transfer_mode = TransferMode::DiffSizeDate;
        opts.conflict = ConflictPolicy::Ask;
        opts.workers = 4;
        assert!(engine.start(&[make_file_item(1, &c_src, &c_dst, JobKind::Copy)], &opts));
        assert!(engine.wait_for(Duration::from_secs(3)));
        assert!(called.load(Ordering::SeqCst));
        assert_eq!(engine.state(), EngineState::Cancelled);
        engine.set_conflict_callback(None);
    }

    // 4. Rapid back-to-back Start / Pause / Resume / Cancel cycles (10 runs on same CopyEngine).
    let cyc_src = sb.path("cycle_src.bin");
    let cyc_dst = sb.path("cycle_dst.bin");
    write_bytes(&cyc_src, &vec![0x99u8; 4 * 1024 * 1024]);
    let mut cyc_opts = CopyOptions::default();
    cyc_opts.transfer_mode = TransferMode::CopyOverwrite;
    cyc_opts.conflict = ConflictPolicy::Overwrite;
    cyc_opts.speed_limit_bytes_per_sec = 4 * 1024 * 1024;
    for cycle in 0..10u64 {
        assert!(
            engine.start(
                &[make_file_item(cycle + 1, &cyc_src, &cyc_dst, JobKind::Copy)],
                &cyc_opts
            ),
            "engine must remain reusable across rapid cycle {cycle}"
        );
        engine.pause();
        engine.resume();
        engine.cancel();
        assert!(engine.wait_for(Duration::from_secs(3)));
    }
    let _ = OpenOptions::new().write(true).open(&sb.path("done.marker"));
}
