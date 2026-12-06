//! Integration test: CopyEngine execution, streaming, pause/resume, cancel, move, and verify
//! Port of `tests/test_copy_engine.cpp`.

mod common;
use common::{compare_file_contents, create_file_with_pattern, TestTempDir};

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use supercopy::core::engine::{
    arm_cancel_after_first_chunk, clear_cancel_after_first_chunk,
    clear_direct_io_failure_injection, direct_io_stats, inject_direct_io_failure,
    reset_direct_io_stats, volume_sector_size_for_path, CopyEngine, DirectIoFailureStage,
};
use supercopy::core::metadata::{get_attributes, get_timestamps, set_attributes};
use supercopy::core::path_utils::{
    directory_exists, ensure_directory_exists, file_exists, get_file_size, is_same_path_syntactic,
};
use supercopy::core::state_machine::EngineState;
use supercopy::core::types::{
    ConflictPolicy, CopyOptions, CopyProgress, ItemState, JobItem, JobKind, TransferMode,
    VerifyErrorAction,
};
use windows::Win32::Foundation::{ERROR_DISK_FULL, ERROR_INVALID_PARAMETER};
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_READONLY, FILE_FLAG_NO_BUFFERING};

fn make_item(id: u64, src: &str, dst: &str, size: u64, kind: JobKind) -> JobItem {
    JobItem {
        id,
        source: src.to_string(),
        destination: dst.to_string(),
        size,
        kind,
        ..JobItem::default()
    }
}

#[test]
fn copy_engine_streaming_copy_and_verification() {
    let temp_dir = TestTempDir::new("engine_stream");
    let src = temp_dir.join_str("stream_src.bin");
    let dst = temp_dir.join_str("stream_dst.bin");

    let file_size = 1024 * 1024 + 128 * 1024; // >1 MB streaming
    create_file_with_pattern(&src, file_size);

    let options = CopyOptions {
        workers: 1,
        buffer_bytes: 64 * 1024,
        small_file_bytes: 0, // Force streaming loop
        verify: true,
        ..CopyOptions::default()
    };

    let mut engine = CopyEngine::new();
    let items = [make_item(1, &src, &dst, file_size as u64, JobKind::Copy)];
    assert!(engine.start(&items, &options));
    engine.wait();

    assert_eq!(engine.state(), EngineState::Completed);
    assert!(file_exists(&dst));
    assert_eq!(get_file_size(&dst), file_size as u64);
    assert!(compare_file_contents(&src, &dst));
}

#[test]
fn copy_engine_small_file_fast_path() {
    let temp_dir = TestTempDir::new("engine_small");
    let src = temp_dir.join_str("small_src.bin");
    let dst = temp_dir.join_str("small_dst.bin");

    let file_size = 4 * 1024; // 4 KB (<= 256 KB fast path)
    create_file_with_pattern(&src, file_size);

    let options = CopyOptions {
        workers: 1,
        small_file_bytes: 256 * 1024,
        verify: true,
        ..CopyOptions::default()
    };

    let mut engine = CopyEngine::new();
    let items = [make_item(2, &src, &dst, file_size as u64, JobKind::Copy)];
    assert!(engine.start(&items, &options));
    engine.wait();

    assert_eq!(engine.state(), EngineState::Completed);
    assert!(file_exists(&dst));
    assert_eq!(get_file_size(&dst), file_size as u64);
    assert!(compare_file_contents(&src, &dst));
}

#[test]
fn copy_engine_zero_byte_file_copy() {
    let temp_dir = TestTempDir::new("engine_zero");
    let src = temp_dir.join_str("zero_src.txt");
    let dst = temp_dir.join_str("zero_dst.txt");

    create_file_with_pattern(&src, 0);

    let options = CopyOptions {
        workers: 1,
        small_file_bytes: 0,
        ..CopyOptions::default()
    };

    let mut engine = CopyEngine::new();
    let items = [make_item(3, &src, &dst, 0, JobKind::Copy)];
    assert!(engine.start(&items, &options));
    engine.wait();

    assert_eq!(engine.state(), EngineState::Completed);
    assert!(file_exists(&dst));
    assert_eq!(get_file_size(&dst), 0);
}

#[test]
fn copy_engine_same_volume_move() {
    let temp_dir = TestTempDir::new("engine_move");
    let src = temp_dir.join_str("move_src.bin");
    let dst = temp_dir.join_str("move_dst.bin");

    let file_size = 256 * 1024;
    create_file_with_pattern(&src, file_size);

    let options = CopyOptions {
        workers: 1,
        ..CopyOptions::default()
    };

    let mut engine = CopyEngine::new();
    let items = [make_item(4, &src, &dst, file_size as u64, JobKind::Move)];
    assert!(engine.start(&items, &options));
    engine.wait();

    assert_eq!(engine.state(), EngineState::Completed);
    assert!(!file_exists(&src));
    assert!(file_exists(&dst));
    assert_eq!(get_file_size(&dst), file_size as u64);
}

#[test]
fn copy_engine_directory_tree_move_finalize() {
    let temp_dir = TestTempDir::new("engine_tree_move");
    let src_dir = temp_dir.join_str("src_tree");
    let dst_dir = temp_dir.join_str("dst_tree");
    let src_sub = format!("{src_dir}\\sub");
    let dst_sub = format!("{dst_dir}\\sub");

    assert!(ensure_directory_exists(&src_sub));
    let src_file = format!("{src_sub}\\file.txt");
    let dst_file = format!("{dst_sub}\\file.txt");
    create_file_with_pattern(&src_file, 1024);

    let items = vec![
        JobItem {
            id: 10,
            source: src_dir.clone(),
            destination: dst_dir.clone(),
            is_directory: true,
            kind: JobKind::Move,
            ..JobItem::default()
        },
        JobItem {
            id: 11,
            source: src_sub.clone(),
            destination: dst_sub.clone(),
            is_directory: true,
            kind: JobKind::Move,
            ..JobItem::default()
        },
        JobItem {
            id: 12,
            source: src_file.clone(),
            destination: dst_file.clone(),
            is_directory: false,
            size: 1024,
            kind: JobKind::Move,
            ..JobItem::default()
        },
    ];

    let mut engine = CopyEngine::new();
    let default_opts = CopyOptions::default();
    assert!(engine.start(&items, &default_opts));
    engine.wait();

    assert_eq!(engine.state(), EngineState::Completed);
    assert!(file_exists(&dst_file));
    assert!(!file_exists(&src_file));
    assert!(!supercopy::core::path_utils::directory_exists(&src_dir));
}

#[test]
fn copy_engine_pause_and_resume() {
    let temp_dir = TestTempDir::new("engine_pause");
    let src = temp_dir.join_str("pause_src.bin");
    let dst = temp_dir.join_str("pause_dst.bin");

    let file_size = 8 * 1024 * 1024; // 8 MB
    create_file_with_pattern(&src, file_size);

    let options = CopyOptions {
        workers: 1,
        buffer_bytes: 64 * 1024,
        small_file_bytes: 0,
        ..CopyOptions::default()
    };

    let mut engine = CopyEngine::new();
    let requested = Arc::new(AtomicBool::new(false));
    let signaled = Arc::new((Mutex::new(false), Condvar::new()));

    let req_clone = Arc::clone(&requested);
    let sig_clone = Arc::clone(&signaled);

    // Set callback to pause on first progress
    engine.set_progress_callback(Some(Arc::new(move |progress: &CopyProgress| {
        if progress.completed_bytes > 0 && !req_clone.swap(true, Ordering::SeqCst) {
            let (lock, cvar) = &*sig_clone;
            let mut s = lock.lock().unwrap();
            *s = true;
            cvar.notify_all();
        }
    })));

    let items = [make_item(5, &src, &dst, file_size as u64, JobKind::Copy)];
    assert!(engine.start(&items, &options));

    // Wait until progress was detected, then pause
    let (lock, cvar) = &*signaled;
    let mut s = lock.lock().unwrap();
    while !*s {
        s = cvar.wait_timeout(s, Duration::from_secs(5)).unwrap().0;
    }
    engine.pause();

    assert!(engine.is_paused());
    assert_eq!(engine.state(), EngineState::Paused);

    engine.resume();
    assert!(!engine.is_paused());

    engine.wait();
    assert_eq!(engine.state(), EngineState::Completed);
    assert!(file_exists(&dst));
    assert_eq!(get_file_size(&dst), file_size as u64);
    assert!(compare_file_contents(&src, &dst));
}

#[test]
fn copy_engine_cancel_with_partial_cleanup() {
    let _scope = DirectIoTestScope::new();
    let temp_dir = TestTempDir::new("engine_cancel");
    let src = temp_dir.join_str("cancel_src.bin");
    let dst = temp_dir.join_str("cancel_dst.bin");

    let file_size = 4 * 1024 * 1024;
    create_file_with_pattern(&src, file_size);

    let options = CopyOptions {
        workers: 1,
        buffer_bytes: 32 * 1024,
        small_file_bytes: 0,
        ..CopyOptions::default()
    };

    // Deterministic worker-driven cancel: the engine cancels itself right after the first chunk
    // for this item id, so no wall-clock polling or throttling is needed.
    arm_cancel_after_first_chunk(6);
    let mut engine = CopyEngine::new();
    let items = [make_item(6, &src, &dst, file_size as u64, JobKind::Copy)];
    assert!(engine.start(&items, &options));
    engine.wait();

    assert!(engine.is_cancelled());
    assert_eq!(engine.state(), EngineState::Cancelled);
    // Partial file MUST be removed on cancel
    assert!(!file_exists(&dst));
}

#[test]
fn copy_engine_reuse_after_cancel() {
    let temp_dir = TestTempDir::new("engine_reuse");
    let src1 = temp_dir.join_str("reuse_src1.bin");
    let dst1 = temp_dir.join_str("reuse_dst1.bin");
    create_file_with_pattern(&src1, 1024 * 1024);

    let options = CopyOptions {
        workers: 1,
        buffer_bytes: 64 * 1024,
        small_file_bytes: 0,
        ..CopyOptions::default()
    };

    let mut engine = CopyEngine::new();
    let items1 = [make_item(7, &src1, &dst1, 1024 * 1024, JobKind::Copy)];
    assert!(engine.start(&items1, &options));
    engine.cancel();
    engine.wait();
    assert!(engine.is_cancelled());

    let src2 = temp_dir.join_str("reuse_src2.bin");
    let dst2 = temp_dir.join_str("reuse_dst2.bin");
    let second_size = 512 * 1024;
    create_file_with_pattern(&src2, second_size);

    let items2 = [make_item(
        8,
        &src2,
        &dst2,
        second_size as u64,
        JobKind::Copy,
    )];
    assert!(engine.start(&items2, &options));
    engine.wait();

    assert!(!engine.is_cancelled());
    assert_eq!(engine.state(), EngineState::Completed);
    assert!(file_exists(&dst2));
    assert_eq!(get_file_size(&dst2), second_size as u64);
    assert!(compare_file_contents(&src2, &dst2));
}

#[test]
fn copy_engine_parallel_workers_copy_every_file() {
    let temp_dir = TestTempDir::new("engine_parallel");
    let file_count = 6;
    let file_size = 512 * 1024;
    let mut items = Vec::new();

    for i in 0..file_count {
        let name = format!("parallel_{i}");
        let src = temp_dir.join_str(&format!("{name}_src.bin"));
        let dst = temp_dir.join_str(&format!("{name}_dst.bin"));
        create_file_with_pattern(&src, file_size);
        items.push(make_item(
            100 + i as u64,
            &src,
            &dst,
            file_size as u64,
            JobKind::Copy,
        ));
    }

    let options = CopyOptions {
        workers: 4,
        buffer_bytes: 64 * 1024,
        small_file_bytes: 0,
        verify: true,
        ..CopyOptions::default()
    };

    let reports = Arc::new(AtomicUsize::new(0));
    let r_clone = Arc::clone(&reports);

    let mut engine = CopyEngine::new();
    engine.set_progress_callback(Some(Arc::new(move |_progress: &CopyProgress| {
        r_clone.fetch_add(1, Ordering::Relaxed);
    })));

    assert!(engine.start(&items, &options));
    engine.wait();

    assert_eq!(engine.state(), EngineState::Completed);
    assert_eq!(engine.progress().completed_files, file_count as u64);
    assert!(reports.load(Ordering::Relaxed) > 0);

    for item in items {
        assert!(file_exists(&item.destination));
        assert_eq!(get_file_size(&item.destination), file_size as u64);
        assert!(compare_file_contents(&item.source, &item.destination));
    }
}

#[test]
fn copy_engine_dry_run_simulation_leaves_destination_uncreated() {
    let temp_dir = TestTempDir::new("engine_dry_run");
    let src = temp_dir.join_str("dry_src.bin");
    let dst = temp_dir.join_str("dry_dst.bin");

    create_file_with_pattern(&src, 1024 * 64);

    let options = CopyOptions {
        dry_run: true,
        ..CopyOptions::default()
    };

    let mut engine = CopyEngine::new();
    let items = [make_item(1, &src, &dst, 1024 * 64, JobKind::Copy)];
    assert!(engine.start(&items, &options));
    engine.wait();

    assert_eq!(engine.state(), EngineState::Completed);
    assert_eq!(engine.progress().completed_files, 1);
    assert_eq!(engine.progress().completed_bytes, 1024 * 64);
    // Guarantees zero disk mutation on target!
    assert!(!file_exists(&dst));
}

#[test]
fn copy_engine_delete_all_removes_files_and_directories() {
    let temp_dir = TestTempDir::new("delete_all");
    let sub = temp_dir.join_str("subfolder");
    ensure_directory_exists(&sub);
    let file1 = temp_dir.join_str("subfolder\\file1.txt");
    let file2 = temp_dir.join_str("file2.txt");
    create_file_with_pattern(&file1, 1024);
    create_file_with_pattern(&file2, 2048);

    assert!(file_exists(&file1));
    assert!(file_exists(&file2));
    assert!(directory_exists(&sub));

    let options = CopyOptions {
        transfer_mode: TransferMode::DeleteAll,
        ..CopyOptions::default()
    };

    let mut engine = CopyEngine::new();
    let items = vec![
        make_item(1, &file1, "", 1024, JobKind::Copy),
        JobItem {
            id: 2,
            source: sub.clone(),
            destination: String::new(),
            size: 0,
            kind: JobKind::Copy,
            state: ItemState::Queued,
            bytes_transferred: 0,
            error_code: 0,
            error_message: String::new(),
            is_directory: true,
            verified: false,
        },
        make_item(3, &file2, "", 2048, JobKind::Copy),
    ];
    assert!(engine.start(&items, &options));
    engine.wait();

    assert_eq!(engine.state(), EngineState::Completed);
    assert_eq!(engine.progress().completed_files, 3);
    assert_eq!(engine.progress().failed_files, 0);

    // Verify all files and subdirectories are deleted!
    assert!(!file_exists(&file1));
    assert!(!file_exists(&file2));
    assert!(!directory_exists(&sub));
}

#[test]
fn copy_engine_verify_only_compares_without_mutating() {
    let temp_dir = TestTempDir::new("verify_only");
    let src1 = temp_dir.join_str("src1.bin");
    let dst1 = temp_dir.join_str("dst1.bin");
    let dst_bad = temp_dir.join_str("dst_bad.bin");
    let dst_missing = temp_dir.join_str("dst_missing.bin");

    create_file_with_pattern(&src1, 4096);
    create_file_with_pattern(&dst1, 4096);
    std::fs::write(&dst_bad, b"corrupted data of different size and hash").unwrap();

    let options = CopyOptions {
        transfer_mode: TransferMode::VerifyOnly,
        ..CopyOptions::default()
    };

    // 1. Matching source & destination -> Completed
    let mut engine = CopyEngine::new();
    let items = [make_item(1, &src1, &dst1, 4096, JobKind::Copy)];
    assert!(engine.start(&items, &options));
    engine.wait();
    assert_eq!(engine.state(), EngineState::Completed);
    assert_eq!(engine.progress().completed_files, 1);
    assert_eq!(engine.progress().failed_files, 0);

    // 2. Source-only verification (empty destination) -> Completed
    let items_src_only = [make_item(1, &src1, "", 4096, JobKind::Copy)];
    assert!(engine.start(&items_src_only, &options));
    engine.wait();
    assert_eq!(engine.state(), EngineState::Completed);
    assert_eq!(engine.progress().completed_files, 1);

    // 3. Mismatched destination -> Failed, and dst_bad is NOT overwritten!
    let items_mismatch = [make_item(1, &src1, &dst_bad, 4096, JobKind::Copy)];
    assert!(engine.start(&items_mismatch, &options));
    engine.wait();
    assert_eq!(engine.state(), EngineState::Failed);
    assert_eq!(engine.progress().failed_files, 1);
    assert_eq!(
        std::fs::read(&dst_bad).unwrap(),
        b"corrupted data of different size and hash"
    );

    // 4. Missing destination -> Failed, and dst_missing is NOT created!
    let items_missing = [make_item(1, &src1, &dst_missing, 4096, JobKind::Copy)];
    assert!(engine.start(&items_missing, &options));
    engine.wait();
    assert_eq!(engine.state(), EngineState::Failed);
    assert!(!file_exists(&dst_missing));
}

#[test]
fn copy_engine_exist_mode_skips_missing_destination() {
    let temp_dir = TestTempDir::new("exist_mode");
    let src_new = temp_dir.join_str("src_new.bin");
    let dst_new = temp_dir.join_str("dst_new.bin");
    let src_existing = temp_dir.join_str("src_existing.bin");
    let dst_existing = temp_dir.join_str("dst_existing.bin");

    create_file_with_pattern(&src_new, 2048);
    create_file_with_pattern(&src_existing, 4096);
    std::fs::write(&dst_existing, b"old smaller file").unwrap();

    let options = CopyOptions {
        transfer_mode: TransferMode::ExistSizeDate,
        ..CopyOptions::default()
    };

    let mut engine = CopyEngine::new();
    let items = [
        make_item(1, &src_new, &dst_new, 2048, JobKind::Copy),
        make_item(2, &src_existing, &dst_existing, 4096, JobKind::Copy),
    ];
    assert!(engine.start(&items, &options));
    engine.wait();

    assert_eq!(engine.state(), EngineState::Completed);
    // dst_new did not exist, so it must be skipped and NOT created!
    assert!(!file_exists(&dst_new));
    assert_eq!(engine.progress().skipped_files, 1);
    // dst_existing existed with different size, so it was updated!
    assert_eq!(get_file_size(&dst_existing), 4096);
    assert_eq!(engine.progress().completed_files, 1);
}

#[test]
fn copy_engine_sync_mode_removes_orphan_files() {
    // A Sync run that owns a destination *directory* prunes orphan files below it. (A single-file
    // Sync no longer does: see `a_single_file_sync_does_not_prune_its_destination_folder`.)
    let temp_dir = TestTempDir::new("sync_mode");
    let src_dir = temp_dir.join_str("src");
    let dst_dir = temp_dir.join_str("dst");
    ensure_directory_exists(&src_dir);
    ensure_directory_exists(&dst_dir);

    let src_file = format!("{}\\keep.bin", src_dir);
    let dst_keep = format!("{}\\keep.bin", dst_dir);
    let dst_orphan = format!("{}\\orphan.txt", dst_dir);

    create_file_with_pattern(&src_file, 1024);
    std::fs::write(&dst_orphan, b"orphan file to be deleted by sync").unwrap();
    assert!(file_exists(&dst_orphan));

    let options = CopyOptions {
        transfer_mode: TransferMode::SyncSizeDate,
        sync_delete_confirmed: true,
        ..CopyOptions::default()
    };

    let mut engine = CopyEngine::new();
    let mut dir_item = make_item(1, &src_dir, &dst_dir, 0, JobKind::Copy);
    dir_item.is_directory = true;
    let mut file_item = make_item(2, &src_file, &dst_keep, 1024, JobKind::Copy);
    file_item.is_directory = false;
    assert!(engine.start(&[dir_item, file_item], &options));
    engine.wait();

    assert_eq!(engine.state(), EngineState::Completed);
    assert!(file_exists(&dst_keep));
    assert_eq!(get_file_size(&dst_keep), 1024);
    // Orphan file in the destination directory was cleaned up by Sync!
    assert!(!file_exists(&dst_orphan));
}

#[test]
fn copy_engine_wipe_and_delete() {
    let temp_dir = TestTempDir::new("wipe_delete");
    let file_to_delete = temp_dir.join_str("target.bin");
    create_file_with_pattern(&file_to_delete, 8192);
    assert!(file_exists(&file_to_delete));

    let options = CopyOptions {
        transfer_mode: TransferMode::DeleteAll,
        wipe_and_delete: true,
        ..CopyOptions::default()
    };

    let mut engine = CopyEngine::new();
    let items = [make_item(1, &file_to_delete, "", 8192, JobKind::Copy)];
    assert!(engine.start(&items, &options));
    engine.wait();

    assert_eq!(engine.state(), EngineState::Completed);
    assert!(!file_exists(&file_to_delete));
}

#[test]
fn copy_engine_skip_empty_dirs() {
    let temp_dir = TestTempDir::new("skip_empty_dirs");
    let src_dir = temp_dir.join_str("src");
    let dst_dir = temp_dir.join_str("dst");
    let empty_dir = format!("{}\\empty_sub", src_dir);
    let populated_dir = format!("{}\\sub_with_file", src_dir);
    ensure_directory_exists(&empty_dir);
    ensure_directory_exists(&populated_dir);

    let src_file = format!("{}\\data.bin", populated_dir);
    create_file_with_pattern(&src_file, 512);

    let dst_empty_dir = format!("{}\\empty_sub", dst_dir);
    let dst_populated_dir = format!("{}\\sub_with_file", dst_dir);
    let dst_file = format!("{}\\data.bin", dst_populated_dir);

    let options = CopyOptions {
        skip_empty_dirs: true,
        ..CopyOptions::default()
    };

    let mut engine = CopyEngine::new();
    let items = [
        JobItem {
            id: 1,
            source: empty_dir.clone(),
            destination: dst_empty_dir.clone(),
            size: 0,
            kind: JobKind::Copy,
            is_directory: true,
            ..JobItem::default()
        },
        JobItem {
            id: 2,
            source: populated_dir.clone(),
            destination: dst_populated_dir.clone(),
            size: 0,
            kind: JobKind::Copy,
            is_directory: true,
            ..JobItem::default()
        },
        make_item(3, &src_file, &dst_file, 512, JobKind::Copy),
    ];

    assert!(engine.start(&items, &options));
    engine.wait();

    assert_eq!(engine.state(), EngineState::Completed);
    // The empty directory was skipped!
    assert!(!directory_exists(&dst_empty_dir));
    // The directory with children was created!
    assert!(directory_exists(&dst_populated_dir));
    assert!(file_exists(&dst_file));
}

#[test]
fn copy_engine_at_verify_error_rename() {
    let temp_dir = TestTempDir::new("verify_err_rename");
    let src_file = temp_dir.join_str("src.txt");
    let dst_file = temp_dir.join_str("dst.txt");
    std::fs::write(&src_file, b"correct content 1234").unwrap();
    std::fs::write(&dst_file, b"corrupt content 5678").unwrap();

    let options = CopyOptions {
        transfer_mode: TransferMode::VerifyOnly,
        at_verify_error: VerifyErrorAction::RenameErrorFile,
        ..CopyOptions::default()
    };

    let mut engine = CopyEngine::new();
    let items = [make_item(1, &src_file, &dst_file, 20, JobKind::Copy)];
    assert!(engine.start(&items, &options));
    engine.wait();

    assert_eq!(engine.state(), EngineState::Failed);
    // Destination was renamed to .sc_verify_err!
    let renamed_err_file = format!("{}.sc_verify_err", dst_file);
    assert!(file_exists(&renamed_err_file));
    assert!(!file_exists(&dst_file));
}

#[test]
fn copy_engine_sync_delete_first() {
    // A Sync of a whole *directory* owns that destination tree: orphans below it are pruned, but
    // only when the run was confirmed (t9: an unattended run must never prune silently).
    let temp_dir = TestTempDir::new("sync_delete_first");
    let src_dir = temp_dir.join_str("src");
    let dst_dir = temp_dir.join_str("dst");
    ensure_directory_exists(&src_dir);
    ensure_directory_exists(&dst_dir);

    let src_file = format!("{}\\new_file.bin", src_dir);
    let dst_file = format!("{}\\new_file.bin", dst_dir);
    let dst_orphan = format!("{}\\obsolete.bin", dst_dir);

    create_file_with_pattern(&src_file, 1024);
    create_file_with_pattern(&dst_orphan, 2048);
    assert!(file_exists(&dst_orphan));

    let options = CopyOptions {
        transfer_mode: TransferMode::SyncSizeDate,
        sync_delete_first: true,
        sync_delete_confirmed: true,
        ..CopyOptions::default()
    };

    let mut engine = CopyEngine::new();
    let mut dir_item = make_item(1, &src_dir, &dst_dir, 0, JobKind::Copy);
    dir_item.is_directory = true;
    let mut file_item = make_item(2, &src_file, &dst_file, 1024, JobKind::Copy);
    file_item.is_directory = false;
    assert!(engine.start(&[dir_item, file_item], &options));
    engine.wait();

    assert_eq!(engine.state(), EngineState::Completed);
    assert!(file_exists(&dst_file));
    assert!(!file_exists(&dst_orphan));
}

#[test]
fn a_single_file_sync_does_not_prune_its_destination_folder() {
    // t9: a file item's parent used to become a sync-delete root, so a one-file Sync deleted every
    // unrelated file that happened to live in the destination folder.
    let temp_dir = TestTempDir::new("sync_single_file");
    let src_dir = temp_dir.join_str("src");
    let dst_dir = temp_dir.join_str("dst");
    ensure_directory_exists(&src_dir);
    ensure_directory_exists(&dst_dir);

    let src_file = format!("{}\\only.bin", src_dir);
    let dst_file = format!("{}\\only.bin", dst_dir);
    let unrelated = format!("{}\\unrelated.bin", dst_dir);
    create_file_with_pattern(&src_file, 1024);
    create_file_with_pattern(&unrelated, 2048);

    let options = CopyOptions {
        transfer_mode: TransferMode::SyncSizeDate,
        sync_delete_first: true,
        sync_delete_confirmed: true,
        ..CopyOptions::default()
    };
    let mut engine = CopyEngine::new();
    let mut item = make_item(1, &src_file, &dst_file, 1024, JobKind::Copy);
    item.is_directory = false;
    assert!(engine.start(&[item], &options));
    engine.wait();

    assert_eq!(engine.state(), EngineState::Completed);
    assert!(file_exists(&dst_file));
    assert!(
        file_exists(&unrelated),
        "a single-file Sync must not delete unrelated files in its destination folder"
    );
}

#[test]
fn an_unconfirmed_sync_never_prunes_the_destination() {
    // An unattended run (scheduled job, `/job=` start) cannot show the confirmation dialog, so the
    // engine must leave the destination alone even when `sync_delete_first` is configured.
    let temp_dir = TestTempDir::new("sync_unattended");
    let src_dir = temp_dir.join_str("src");
    let dst_dir = temp_dir.join_str("dst");
    ensure_directory_exists(&src_dir);
    ensure_directory_exists(&dst_dir);
    let src_file = format!("{}\\new_file.bin", src_dir);
    let dst_orphan = format!("{}\\obsolete.bin", dst_dir);
    create_file_with_pattern(&src_file, 1024);
    create_file_with_pattern(&dst_orphan, 2048);

    let options = CopyOptions {
        transfer_mode: TransferMode::SyncSizeDate,
        sync_delete_first: true,
        sync_delete_confirmed: false,
        ..CopyOptions::default()
    };
    let mut engine = CopyEngine::new();
    let mut dir_item = make_item(1, &src_dir, &dst_dir, 0, JobKind::Copy);
    dir_item.is_directory = true;
    assert!(engine.start(&[dir_item], &options));
    engine.wait();

    assert!(file_exists(&dst_orphan), "unconfirmed pruning must not delete destination data");
    assert!(
        supercopy::core::engine::failure_details()
            .iter()
            .any(|line| line.contains("Sync delete first")),
        "skipping the prune must be reported: {:?}",
        supercopy::core::engine::failure_details()
    );
}

// ---------------------------------------------------------------------------------------------
// Direct I/O (FILE_FLAG_NO_BUFFERING)
// ---------------------------------------------------------------------------------------------

/// The Direct I/O diagnostics and fault injection are process-global, so these tests run one at a
/// time and each starts from clean counters.
static DIRECT_IO_TEST_LOCK: Mutex<()> = Mutex::new(());

struct DirectIoTestScope {
    _guard: MutexGuard<'static, ()>,
}

impl DirectIoTestScope {
    fn new() -> Self {
        let guard = DIRECT_IO_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        reset_direct_io_stats();
        clear_direct_io_failure_injection();
        clear_cancel_after_first_chunk();
        Self { _guard: guard }
    }
}

impl Drop for DirectIoTestScope {
    fn drop(&mut self) {
        clear_direct_io_failure_injection();
        clear_cancel_after_first_chunk();
        reset_direct_io_stats();
    }
}

fn direct_io_options(threshold_bytes: u64, verify: bool) -> CopyOptions {
    CopyOptions {
        workers: 1,
        buffer_bytes: 64 * 1024,
        small_file_bytes: 0, // force the streaming loop
        direct_io: true,
        direct_io_threshold_bytes: threshold_bytes,
        verify,
        ..CopyOptions::default()
    }
}

fn directory_entry_names(dir: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .expect("read the test directory")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn direct_io_uses_no_buffering_with_volume_sector_alignment() {
    let _scope = DirectIoTestScope::new();
    let temp_dir = TestTempDir::new("engine_direct_flags");
    let src = temp_dir.join_str("direct_src.bin");
    let dst = temp_dir.join_str("direct_dst.bin");
    // Above the threshold and deliberately not a multiple of any sector size.
    let file_size = 2 * 1024 * 1024 + 123;
    create_file_with_pattern(&src, file_size);

    let source_sector = volume_sector_size_for_path(&src);
    let destination_sector = volume_sector_size_for_path(&dst);
    assert!(
        source_sector >= 512 && source_sector.is_power_of_two(),
        "the source sector size must be queried from the volume, got {source_sector}"
    );
    assert!(
        destination_sector >= 512 && destination_sector.is_power_of_two(),
        "the destination sector size must be queried from the volume, got {destination_sector}"
    );

    let mut options = direct_io_options(1024 * 1024, true);
    options.preallocate_space = true; // must pre-allocate a sector-rounded size, not the raw size
    let mut engine = CopyEngine::new();
    assert!(engine.start(
        &[make_item(900, &src, &dst, file_size as u64, JobKind::Copy)],
        &options
    ));
    engine.wait();

    assert_eq!(
        engine.state(),
        EngineState::Completed,
        "failure details: {:?}",
        supercopy::core::engine::failure_details()
    );
    assert_eq!(get_file_size(&dst), file_size as u64);
    assert!(compare_file_contents(&src, &dst));

    let stats = direct_io_stats();
    assert_eq!(stats.attempts, 1, "the eligible file must take the unbuffered path");
    assert_eq!(stats.completions, 1);
    assert_eq!(stats.fallbacks, 0);
    assert_ne!(
        stats.source_flags & FILE_FLAG_NO_BUFFERING.0,
        0,
        "the source must be opened with FILE_FLAG_NO_BUFFERING"
    );
    assert_ne!(
        stats.destination_flags & FILE_FLAG_NO_BUFFERING.0,
        0,
        "the destination must be opened with FILE_FLAG_NO_BUFFERING"
    );
    assert_eq!(stats.source_sector_bytes, source_sector);
    assert_eq!(stats.destination_sector_bytes, destination_sector);
    assert_eq!(stats.alignment_bytes, source_sector.max(destination_sector));
    assert_eq!(
        stats.misaligned_operations, 0,
        "buffers, offsets and transfer lengths must stay sector-aligned"
    );
    assert!(
        stats.padding_bytes > 0,
        "the final partial sector must be zero-padded for the unbuffered write"
    );
    // The padded bytes are truncated away again: progress counts real file bytes only.
    assert_eq!(engine.progress().completed_bytes, file_size as u64);
}

#[test]
fn direct_io_below_threshold_stays_buffered() {
    let _scope = DirectIoTestScope::new();
    let temp_dir = TestTempDir::new("engine_direct_below");
    let src = temp_dir.join_str("below_src.bin");
    let dst = temp_dir.join_str("below_dst.bin");
    let file_size = 512 * 1024;
    create_file_with_pattern(&src, file_size);

    let options = direct_io_options(1024 * 1024, true);
    let mut engine = CopyEngine::new();
    assert!(engine.start(
        &[make_item(901, &src, &dst, file_size as u64, JobKind::Copy)],
        &options
    ));
    engine.wait();

    assert_eq!(engine.state(), EngineState::Completed);
    assert_eq!(get_file_size(&dst), file_size as u64);
    assert!(compare_file_contents(&src, &dst));
    let stats = direct_io_stats();
    assert_eq!(
        stats.attempts, 0,
        "files below direct_io_threshold_bytes must stay on the buffered path"
    );
    assert_eq!(stats.source_flags & FILE_FLAG_NO_BUFFERING.0, 0);
    assert_eq!(stats.destination_flags & FILE_FLAG_NO_BUFFERING.0, 0);
}

#[test]
fn direct_io_zero_threshold_overrides_the_small_file_fast_path() {
    let _scope = DirectIoTestScope::new();
    let temp_dir = TestTempDir::new("engine_direct_zero");
    let src = temp_dir.join_str("zero_threshold_src.bin");
    let dst = temp_dir.join_str("zero_threshold_dst.bin");
    let file_size = 9000;
    create_file_with_pattern(&src, file_size);

    let mut options = direct_io_options(0, true);
    // Larger than the file: only an explicit Direct I/O override keeps it off CopyFileEx.
    options.small_file_bytes = 64 * 1024;
    let mut engine = CopyEngine::new();
    assert!(engine.start(
        &[make_item(902, &src, &dst, file_size as u64, JobKind::Copy)],
        &options
    ));
    engine.wait();

    assert_eq!(engine.state(), EngineState::Completed);
    assert_eq!(get_file_size(&dst), file_size as u64);
    assert!(compare_file_contents(&src, &dst));
    let stats = direct_io_stats();
    assert_eq!(stats.attempts, 1);
    assert_eq!(stats.completions, 1);
    assert_ne!(stats.source_flags & FILE_FLAG_NO_BUFFERING.0, 0);
    assert_ne!(stats.destination_flags & FILE_FLAG_NO_BUFFERING.0, 0);
}

#[test]
fn direct_io_disabled_never_opens_files_unbuffered() {
    let _scope = DirectIoTestScope::new();
    let temp_dir = TestTempDir::new("engine_direct_disabled");
    let src = temp_dir.join_str("disabled_src.bin");
    let dst = temp_dir.join_str("disabled_dst.bin");
    let file_size = 2 * 1024 * 1024 + 123;
    create_file_with_pattern(&src, file_size);

    // Threshold 0 would select every non-empty file; only `direct_io: false` keeps it buffered.
    let mut options = direct_io_options(0, true);
    options.direct_io = false;
    let mut engine = CopyEngine::new();
    assert!(engine.start(
        &[make_item(907, &src, &dst, file_size as u64, JobKind::Copy)],
        &options
    ));
    engine.wait();

    assert_eq!(
        engine.state(),
        EngineState::Completed,
        "failure details: {:?}",
        supercopy::core::engine::failure_details()
    );
    assert_eq!(get_file_size(&dst), file_size as u64);
    assert!(compare_file_contents(&src, &dst));
    let stats = direct_io_stats();
    assert_eq!(
        stats.attempts, 0,
        "direct_io disabled must never attempt the unbuffered path"
    );
    assert_eq!(stats.source_flags & FILE_FLAG_NO_BUFFERING.0, 0);
    assert_eq!(stats.destination_flags & FILE_FLAG_NO_BUFFERING.0, 0);
    assert_eq!(engine.progress().completed_bytes, file_size as u64);
}

#[test]
fn direct_io_alignment_errors_fall_back_to_a_complete_buffered_copy() {
    let _scope = DirectIoTestScope::new();
    let temp_dir = TestTempDir::new("engine_direct_fallback");
    let src = temp_dir.join_str("fallback_src.bin");
    let file_size = 2 * 1024 * 1024 + 4096 * 3 + 77;
    create_file_with_pattern(&src, file_size);

    let stages = [
        DirectIoFailureStage::SourceOpen,
        DirectIoFailureStage::DestinationOpen,
        DirectIoFailureStage::FirstRead,
        DirectIoFailureStage::FirstWrite,
        DirectIoFailureStage::SecondRead,
        DirectIoFailureStage::SecondWrite,
    ];
    for (index, stage) in stages.into_iter().enumerate() {
        reset_direct_io_stats();
        clear_direct_io_failure_injection();
        let dst = temp_dir.join_str(&format!("fallback_{index}.bin"));
        inject_direct_io_failure(stage, ERROR_INVALID_PARAMETER.0);

        let options = direct_io_options(1024 * 1024, true);
        let mut engine = CopyEngine::new();
        assert!(engine.start(
            &[make_item(903, &src, &dst, file_size as u64, JobKind::Copy)],
            &options
        ));
        engine.wait();

        assert_eq!(
            engine.state(),
            EngineState::Completed,
            "an injected alignment failure at {stage:?} must not fail the item"
        );
        assert_eq!(engine.progress().failed_files, 0, "{stage:?}");
        assert!(file_exists(&dst), "{stage:?}");
        assert_eq!(get_file_size(&dst), file_size as u64, "{stage:?}");
        assert!(
            compare_file_contents(&src, &dst),
            "the buffered fallback must copy the whole item after {stage:?}"
        );
        assert_eq!(
            engine.progress().completed_bytes, file_size as u64,
            "partial unbuffered progress must be undone before the buffered retry ({stage:?})"
        );

        let stats = direct_io_stats();
        assert_eq!(stats.attempts, 1, "{stage:?}");
        assert_eq!(stats.fallbacks, 1, "{stage:?}");
        assert_eq!(stats.completions, 0, "{stage:?}");
        assert_eq!(stats.last_fallback_error, ERROR_INVALID_PARAMETER.0, "{stage:?}");
        for entry in directory_entry_names(temp_dir.path()) {
            assert!(
                !entry.contains("supercopy_tmp") && !entry.ends_with(".sc_verify_err"),
                "a partial/staging file was left behind after {stage:?}: {entry}"
            );
        }
    }
}

#[test]
fn direct_io_non_alignment_errors_keep_the_existing_failure_behaviour() {
    let _scope = DirectIoTestScope::new();
    let temp_dir = TestTempDir::new("engine_direct_disk_full");
    let src = temp_dir.join_str("disk_full_src.bin");
    let dst = temp_dir.join_str("disk_full_dst.bin");
    let file_size = 2 * 1024 * 1024;
    create_file_with_pattern(&src, file_size);

    inject_direct_io_failure(DirectIoFailureStage::FirstWrite, ERROR_DISK_FULL.0);
    let options = direct_io_options(1024 * 1024, false);
    let mut engine = CopyEngine::new();
    assert!(engine.start(
        &[make_item(904, &src, &dst, file_size as u64, JobKind::Copy)],
        &options
    ));
    engine.wait();

    assert_eq!(engine.state(), EngineState::Failed);
    assert_eq!(engine.progress().failed_files, 1);
    assert!(!file_exists(&dst), "the partial destination must be removed");
    let stats = direct_io_stats();
    assert_eq!(stats.attempts, 1);
    assert_eq!(stats.fallbacks, 0, "only alignment errors may fall back");
}

#[test]
fn direct_io_pause_resume_and_progress_accounting() {
    let _scope = DirectIoTestScope::new();
    let temp_dir = TestTempDir::new("engine_direct_pause");
    let src = temp_dir.join_str("direct_pause_src.bin");
    let dst = temp_dir.join_str("direct_pause_dst.bin");
    let file_size = 8 * 1024 * 1024 + 321;
    create_file_with_pattern(&src, file_size);

    let options = direct_io_options(1024 * 1024, true);
    let mut engine = CopyEngine::new();
    let requested = Arc::new(AtomicBool::new(false));
    let signaled = Arc::new((Mutex::new(false), Condvar::new()));
    let req_clone = Arc::clone(&requested);
    let sig_clone = Arc::clone(&signaled);
    engine.set_progress_callback(Some(Arc::new(move |progress: &CopyProgress| {
        if progress.completed_bytes > 0 && !req_clone.swap(true, Ordering::SeqCst) {
            let (lock, cvar) = &*sig_clone;
            let mut state = lock.lock().unwrap();
            *state = true;
            cvar.notify_all();
        }
    })));

    assert!(engine.start(
        &[make_item(905, &src, &dst, file_size as u64, JobKind::Copy)],
        &options
    ));
    let (lock, cvar) = &*signaled;
    let mut state = lock.lock().unwrap();
    while !*state {
        state = cvar.wait_timeout(state, Duration::from_secs(5)).unwrap().0;
    }
    drop(state);
    engine.pause();
    assert!(engine.is_paused());
    assert_eq!(engine.state(), EngineState::Paused);
    engine.resume();
    assert!(!engine.is_paused());
    engine.wait();

    assert_eq!(engine.state(), EngineState::Completed);
    assert_eq!(get_file_size(&dst), file_size as u64);
    assert!(compare_file_contents(&src, &dst));
    let stats = direct_io_stats();
    assert_eq!(stats.completions, 1);
    assert_eq!(stats.fallbacks, 0);
    // Pause/resume must not lose or double-count a byte (padding excluded).
    assert_eq!(engine.progress().completed_bytes, file_size as u64);
}

#[test]
fn direct_io_cancel_removes_the_partial_destination() {
    let _scope = DirectIoTestScope::new();
    let temp_dir = TestTempDir::new("engine_direct_cancel");
    let src = temp_dir.join_str("direct_cancel_src.bin");
    let dst = temp_dir.join_str("direct_cancel_dst.bin");
    let file_size = 4 * 1024 * 1024 + 123;
    create_file_with_pattern(&src, file_size);

    let options = direct_io_options(1024 * 1024, false);
    // Deterministic worker-driven cancel: the engine cancels itself right after the first
    // unbuffered chunk of this item, independent of machine load and scheduling.
    arm_cancel_after_first_chunk(906);
    let mut engine = CopyEngine::new();
    assert!(engine.start(
        &[make_item(906, &src, &dst, file_size as u64, JobKind::Copy)],
        &options
    ));
    engine.wait();

    assert!(engine.is_cancelled());
    assert_eq!(
        engine.state(),
        EngineState::Cancelled,
        "cancel must abort the unbuffered copy before it completes"
    );
    assert!(
        !file_exists(&dst),
        "cancel on the unbuffered path must remove the partial destination"
    );
    assert_eq!(direct_io_stats().attempts, 1);
    assert_eq!(engine.progress().completed_bytes, 0);
}

#[test]
fn small_file_direct_create_preserves_timestamps_and_readonly_attributes_without_staging_leftovers()
{
    let temp_dir = TestTempDir::new("engine_stage4_direct_create");
    let src_dir = temp_dir.join("src");
    let dst_dir = temp_dir.join("dst");
    std::fs::create_dir_all(&src_dir).unwrap();
    let src = src_dir.join("readonly_small.bin").to_string_lossy().into_owned();
    let dst = dst_dir.join("readonly_small.bin").to_string_lossy().into_owned();
    create_file_with_pattern(&src, 4096);

    let orig_attrs = get_attributes(&src);
    assert!(set_attributes(&src, orig_attrs | FILE_ATTRIBUTE_READONLY.0));
    let src_ts = get_timestamps(&src).expect("source timestamps");

    let options = CopyOptions {
        workers: 4,
        small_file_bytes: 256 * 1024,
        verify: false,
        preserve_timestamps: true,
        preserve_attributes: true,
        disk_aware_queue: true,
        ..CopyOptions::default()
    };
    let mut engine = CopyEngine::new();
    assert!(engine.start(&[make_item(910, &src, &dst, 4096, JobKind::Copy)], &options));
    engine.wait();

    assert_eq!(engine.state(), EngineState::Completed);
    assert_eq!(engine.progress().completed_files, 1);
    assert_eq!(engine.progress().completed_bytes, 4096);
    assert!(compare_file_contents(&src, &dst));
    let dst_ts = get_timestamps(&dst).expect("destination timestamps");
    assert_eq!(dst_ts.last_write.dwLowDateTime, src_ts.last_write.dwLowDateTime);
    assert_eq!(dst_ts.last_write.dwHighDateTime, src_ts.last_write.dwHighDateTime);
    assert_ne!(
        get_attributes(&dst) & FILE_ATTRIBUTE_READONLY.0,
        0,
        "readonly attribute must be preserved on the open handle"
    );
    for entry in directory_entry_names(&dst_dir) {
        assert!(
            !entry.contains("supercopy_tmp"),
            "direct CREATE_NEW must leave no staging files: {entry}"
        );
    }
}

#[test]
fn small_file_overwrite_readonly_destination_preserves_atomic_staging_and_leaves_no_tmp() {
    let temp_dir = TestTempDir::new("engine_stage4_overwrite");
    let src = temp_dir.join_str("src_new.bin");
    let dst = temp_dir.join_str("dst_existing.bin");
    create_file_with_pattern(&src, 4096);
    std::fs::write(&dst, b"older-readonly-payload").unwrap();
    let dst_attrs = get_attributes(&dst);
    assert!(set_attributes(&dst, dst_attrs | FILE_ATTRIBUTE_READONLY.0));

    let options = CopyOptions {
        workers: 2,
        small_file_bytes: 256 * 1024,
        verify: false,
        transfer_mode: TransferMode::CopyOverwrite,
        conflict: ConflictPolicy::Overwrite,
        force_overwrite_readonly: true,
        ..CopyOptions::default()
    };
    let mut engine = CopyEngine::new();
    assert!(engine.start(&[make_item(911, &src, &dst, 4096, JobKind::Copy)], &options));
    engine.wait();

    assert_eq!(engine.state(), EngineState::Completed);
    assert!(compare_file_contents(&src, &dst));
    for entry in directory_entry_names(temp_dir.path()) {
        assert!(
            !entry.contains("supercopy_tmp"),
            "overwrite path must leave no staging files behind: {entry}"
        );
    }
}

#[test]
fn small_file_parallel_batch_records_speed_and_exact_totals() {
    let temp_dir = TestTempDir::new("engine_stage4_batch");
    let src_dir = temp_dir.join("src");
    let dst_dir = temp_dir.join("dst");
    std::fs::create_dir_all(&src_dir).unwrap();

    let count = 64usize;
    let mut items = Vec::with_capacity(count);
    for i in 0..count {
        let name = format!("small_{i:03}.bin");
        let src = src_dir.join(&name).to_string_lossy().into_owned();
        let dst = dst_dir.join(&name).to_string_lossy().into_owned();
        create_file_with_pattern(&src, 4096);
        items.push(make_item((1000 + i) as u64, &src, &dst, 4096, JobKind::Copy));
    }

    let options = CopyOptions {
        workers: 4,
        small_file_bytes: 256 * 1024,
        verify: false,
        disk_aware_queue: true,
        ..CopyOptions::default()
    };
    let mut engine = CopyEngine::new();
    assert!(engine.start(&items, &options));
    engine.wait();

    assert_eq!(engine.state(), EngineState::Completed);
    let progress = engine.progress();
    assert_eq!(progress.completed_files, count as u64);
    assert_eq!(progress.completed_bytes, (count * 4096) as u64);
    assert!(
        progress.current_speed_bps > 0.0,
        "coalesced speed sampling must report positive speed on completion"
    );
    for item in &items {
        assert!(compare_file_contents(&item.source, &item.destination));
    }
    for entry in directory_entry_names(&dst_dir) {
        assert!(!entry.contains("supercopy_tmp"), "unexpected staging file: {entry}");
    }
}

#[test]
fn syntactic_same_path_fast_path_matches_normalization_rules() {
    assert!(is_same_path_syntactic(
        r"C:\Temp\Sub\File.txt",
        r"c:\temp\sub\file.txt"
    ));
    assert!(is_same_path_syntactic(
        r"\\?\C:\Temp\Sub\File.txt",
        r"C:\Temp\Sub\File.txt"
    ));
    assert!(is_same_path_syntactic(
        r"C:\Temp\Sub\",
        r"c:\temp\sub"
    ));
    assert!(is_same_path_syntactic(
        r"C:\Temp\Sub\..\Sub\File.txt",
        r"C:\Temp\Sub\File.txt"
    ));
    assert!(!is_same_path_syntactic(
        r"C:\Temp\Sub\A.txt",
        r"C:\Temp\Sub\B.txt"
    ));
}
