//! Integration tests for the off-thread job builder (`ui::main_window::build_job_items` /
//! `ScanWorker`) that replaced the inline `path_utils::scan_directory` calls.
//!
//! These tests prove the non-regression contract: the item list, ids and destinations are
//! byte-for-byte what the old inline scanner produced (the reference is the same
//! `path_utils::scan_directory_with_policy` call), filters and per-entry id maps are preserved,
//! and the build really runs on a worker thread with progress/cancel support.
//!
//! The 12k-file stress test is `#[ignore]`d (slow to create the tree):
//!
//! ```text
//! cargo test --release --test test_scan_job -- --ignored --nocapture large_tree
//! ```

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::atomic::AtomicUsize;
use std::time::{Duration, Instant};

use supercopy::core::filter::FileFilter;
use supercopy::core::path_utils;
use supercopy::core::remote::RemoteEndpoint;
use supercopy::core::types::{ItemState, JobItem, JobKind, SymlinkPolicy, TransferMode};
use supercopy::ui::main_window::{
    build_job_items, nfs_child_url, scan_remote_tree, sftp_child_url, RemoteScanEntry, ScanEntry,
    ScanOutcome, ScanRequest, ScanWorker,
};

static UNIQUE_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn scratch_dir(label: &str) -> PathBuf {
    let base = std::env::current_dir().expect("current directory for the scratch folder");
    let dir = base.join("target").join(format!(
        "test-scan-{}-{}-{}",
        label,
        std::process::id(),
        UNIQUE_COUNTER.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create the scratch folder");
    dir
}

fn write_file(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create the test file's parent");
    }
    std::fs::write(path, bytes).expect("write the test file");
}

fn request_for(
    entries: Vec<ScanEntry>,
    destination: &str,
    kind: JobKind,
    transfer_mode: TransferMode,
    filter: FileFilter,
) -> ScanRequest {
    ScanRequest {
        entries,
        normalized_destination: destination.to_owned(),
        kind,
        transfer_mode,
        filter,
        symlink_policy: SymlinkPolicy::Skip,
        large_fetch: false,
    }
}

fn default_filter() -> FileFilter {
    // Explicit filter (not `from_settings`): the default settings exclude folders named
    // "target"/"bin"/"obj", which would hide the whole scratch tree (it lives under `target\`).
    FileFilter {
        include_files: vec!["*".to_owned()],
        exclude_files: vec!["*.tmp".to_owned(), "*.bak".to_owned()],
        exclude_folders: vec!["node_modules".to_owned()],
        min_size_bytes: 0,
        max_size_bytes: 0,
        from_date_unix: 0,
        to_date_unix: 0,
    }
}

/// A small mixed tree: 3 folder levels, files in each, one file the default filter excludes.
fn mixed_tree(root: &Path) -> PathBuf {
    let source = root.join("source");
    write_file(&source.join("alpha").join("a1.bin"), b"a1");
    write_file(&source.join("alpha").join("nested").join("n1.bin"), b"n1");
    write_file(&source.join("alpha").join("nested").join("n2.bin"), b"n2");
    write_file(&source.join("beta").join("b1.bin"), b"b1");
    write_file(&source.join("top.bin"), b"top");
    write_file(&source.join("skip.tmp"), b"tmp");
    source
}

fn entry(source: &Path, is_directory: bool) -> ScanEntry {
    ScanEntry {
        path: source.to_string_lossy().into_owned(),
        is_directory,
        size: if is_directory {
            0
        } else {
            std::fs::metadata(source).map(|m| m.len()).unwrap_or(0)
        },
    }
}

fn scan_without_progress(request: &ScanRequest) -> ScanOutcome {
    build_job_items(request, &AtomicBool::new(false), &mut |_count| {})
}

/// The previous inline implementation: emit the same items with `scan_directory_with_policy`.
/// Returns the emitted items and the final id counter (so the Delete-mode root id is predictable).
fn reference_scan(request: &ScanRequest) -> (Vec<JobItem>, u64) {
    let mut items = Vec::new();
    let mut next_id = 0u64;
    let mut issues = Vec::new();
    for entry in &request.entries {
        if entry.is_directory {
            let name = path_utils::get_file_name(&entry.path);
            let destination_root = if name.is_empty() {
                request.normalized_destination.clone()
            } else {
                path_utils::combine_path(&request.normalized_destination, &name)
            };
            path_utils::scan_directory_with_policy(
                &entry.path,
                &destination_root,
                request.kind,
                request.symlink_policy,
                &mut items,
                &mut next_id,
                None,
                &mut issues,
            );
        } else {
            next_id += 1;
            items.push(JobItem {
                id: next_id,
                source: entry.path.clone(),
                destination: path_utils::combine_path(
                    &request.normalized_destination,
                    &path_utils::get_file_name(&entry.path),
                ),
                size: path_utils::get_file_size(&entry.path),
                kind: request.kind,
                state: ItemState::Queued,
                bytes_transferred: 0,
                error_code: 0,
                error_message: String::new(),
                is_directory: false,
            verified: false,
            });
        }
    }
    (items, next_id)
}

fn reference_items(request: &ScanRequest) -> Vec<JobItem> {
    reference_scan(request).0
}

fn tuple(item: &JobItem) -> (u64, String, String, bool) {
    (
        item.id,
        item.source.clone(),
        item.destination.clone(),
        item.is_directory,
    )
}

#[test]
fn folder_scan_order_ids_and_destinations_match_the_inline_scanner() {
    let root = scratch_dir("parity");
    let source = mixed_tree(&root);
    let destination = root.join("dest");
    std::fs::create_dir_all(&destination).unwrap();
    let request = request_for(
        vec![entry(&source, true)],
        &destination.to_string_lossy(),
        JobKind::Copy,
        TransferMode::DiffSizeDate,
        default_filter(),
    );

    let outcome = scan_without_progress(&request);
    assert_eq!(outcome.error, None);
    assert!(!outcome.cancelled);
    assert!(outcome.issues.is_empty(), "{:?}", outcome.issues);

    let reference: Vec<JobItem> = reference_items(&request)
        .into_iter()
        .filter(|item| request.filter.should_include(item))
        .collect();
    assert!(!reference.is_empty());
    let got: Vec<_> = outcome.items.iter().map(tuple).collect();
    let expected: Vec<_> = reference.iter().map(tuple).collect();
    assert_eq!(got, expected, "order/ids/destinations must not regress");

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn filters_and_per_entry_id_maps_are_preserved() {
    let root = scratch_dir("filter");
    let source = mixed_tree(&root);
    let destination = root.join("dest");
    std::fs::create_dir_all(&destination).unwrap();
    let mut filter = default_filter();
    filter.exclude_files.push("*.bin".to_owned());
    let request = request_for(
        vec![entry(&source, true)],
        &destination.to_string_lossy(),
        JobKind::Copy,
        TransferMode::DiffSizeDate,
        filter,
    );

    let outcome = scan_without_progress(&request);
    // Every `.bin` is excluded; only the directory items survive to the item list.
    assert!(outcome.items.iter().all(|item| item.is_directory), "{:?}", outcome.items);
    assert_eq!(outcome.entry_ids.len(), 1);
    let ids: Vec<u64> = outcome.items.iter().map(|item| item.id).collect();
    assert_eq!(outcome.entry_ids[0], ids, "the per-entry id map is the item ids");

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn single_file_entry_keeps_its_destination_and_id() {
    let root = scratch_dir("file");
    let file = root.join("source").join("only.bin");
    write_file(&file, b"payload");
    let destination = root.join("dest");
    std::fs::create_dir_all(&destination).unwrap();
    let request = request_for(
        vec![entry(&file, false)],
        &destination.to_string_lossy(),
        JobKind::Copy,
        TransferMode::DiffSizeDate,
        default_filter(),
    );

    let outcome = scan_without_progress(&request);
    assert_eq!(outcome.items.len(), 1);
    assert_eq!(outcome.items[0].id, 1);
    assert_eq!(
        outcome.items[0].destination,
        path_utils::combine_path(&destination.to_string_lossy(), "only.bin")
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn delete_mode_keeps_the_directory_root_item_after_its_children() {
    let root = scratch_dir("delete");
    let source = mixed_tree(&root);
    let request = request_for(
        vec![entry(&source, true)],
        "",
        JobKind::Copy,
        TransferMode::DeleteAll,
        default_filter(),
    );

    let outcome = scan_without_progress(&request);
    assert_eq!(outcome.error, None);
    // Delete mode scans with no destination root (destinations stay relative/empty) and appends
    // the selected directory itself.
    let mut reference = Vec::new();
    let mut reference_next_id = 0u64;
    let mut issues = Vec::new();
    path_utils::scan_directory_with_policy(
        &source.to_string_lossy(),
        "",
        JobKind::Copy,
        SymlinkPolicy::Skip,
        &mut reference,
        &mut reference_next_id,
        None,
        &mut issues,
    );
    let reference: Vec<JobItem> = reference
        .into_iter()
        .filter(|item| request.filter.should_include(item))
        .collect();
    let mut expected: Vec<_> = reference.iter().map(tuple).collect();
    expected.push((
        reference_next_id + 1,
        source.to_string_lossy().into_owned(),
        String::new(),
        true,
    ));
    let got: Vec<_> = outcome.items.iter().map(tuple).collect();
    assert_eq!(got, expected);
    assert!(outcome.items.last().unwrap().is_directory);

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn destination_inside_the_source_is_a_failed_scan() {
    let root = scratch_dir("inside");
    let source = mixed_tree(&root);
    let inside = source.join("inner");
    let request = request_for(
        vec![entry(&source, true)],
        &inside.to_string_lossy(),
        JobKind::Copy,
        TransferMode::DiffSizeDate,
        default_filter(),
    );

    let outcome = scan_without_progress(&request);
    assert!(
        outcome
            .error
            .as_deref()
            .is_some_and(|error| error.contains("destination cannot be inside")),
        "{:?}",
        outcome.error
    );
    assert!(outcome.items.is_empty());

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_cancelled_request_stops_immediately() {
    let root = scratch_dir("cancel");
    let source = mixed_tree(&root);
    let destination = root.join("dest");
    std::fs::create_dir_all(&destination).unwrap();
    let request = request_for(
        vec![entry(&source, true)],
        &destination.to_string_lossy(),
        JobKind::Copy,
        TransferMode::DiffSizeDate,
        default_filter(),
    );
    let cancel = AtomicBool::new(true);
    let outcome = build_job_items(&request, &cancel, &mut |_count| {});
    assert!(outcome.cancelled);
    assert!(outcome.items.is_empty());
    assert!(outcome.entry_ids.is_empty());

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn the_scan_worker_runs_off_the_ui_thread_and_reports_progress() {
    let root = scratch_dir("worker");
    let source = root.join("source");
    for folder in 0..20 {
        for file in 0..100 {
            write_file(
                &source
                    .join(format!("dir{folder:02}"))
                    .join(format!("file{file:03}.bin")),
                b"x",
            );
        }
    }
    let destination = root.join("dest");
    std::fs::create_dir_all(&destination).unwrap();
    let request = request_for(
        vec![entry(&source, true)],
        &destination.to_string_lossy(),
        JobKind::Copy,
        TransferMode::DiffSizeDate,
        default_filter(),
    );
    let expected = reference_items(&request).len();

    let caller_thread = std::thread::current().id();
    let worker = ScanWorker::start(request).expect("start the scan worker");

    let deadline = Instant::now() + Duration::from_secs(120);
    while Instant::now() < deadline && !worker.is_finished() {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(worker.is_finished(), "the scan worker must finish");
    let outcome = worker.take_outcome().expect("the worker stores its outcome");
    assert_eq!(outcome.error, None);
    assert!(!outcome.cancelled);
    assert_eq!(outcome.items.len(), expected);
    assert!(
        worker.scanned_count() > 0,
        "incremental progress must be observable while the worker runs"
    );
    assert_ne!(
        worker.worker_thread_id(),
        Some(caller_thread),
        "the job build must run on a worker thread, not the caller's thread"
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_cancelled_worker_reports_a_cancelled_outcome() {
    let root = scratch_dir("worker-cancel");
    let source = root.join("source");
    for folder in 0..10 {
        for file in 0..50 {
            write_file(
                &source.join(format!("d{folder}")).join(format!("f{file}.bin")),
                b"x",
            );
        }
    }
    let destination = root.join("dest");
    std::fs::create_dir_all(&destination).unwrap();
    let request = request_for(
        vec![entry(&source, true)],
        &destination.to_string_lossy(),
        JobKind::Copy,
        TransferMode::DiffSizeDate,
        default_filter(),
    );

    let worker = ScanWorker::start(request).expect("start the scan worker");
    worker.cancel();
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline && !worker.is_finished() {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(worker.is_finished(), "a cancelled worker must stop");
    // Either the cancel was observed (the outcome is cancelled) or the tiny tree finished first;
    // both are honest, but a cancelled outcome must never carry a startable list.
    if let Some(outcome) = worker.take_outcome() {
        if outcome.cancelled {
            assert!(outcome.items.is_empty());
        }
    }

    let _ = std::fs::remove_dir_all(&root);
}

/// Stress test: 12k files across 40 folders. Slow to create, hence `#[ignore]`d.
///
/// ```text
/// cargo test --release --test test_scan_job -- --ignored --nocapture large_tree
/// ```
#[test]
#[ignore = "stress: creates 12,000 files; run with: cargo test --release --test test_scan_job -- --ignored large_tree"]
fn large_tree_scan_reports_incremental_progress_without_blocking() {
    let root = scratch_dir("stress");
    let source = root.join("source");
    for folder in 0..40 {
        for file in 0..300 {
            write_file(
                &source
                    .join(format!("dir{folder:02}"))
                    .join(format!("file{file:03}.bin")),
                b"x",
            );
        }
    }
    let destination = root.join("dest");
    std::fs::create_dir_all(&destination).unwrap();
    let request = request_for(
        vec![entry(&source, true)],
        &destination.to_string_lossy(),
        JobKind::Copy,
        TransferMode::DiffSizeDate,
        default_filter(),
    );

    let mut callbacks = 0usize;
    let mut last = 0u64;
    let mut monotonic = true;
    let started = Instant::now();
    let outcome = build_job_items(&request, &AtomicBool::new(false), &mut |count| {
        callbacks += 1;
        if count < last {
            monotonic = false;
        }
        last = count;
    });
    let elapsed = started.elapsed();

    // 12,000 files + 40 directory items, all included by the default filter.
    assert_eq!(outcome.items.len(), 12_040, "every file must be enumerated");
    assert_eq!(outcome.error, None);
    assert!(outcome.issues.is_empty(), "{:?}", outcome.issues);
    assert!(monotonic, "progress ids must be monotonic");
    assert!(
        callbacks >= 1_000,
        "progress must be reported incrementally (got {callbacks} callbacks)"
    );
    assert_eq!(last, 12_040);
    assert!(
        elapsed < Duration::from_secs(120),
        "the stress scan should not take minutes ({elapsed:?})"
    );

    let _ = std::fs::remove_dir_all(&root);
}

// ---------------------------------------------------------------------------------------------
// SFTP v3 / NFSv3 remote tree scan (t19)
// ---------------------------------------------------------------------------------------------

#[test]
fn sftp_child_urls_match_the_site_manager_shape() {
    assert_eq!(
        sftp_child_url("nas", 22, Some("alice"), "/share/file.txt"),
        "sftp://alice@nas/share/file.txt"
    );
    // Non-default port and userinfo are percent-encoded; the path itself is raw (SFTP paths are
    // not decoded by the transport, so names with spaces stay readable).
    assert_eq!(
        sftp_child_url("nas", 2222, Some("al ice"), "share/x y.txt"),
        "sftp://al%20ice@nas:2222/share/x y.txt"
    );
    assert_eq!(sftp_child_url("nas", 22, None, "/"), "sftp://nas/");

    let child = sftp_child_url("nas", 2222, Some("alice"), "/share/file.txt");
    match RemoteEndpoint::parse(&child) {
        RemoteEndpoint::Sftp {
            host,
            port,
            user,
            pass,
            path,
        } => {
            assert_eq!(host, "nas");
            assert_eq!(port, 2222);
            assert_eq!(user.as_deref(), Some("alice"));
            assert_eq!(pass, None, "the password must never enter the URL");
            assert_eq!(path, "/share/file.txt");
        }
        other => panic!("expected an SFTP endpoint, got {other:?}"),
    }
}

#[test]
fn nfs_child_urls_preserve_the_export_ports_and_ids() {
    let endpoint = RemoteEndpoint::Nfs3 {
        host: "nas".into(),
        port: 2049,
        mount_port: 20048,
        export: "/volume1/data".into(),
        path: "/dir".into(),
        uid: 1000,
        gid: 100,
    };
    let child = nfs_child_url(&endpoint, "/dir/report.pdf");
    match RemoteEndpoint::parse(&child) {
        RemoteEndpoint::Nfs3 {
            host,
            port,
            mount_port,
            export,
            path,
            uid,
            gid,
        } => {
            assert_eq!(host, "nas");
            assert_eq!(port, 2049);
            assert_eq!(mount_port, 20048, "the mount port must survive: {child}");
            assert_eq!(export, "/volume1/data", "the nested export must survive: {child}");
            assert_eq!(path, "/dir/report.pdf");
            assert_eq!((uid, gid), (1000, 100));
        }
        other => panic!("expected an NFSv3 endpoint, got {other:?}"),
    }

    // A root export cannot be recovered from the first path component, so it travels explicitly.
    let root = RemoteEndpoint::Nfs3 {
        host: "nas".into(),
        port: 0,
        mount_port: 0,
        export: "/".into(),
        path: "/".into(),
        uid: 0,
        gid: 0,
    };
    let child = nfs_child_url(&root, "/a.txt");
    match RemoteEndpoint::parse(&child) {
        RemoteEndpoint::Nfs3 { export, path, .. } => {
            assert_eq!(export, "/");
            assert_eq!(path, "/a.txt");
        }
        other => panic!("expected an NFSv3 endpoint, got {other:?}"),
    }
}

#[test]
fn the_remote_tree_scanner_emits_directories_before_their_contents() {
    let listing = |dir: &str| -> Result<Vec<RemoteScanEntry>, String> {
        match dir {
            "/share" => Ok(vec![
                RemoteScanEntry {
                    name: "sub".into(),
                    is_directory: true,
                    is_symlink: false,
                    size: 0,
                },
                RemoteScanEntry {
                    name: "a.txt".into(),
                    is_directory: false,
                    is_symlink: false,
                    size: 3,
                },
                // A symlink that points at a directory must become a file item, never a recursion.
                RemoteScanEntry {
                    name: "link".into(),
                    is_directory: true,
                    is_symlink: true,
                    size: 0,
                },
            ]),
            "/share/sub" => Ok(vec![
                RemoteScanEntry {
                    name: ".".into(),
                    is_directory: true,
                    is_symlink: false,
                    size: 0,
                },
                RemoteScanEntry {
                    name: "..".into(),
                    is_directory: true,
                    is_symlink: false,
                    size: 0,
                },
                RemoteScanEntry {
                    name: "b.txt".into(),
                    is_directory: false,
                    is_symlink: false,
                    size: 4,
                },
            ]),
            other => Err(format!("the scanner asked for an unexpected directory: {other}")),
        }
    };

    let mut visited: Vec<String> = Vec::new();
    let mut reported: Vec<u64> = Vec::new();
    let mut next_id = 100u64;
    let items = scan_remote_tree(
        "/share",
        "C:\\dest",
        JobKind::Copy,
        &mut next_id,
        &AtomicBool::new(false),
        &mut |id| reported.push(id),
        |dir| {
            visited.push(dir.to_owned());
            listing(dir)
        },
        |child| format!("sftp://nas{child}"),
    )
    .expect("the fake remote tree must scan");

    let summary: Vec<(u64, String, String, bool)> = items
        .iter()
        .map(|item| {
            (
                item.id,
                item.source.clone(),
                item.destination.clone(),
                item.is_directory,
            )
        })
        .collect();
    assert_eq!(
        summary,
        vec![
            (101, "sftp://nas/share/sub".to_owned(), "C:\\dest\\sub".to_owned(), true),
            (102, "sftp://nas/share/a.txt".to_owned(), "C:\\dest\\a.txt".to_owned(), false),
            (103, "sftp://nas/share/link".to_owned(), "C:\\dest\\link".to_owned(), false),
            (104, "sftp://nas/share/sub/b.txt".to_owned(), "C:\\dest\\sub\\b.txt".to_owned(), false),
        ]
    );
    assert_eq!(reported, vec![101, 102, 103, 104], "progress must be per item");
    assert_eq!(next_id, 104, "ids are allocated in scan order");
    assert_eq!(visited, vec!["/share", "/share/sub"], "every real directory is visited once");
    // Directories-first: the directory item precedes anything inside it.
    let sub = items.iter().position(|item| item.destination.ends_with("\\sub")).unwrap();
    let nested = items
        .iter()
        .position(|item| item.destination.ends_with("\\sub\\b.txt"))
        .unwrap();
    assert!(sub < nested);
}

#[test]
fn a_remote_tree_destination_can_itself_be_remote() {
    let mut next_id = 0u64;
    let items = scan_remote_tree(
        "/share",
        "sftp://nas/dest",
        JobKind::Copy,
        &mut next_id,
        &AtomicBool::new(false),
        &mut |_| {},
        |_dir| {
            Ok(vec![RemoteScanEntry {
                name: "a.txt".into(),
                is_directory: false,
                is_symlink: false,
                size: 1,
            }])
        },
        |child| format!("nfs://nas{child}"),
    )
    .expect("the fake remote tree must scan");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].destination, "sftp://nas/dest/a.txt");
}

#[test]
fn a_cancelled_remote_tree_scan_stops_before_listing_again() {
    let cancel = AtomicBool::new(true);
    let mut listed = 0usize;
    let mut next_id = 0u64;
    let items = scan_remote_tree(
        "/share",
        "C:\\dest",
        JobKind::Copy,
        &mut next_id,
        &cancel,
        &mut |_| {},
        |_dir| {
            listed += 1;
            Ok(Vec::new())
        },
        |child| child.to_owned(),
    )
    .expect("a cancelled scan is not an error");
    assert!(items.is_empty());
    assert_eq!(listed, 0, "no directory is listed after the cancel");
}

#[test]
fn build_job_items_never_falls_silently_through_for_sftp_and_nfs_directories() {
    let destination = scratch_dir("remote-roots");
    let destination_text = destination.to_string_lossy().to_string();

    // SFTP without a user name fails before any socket is opened; the entry must still surface as
    // one directory item plus an honest issue instead of scanning to zero items.
    let sftp = request_for(
        vec![ScanEntry {
            path: "sftp://127.0.0.1:1/share".to_owned(),
            is_directory: true,
            size: 0,
        }],
        &destination_text,
        JobKind::Copy,
        TransferMode::CopyOverwrite,
        default_filter(),
    );
    let outcome = scan_without_progress(&sftp);
    assert_eq!(outcome.items.len(), 1, "{:?}", outcome.issues);
    assert!(outcome.items[0].is_directory);
    assert_eq!(
        outcome.items[0].destination,
        path_utils::combine_path(&destination_text, "share")
    );
    assert_eq!(outcome.issues.len(), 1);
    assert!(outcome.issues[0].contains("user name"), "{:?}", outcome.issues);

    // NFS with explicit ports fails on the refused loopback connection (no portmapper probe).
    let nfs = request_for(
        vec![ScanEntry {
            path: "nfs://127.0.0.1:1/share?mountport=1".to_owned(),
            is_directory: true,
            size: 0,
        }],
        &destination_text,
        JobKind::Copy,
        TransferMode::CopyOverwrite,
        default_filter(),
    );
    let outcome = scan_without_progress(&nfs);
    assert_eq!(outcome.items.len(), 1, "{:?}", outcome.issues);
    assert!(outcome.items[0].is_directory);
    assert_eq!(outcome.items[0].destination, destination_text);
    assert_eq!(outcome.issues.len(), 1);
    assert!(outcome.issues[0].starts_with("NFS"), "{:?}", outcome.issues);

    let _ = std::fs::remove_dir_all(&destination);
}

#[test]
fn empty_selected_folder_emits_root_item_while_filtered_nonempty_folder_is_empty() {
    let root = scratch_dir("empty-vs-filtered");
    let empty_src = root.join("empty_folder");
    let filtered_src = root.join("filtered_folder");
    let destination = root.join("dest");
    std::fs::create_dir_all(&empty_src).unwrap();
    std::fs::create_dir_all(&filtered_src).unwrap();
    std::fs::create_dir_all(&destination).unwrap();
    write_file(&filtered_src.join("tiny.bin"), &[1u8; 64]);

    // 1. Genuinely empty selected folder emits its root directory item (`SUB-5`).
    let empty_req = request_for(
        vec![entry(&empty_src, true)],
        &destination.to_string_lossy(),
        JobKind::Copy,
        TransferMode::DiffSizeDate,
        FileFilter::default(),
    );
    let empty_outcome = scan_without_progress(&empty_req);
    assert_eq!(empty_outcome.error, None);
    assert!(empty_outcome.issues.is_empty());
    assert_eq!(empty_outcome.items.len(), 1);
    assert!(empty_outcome.items[0].is_directory);
    assert_eq!(
        empty_outcome.items[0].destination,
        path_utils::combine_path(&destination.to_string_lossy(), "empty_folder")
    );

    // 2. Non-empty folder whose children are all rejected by `min_size_bytes` produces 0 items.
    let filtered_req = request_for(
        vec![entry(&filtered_src, true)],
        &destination.to_string_lossy(),
        JobKind::Copy,
        TransferMode::DiffSizeDate,
        FileFilter {
            min_size_bytes: 10_240,
            ..FileFilter::default()
        },
    );
    let filtered_outcome = scan_without_progress(&filtered_req);
    assert_eq!(filtered_outcome.error, None);
    assert!(filtered_outcome.issues.is_empty());
    assert!(
        filtered_outcome.items.is_empty(),
        "filtered-out non-empty folder must not emit a synthetic root item: {:?}",
        filtered_outcome.items
    );

    let _ = std::fs::remove_dir_all(&root);
}
