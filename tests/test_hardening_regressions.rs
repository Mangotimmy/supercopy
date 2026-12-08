//! Regression and handle-leak verification suite for the SuperCopy hardening pass.
//!
//! Each test pins a concrete bug, crash, security issue, or handle/resource leak found during the
//! codebase audit so none of them can silently regress.

mod common;

use std::collections::BTreeMap;
use std::path::Path;

use common::{
    compare_file_contents, create_file_with_content, create_file_with_pattern, TestTempDir,
};

fn make_item(id: u64, source: &str, destination: &str, size: u64) -> JobItem {
    JobItem {
        id,
        source: source.to_owned(),
        destination: destination.to_owned(),
        size,
        kind: JobKind::Copy,
        ..JobItem::default()
    }
}
use supercopy::core::conflict::generate_renamed_path;
use supercopy::core::engine::{
    failure_details, force_out_of_order_overlapped_completions, CopyEngine,
};
use supercopy::core::filter::{wildcard_match, FileFilter};
use supercopy::core::fs_extra::volume_root;
use supercopy::core::path_utils::{
    directory_exists, ensure_directory_exists, estimate_paths, file_exists, get_file_size,
    scan_directory,
};
use supercopy::core::remote::credentials::{decrypt_password, encrypt_password};
use supercopy::core::rename::generate_unique_renamed_path;
use supercopy::core::state_machine::EngineState;
use supercopy::core::types::{ConflictPolicy, CopyOptions, JobItem, JobKind, TransferMode};
use supercopy::platform::disk_space::get_available_free_space;
use supercopy::platform::jobs::parse_jobs;
use supercopy::platform::updater::Updater;

fn process_handle_count() -> u32 {
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
    let mut count = 0u32;
    unsafe {
        let _ = GetProcessHandleCount(GetCurrentProcess(), &mut count);
    }
    count
}

fn snapshot_tree(root: &Path) -> BTreeMap<String, (bool, Vec<u8>)> {
    let mut out = BTreeMap::new();
    fn walk(base: &Path, cur: &Path, out: &mut BTreeMap<String, (bool, Vec<u8>)>) {
        let Ok(entries) = std::fs::read_dir(cur) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let rel = path
                .strip_prefix(base)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            if path.is_dir() {
                out.insert(rel, (true, Vec::new()));
                walk(base, &path, out);
            } else {
                let bytes = std::fs::read(&path).unwrap_or_default();
                out.insert(rel, (false, bytes));
            }
        }
    }
    walk(root, root, &mut out);
    out
}

#[test]
fn c1_directory_scan_and_estimate_do_not_leak_win32_find_handles() {
    let temp = TestTempDir::new("c1_handle_leak");
    let src = temp.join_str("tree");
    let dst = temp.join_str("dst");
    ensure_directory_exists(&src);
    for d in 0..80 {
        let sub = format!("{src}\\dir_{d:03}");
        ensure_directory_exists(&sub);
        create_file_with_content(&format!("{sub}\\f.txt"), b"ok");
    }

    // Warm up once so any one-time runtime/CRT handles are settled.
    let mut warmup = Vec::new();
    let mut next_id = 1u64;
    let _ = scan_directory(&src, &dst, JobKind::Copy, &mut warmup, &mut next_id, None);

    let before = process_handle_count();
    for _ in 0..5 {
        let mut items = Vec::new();
        let mut id = 1u64;
        assert!(scan_directory(&src, &dst, JobKind::Copy, &mut items, &mut id, None));
        assert!(items.len() >= 160);
        let est = estimate_paths(&[src.clone()], true, None);
        assert_eq!(est.files, 80);
        let est2 = estimate_paths(&[src.clone()], false, None);
        assert_eq!(est2.files, 80);
    }
    let after = process_handle_count();
    // Previously each scan leaked 81 handles per pass (>1,200 leaked handles across 15 passes).
    assert!(
        after <= before + 24,
        "process handle count grew excessively: before={before}, after={after}"
    );

    // Every scanned directory must be unlocked and immediately removable.
    std::fs::remove_dir_all(&src).expect("scanned directories must not remain locked");
}

#[test]
fn c4_dry_run_never_mutates_disk_in_sync_move_or_delete_modes() {
    let temp = TestTempDir::new("c4_dry_run");
    let src = temp.join_str("src");
    let dst = temp.join_str("dst");
    ensure_directory_exists(&format!("{src}\\sub"));
    ensure_directory_exists(&format!("{dst}\\orphan_dir"));
    let src_file = format!("{src}\\keep.txt");
    let dst_same = format!("{dst}\\keep.txt");
    let dst_orphan = format!("{dst}\\orphan_dir\\stale.txt");
    create_file_with_content(&src_file, b"same-payload");
    create_file_with_content(&dst_same, b"same-payload");
    create_file_with_content(&dst_orphan, b"must-survive-dry-run");
    supercopy::core::metadata::copy_timestamps(&src_file, &dst_same);

    let before = snapshot_tree(temp.path());

    // 1. Sync + sync_delete_first + sync_delete_confirmed + dry_run
    let mut items = Vec::new();
    let mut id = 1u64;
    items.push(JobItem {
        id: 1,
        source: src.clone(),
        destination: dst.clone(),
        is_directory: true,
        kind: JobKind::Copy,
        ..JobItem::default()
    });
    id += 1;
    assert!(scan_directory(&src, &dst, JobKind::Copy, &mut items, &mut id, None));
    let mut opts = CopyOptions::default();
    opts.dry_run = true;
    opts.transfer_mode = TransferMode::SyncSizeDate;
    opts.sync_delete_first = true;
    opts.sync_delete_confirmed = true;
    let mut engine = CopyEngine::new();
    assert!(engine.start(&items, &opts));
    engine.wait();
    assert_eq!(engine.state(), EngineState::Completed);
    assert_eq!(snapshot_tree(temp.path()), before, "Sync dry_run mutated disk");

    // 2. MoveOverwrite + move_size_date + dry_run
    let mut move_opts = CopyOptions::default();
    move_opts.dry_run = true;
    move_opts.transfer_mode = TransferMode::MoveOverwrite;
    move_opts.move_size_date = true;
    let move_item = JobItem {
        id: 1,
        source: src_file.clone(),
        destination: dst_same.clone(),
        size: 12,
        kind: JobKind::Move,
        ..JobItem::default()
    };
    let mut engine = CopyEngine::new();
    assert!(engine.start(&[move_item], &move_opts));
    engine.wait();
    assert_eq!(
        snapshot_tree(temp.path()),
        before,
        "Move+move_size_date dry_run deleted source"
    );

    // 3. DeleteAll + dry_run (files + directories)
    let mut del_items = Vec::new();
    let mut del_id = 1u64;
    assert!(scan_directory(&src, "", JobKind::Copy, &mut del_items, &mut del_id, None));
    let mut del_opts = CopyOptions::default();
    del_opts.dry_run = true;
    del_opts.transfer_mode = TransferMode::DeleteAll;
    let mut engine = CopyEngine::new();
    assert!(engine.start(&del_items, &del_opts));
    engine.wait();
    assert_eq!(
        snapshot_tree(temp.path()),
        before,
        "DeleteAll dry_run mutated disk"
    );
}

#[test]
fn c5_sync_prune_is_case_insensitive_on_ntfs() {
    let temp = TestTempDir::new("c5_sync_case");
    let src = temp.join_str("src");
    let dst = temp.join_str("dst");
    ensure_directory_exists(&src);
    ensure_directory_exists(&dst);

    let src_file = format!("{src}\\report.txt");
    let dst_existing_upper = format!("{dst}\\Report.TXT");
    let dst_orphan = format!("{dst}\\extra_orphan.txt");
    create_file_with_content(&src_file, b"new-content-version-2");
    create_file_with_content(&dst_existing_upper, b"old");
    create_file_with_content(&dst_orphan, b"delete-me");

    let mut items = vec![JobItem {
        id: 1,
        source: src.clone(),
        destination: dst.clone(),
        is_directory: true,
        kind: JobKind::Copy,
        ..JobItem::default()
    }];
    let mut next_id = 2u64;
    assert!(scan_directory(&src, &dst, JobKind::Copy, &mut items, &mut next_id, None));

    let mut opts = CopyOptions::default();
    opts.transfer_mode = TransferMode::SyncSizeDate;
    opts.conflict = ConflictPolicy::Overwrite;
    opts.sync_delete_confirmed = true;
    let mut engine = CopyEngine::new();
    assert!(engine.start(&items, &opts));
    engine.wait();
    assert_eq!(engine.state(), EngineState::Completed);

    assert!(
        file_exists(&format!("{dst}\\report.txt")),
        "just-copied file with different on-disk casing must not be deleted as an orphan"
    );
    assert_eq!(
        std::fs::read(&format!("{dst}\\report.txt")).unwrap(),
        b"new-content-version-2"
    );
    assert!(!file_exists(&dst_orphan), "real orphan must be pruned");
}

#[test]
fn c7_scan_directory_preserves_hierarchy_beyond_248_utf16_units() {
    let temp = TestTempDir::new("c7_long_scan");
    let src = temp.join_str("src");
    let dst = temp.join_str("dst");
    let seg = "long_segment_name_0123456789_abcdef";
    let deep_dir = format!("{src}\\{seg}\\{seg}\\{seg}\\{seg}\\{seg}\\{seg}");
    assert!(deep_dir.encode_utf16().count() > 260);
    assert!(ensure_directory_exists(&deep_dir));
    let leaf = format!("{deep_dir}\\nested_leaf.txt");
    let leaf_ext = supercopy::core::path_utils::to_extended_path(&leaf);
    std::fs::write(&leaf_ext, b"deep-payload").expect("write deep leaf");

    let mut items = Vec::new();
    let mut next_id = 1u64;
    assert!(scan_directory(&src, &dst, JobKind::Copy, &mut items, &mut next_id, None));

    let leaf_item = items
        .iter()
        .find(|i| !i.is_directory && i.source.ends_with("nested_leaf.txt"))
        .expect("leaf item discovered");
    let expected_suffix = format!("\\{seg}\\{seg}\\{seg}\\{seg}\\{seg}\\{seg}\\nested_leaf.txt");
    assert!(
        leaf_item.destination.ends_with(&expected_suffix),
        "deep file was flattened into dest_root: {}",
        leaf_item.destination
    );
}

#[test]
fn c8_small_file_failure_is_counted_once() {
    let temp = TestTempDir::new("c8_small_fail");
    let missing = temp.join_str("does_not_exist.txt");
    let dst = temp.join_str("out.txt");
    let item = make_item(1, &missing, &dst, 128);
    let mut opts = CopyOptions::default();
    opts.small_file_bytes = 256 * 1024;
    opts.verify = false;
    let mut engine = CopyEngine::new();
    assert!(engine.start(&[item], &opts));
    engine.wait();
    assert_eq!(engine.state(), EngineState::Failed);
    assert_eq!(
        engine.progress().failed_files,
        1,
        "small-file failure must not fall through and double-count failed_files"
    );
}

#[test]
fn h1_overlapped_non_perfect_verify_succeeds_under_out_of_order_completions() {
    let temp = TestTempDir::new("h1_overlap_verify");
    let src = temp.join_str("ooo_src.bin");
    let dst = temp.join_str("ooo_dst.bin");
    let size = 2 * 1024 * 1024 + 37;
    create_file_with_pattern(&src, size);

    let mut opts = CopyOptions::default();
    opts.overlap_io_num = 4;
    opts.buffer_bytes = 256 * 1024;
    opts.io_unit_bytes = 256 * 1024;
    opts.verify = true;
    opts.verify_perfect = false;
    opts.conflict = ConflictPolicy::Overwrite;

    force_out_of_order_overlapped_completions(true);
    let mut engine = CopyEngine::new();
    assert!(engine.start(&[make_item(1, &src, &dst, size as u64)], &opts));
    engine.wait();
    force_out_of_order_overlapped_completions(false);

    assert_eq!(
        engine.state(),
        EngineState::Completed,
        "out-of-order overlapped verify failed: {:?}",
        failure_details()
    );
    assert_eq!(get_file_size(&dst), size as u64);
    assert!(compare_file_contents(&src, &dst));
}

#[test]
fn h6_serial_move_does_not_delete_unrelated_parent_directory() {
    let temp = TestTempDir::new("h6_serial_move");
    let parent = temp.join_str("unrelated_parent");
    let dst_dir = temp.join_str("dst");
    ensure_directory_exists(&parent);
    ensure_directory_exists(&dst_dir);

    let src_file = format!("{parent}\\only_file.txt");
    let dst_file = format!("{dst_dir}\\only_file.txt");
    create_file_with_content(&src_file, b"payload");

    let item = JobItem {
        id: 1,
        source: src_file.clone(),
        destination: dst_file.clone(),
        size: 7,
        kind: JobKind::Move,
        ..JobItem::default()
    };
    let mut opts = CopyOptions::default();
    opts.transfer_mode = TransferMode::MoveOverwrite;
    opts.serial_move = true;
    opts.conflict = ConflictPolicy::Overwrite;

    let mut engine = CopyEngine::new();
    assert!(engine.start(&[item], &opts));
    engine.wait();
    assert_eq!(engine.state(), EngineState::Completed);
    assert!(!file_exists(&src_file));
    assert!(file_exists(&dst_file));
    assert!(
        directory_exists(&parent),
        "serial_move must not delete a parent folder that was not part of the Move job"
    );
}

#[test]
fn m1_modified_name_same_dir_copies_with_unique_name() {
    let temp = TestTempDir::new("m1_same_dir");
    let file = temp.join_str("doc.txt");
    create_file_with_content(&file, b"hello same dir");

    let item = make_item(1, &file, &file, 14);
    let mut opts = CopyOptions::default();
    opts.modified_name_same_dir = true;
    opts.conflict = ConflictPolicy::Overwrite;

    let mut engine = CopyEngine::new();
    assert!(engine.start(&[item], &opts));
    engine.wait();
    assert_eq!(engine.state(), EngineState::Completed);

    let renamed = temp.join_str("doc (1).txt");
    assert!(file_exists(&renamed), "expected renamed copy at {renamed}");
    assert!(compare_file_contents(&file, &renamed));
}

#[test]
fn m2_m3_m4_filter_rename_conflict_and_extended_volume_root() {
    // M2: nested dir under excluded folder + Unicode '?' wildcard.
    // `FileFilter::default()` intentionally copies every folder (see its contract test in
    // `src/core/filter.rs`); folder exclusions are the opt-in developer preset's job.
    let filter = FileFilter::developer_preset();
    let nested_git_dir = JobItem {
        id: 1,
        source: r"C:\Proj\.git\objects\pack".to_owned(),
        destination: r"D:\Out\.git\objects\pack".to_owned(),
        is_directory: true,
        ..JobItem::default()
    };
    assert!(!filter.should_include(&nested_git_dir));
    assert!(wildcard_match("?.txt", "日.txt"));
    assert!(!wildcard_match("?.txt", "日本.txt"));

    // M3: rename template without {num} does not overwrite or spin 99,999 times
    let temp = TestTempDir::new("m3_rename");
    let src = temp.join_str("report.pdf");
    create_file_with_content(&src, b"pdf");
    let temp_dir_str = temp.path().to_string_lossy().into_owned();
    let first = generate_unique_renamed_path(&src, &temp_dir_str, "{name}_copy", 3);
    create_file_with_content(&first, b"existing");
    let second = generate_unique_renamed_path(&src, &temp_dir_str, "{name}_copy", 3);
    assert_ne!(first, second);
    assert!(!file_exists(&second));

    // M3: conflict rename with u32::MAX must not overflow/panic
    let huge = temp.join_str("file (4294967295).txt");
    create_file_with_content(&huge, b"x");
    let next = generate_renamed_path(&huge);
    assert!(!file_exists(&next));

    // M4: extended prefixes
    assert_eq!(volume_root(r"\\?\C:\foo\bar"), r"C:\");
    assert_eq!(volume_root(r"\\?\UNC\server\share\dir\file"), r"\\server\share\");
}

#[test]
fn part1b_and_2b_security_and_panic_guards() {
    // DPAPI credentials: non-ASCII corrupted hex must return Err (no UTF-8 slice panic)
    assert!(decrypt_password("éé").is_err());
    let enc = encrypt_password("s3cr3t!").expect("encrypt");
    assert_eq!(decrypt_password(&enc).expect("decrypt"), "s3cr3t!");

    // Disk space check must walk up from non-existent subfolder instead of failing open
    let nonexistent = r"C:\SuperCopy_NonExistent_Subdir_12345\Deep\Child";
    let free = get_available_free_space(nonexistent);
    assert!(
        free.is_some_and(|b| b > 0),
        "disk space check should resolve ancestor volume for non-existent destination folder"
    );

    // Jobs parser must not panic on malformed JSON blocks
    assert!(parse_jobs("[bad, {incomplete, }]").is_empty());

    // Updater must reject lookalike loopback domains over plaintext HTTP
    assert!(Updater::download_file("http://127.0.0.1.evil.com/x.exe", "ignored.exe", None).is_err());
    assert!(Updater::download_file("http://localhost.evil.com/x.exe", "ignored.exe", None).is_err());
}
