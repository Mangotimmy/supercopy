//! Integration test: SymlinkPolicy `Skip` / `CopyAsLink` / `Follow`.
//!
//! Fixtures are built with NTFS junctions, which (unlike symbolic links) can be created without
//! `SeCreateSymbolicLinkPrivilege` and therefore work in an unelevated test run. The file-symlink
//! path is exercised when the process can create symbolic links (administrator or Developer Mode);
//! otherwise the test verifies the explicit privilege error that the engine must report.

mod common;
use common::{compare_file_contents, create_file_with_content, TestTempDir};

use std::fs;
use std::sync::atomic::AtomicBool;

use windows::Win32::Foundation::ERROR_PRIVILEGE_NOT_HELD;

use supercopy::core::engine::{failure_details, CopyEngine};
use supercopy::core::path_utils::{
    combine_path, create_junction, create_symbolic_link, delete_link_only,
    describe_link_copy_error, ensure_directory_exists, get_file_name, is_directory_link,
    is_reparse_point, is_same_path, read_link_target, scan_directory_with_policy,
    MAX_SYMLINK_FOLLOW_DEPTH,
};
use supercopy::core::state_machine::EngineState;
use supercopy::core::types::{CopyOptions, JobItem, JobKind, SymlinkPolicy};

fn make_item(id: u64, source: &str, destination: &str, kind: JobKind) -> JobItem {
    JobItem {
        id,
        source: source.to_string(),
        destination: destination.to_string(),
        kind,
        ..JobItem::default()
    }
}

fn scan(
    source_root: &str,
    dest_root: &str,
    kind: JobKind,
    policy: SymlinkPolicy,
) -> (Vec<JobItem>, Vec<String>) {
    let mut items = Vec::new();
    let mut next_id = 0u64;
    let cancel = AtomicBool::new(false);
    let mut issues = Vec::new();
    let ok = scan_directory_with_policy(
        source_root,
        dest_root,
        kind,
        policy,
        &mut items,
        &mut next_id,
        Some(&cancel),
        &mut issues,
    );
    assert!(ok, "scan_directory_with_policy returned false");
    (items, issues)
}

fn copy_options(policy: SymlinkPolicy, verify: bool) -> CopyOptions {
    CopyOptions {
        workers: 1,
        buffer_bytes: 64 * 1024,
        small_file_bytes: 0,
        symlink_policy: policy,
        verify,
        ..CopyOptions::default()
    }
}

/// `source/` with a real payload file and a `source/junction/` directory link whose target
/// (`outside/linked_target/`) holds a file that must never be copied as content.
fn build_tree(temp: &TestTempDir) -> (String, String, String) {
    let source = temp.join_str("source");
    let dest = temp.join_str("dest");
    let outside = temp.join_str("outside");
    assert!(ensure_directory_exists(&source));
    assert!(ensure_directory_exists(&outside));

    let payload = combine_path(&source, "payload.txt");
    create_file_with_content(&payload, b"real payload");

    let target_dir = combine_path(&outside, "linked_target");
    assert!(ensure_directory_exists(&target_dir));
    create_file_with_content(
        &combine_path(&target_dir, "target_only.txt"),
        b"target bytes must not be copied",
    );

    create_junction(&combine_path(&source, "junction"), &target_dir).expect("create junction");
    (source, dest, target_dir)
}

#[test]
fn skip_policy_ignores_directory_links_and_never_traverses_them() {
    let temp = TestTempDir::new("symlink_skip");
    let (source, dest, _target_dir) = build_tree(&temp);
    // A junction pointing back at its own parent must be harmless under Skip (and must not hang).
    create_junction(&combine_path(&source, "loop"), &source).expect("create loop junction");

    let (items, issues) = scan(&source, &dest, JobKind::Copy, SymlinkPolicy::Skip);

    // Skip never traverses or copies link content, but the scanner records each skipped
    // link/junction in `issues` (see `scan_directory_with_policy` in `src/core/path_utils.rs`).
    assert_eq!(
        issues.len(),
        2,
        "Skip must report exactly the two skipped links: {issues:?}"
    );
    assert!(
        issues
            .iter()
            .all(|issue| issue.contains("SymlinkPolicy::Skip")),
        "skipped-link issues must name the policy: {issues:?}"
    );
    assert_eq!(
        items.len(),
        1,
        "only the real payload may be emitted: {:?}",
        items.iter().map(|item| &item.source).collect::<Vec<_>>()
    );
    assert_eq!(get_file_name(&items[0].source), "payload.txt");
    assert!(
        !items.iter().any(|item| item.source.contains("target_only")),
        "junction targets must not be traversed under Skip"
    );
    assert!(!items.iter().any(|item| item.is_directory));
}

#[test]
fn copy_as_link_policy_emits_the_links_and_does_not_scan_their_targets() {
    let temp = TestTempDir::new("symlink_link_scan");
    let (source, dest, _target_dir) = build_tree(&temp);
    create_junction(&combine_path(&source, "loop"), &source).expect("create loop junction");

    let (items, issues) = scan(&source, &dest, JobKind::Copy, SymlinkPolicy::CopyAsLink);

    assert!(issues.is_empty(), "{issues:?}");
    let link_items: Vec<&JobItem> = items
        .iter()
        .filter(|item| {
            item.source.ends_with("junction") || item.source.ends_with("loop")
        })
        .collect();
    assert_eq!(link_items.len(), 2, "{items:?}");
    assert!(
        link_items
            .iter()
            .all(|item| item.is_directory && item.size == 0),
        "each link is a 0-byte directory item: {link_items:?}"
    );
    assert!(
        !items.iter().any(|item| item.source.contains("target_only")),
        "CopyAsLink must not scan the link target"
    );
    assert!(items.iter().any(|item| item.source.ends_with("payload.txt")));

    // A link selected as the scan root is also emitted as a single link item.
    let junction = combine_path(&source, "junction");
    let dest_root = combine_path(&dest, "junction");
    let (root_items, root_issues) =
        scan(&junction, &dest_root, JobKind::Copy, SymlinkPolicy::CopyAsLink);
    assert!(root_issues.is_empty(), "{root_issues:?}");
    assert_eq!(root_items.len(), 1);
    assert!(root_items[0].is_directory);
    assert_eq!(root_items[0].destination, dest_root);
}

#[test]
fn copy_as_link_recreates_a_junction_without_copying_target_bytes() {
    let temp = TestTempDir::new("symlink_link_copy");
    let (source, dest, target_dir) = build_tree(&temp);
    let source_junction = combine_path(&source, "junction");
    let dest_root = combine_path(&dest, "source");

    let (items, issues) = scan(&source, &dest_root, JobKind::Copy, SymlinkPolicy::CopyAsLink);
    assert!(issues.is_empty(), "{issues:?}");

    let mut engine = CopyEngine::new();
    assert!(engine.start(&items, &copy_options(SymlinkPolicy::CopyAsLink, true)));
    engine.wait();

    assert_eq!(
        engine.state(),
        EngineState::Completed,
        "failure details: {:?}",
        failure_details()
    );
    assert_eq!(engine.progress().failed_files, 0);

    let dest_junction = combine_path(&dest_root, "junction");
    assert!(
        is_reparse_point(&dest_junction),
        "the destination must be a recreated junction"
    );
    assert!(is_directory_link(&dest_junction));
    let source_target = read_link_target(&source_junction).expect("source junction target");
    let destination_target =
        read_link_target(&dest_junction).expect("destination junction target");
    assert_eq!(
        source_target.to_lowercase(),
        destination_target.to_lowercase(),
        "the recreated junction must point at the same target"
    );
    // Opening through both paths reaches the same directory -> it is a link, not a copy.
    assert!(is_same_path(&dest_junction, &target_dir));

    // The payload was copied and verified; no target-only bytes were transferred.
    assert!(compare_file_contents(
        &combine_path(&source, "payload.txt"),
        &combine_path(&dest_root, "payload.txt")
    ));
    assert_eq!(
        engine.progress().completed_bytes,
        b"real payload".len() as u64,
        "link items must not transfer target bytes"
    );
    assert_eq!(engine.progress().completed_files, 2);
}

#[test]
fn follow_policy_dereferences_junctions_and_copies_their_contents() {
    let temp = TestTempDir::new("symlink_follow_copy");
    let (source, dest, target_dir) = build_tree(&temp);
    let dest_root = combine_path(&dest, "source");

    let (items, issues) = scan(&source, &dest_root, JobKind::Copy, SymlinkPolicy::Follow);
    assert!(issues.is_empty(), "{issues:?}");
    assert!(
        items.iter().any(|item| item.source.ends_with("junction") && item.is_directory),
        "Follow must emit the linked directory: {items:?}"
    );
    assert!(
        items
            .iter()
            .any(|item| item.source.ends_with("target_only.txt")),
        "Follow must scan the junction target: {items:?}"
    );

    let mut engine = CopyEngine::new();
    assert!(engine.start(&items, &copy_options(SymlinkPolicy::Follow, true)));
    engine.wait();

    assert_eq!(
        engine.state(),
        EngineState::Completed,
        "failure details: {:?}",
        failure_details()
    );
    let dest_link = combine_path(&dest_root, "junction");
    assert!(
        !is_reparse_point(&dest_link),
        "Follow must materialise a real directory, not recreate the link"
    );
    assert!(compare_file_contents(
        &combine_path(&target_dir, "target_only.txt"),
        &combine_path(&dest_link, "target_only.txt")
    ));
}

#[test]
fn follow_policy_stops_on_a_self_referential_junction_with_an_error() {
    let temp = TestTempDir::new("symlink_follow_loop");
    let source = temp.join_str("source");
    assert!(ensure_directory_exists(&source));
    create_file_with_content(&combine_path(&source, "payload.txt"), b"payload");
    create_junction(&combine_path(&source, "loop"), &source).expect("create loop junction");

    let (items, issues) = scan(&source, &temp.join_str("dest"), JobKind::Copy, SymlinkPolicy::Follow);

    assert!(
        issues
            .iter()
            .any(|message| message.to_lowercase().contains("loop")),
        "the self-referential junction must terminate with a reported loop error: {issues:?}"
    );
    assert!(
        items.len() < 10,
        "the scan must terminate instead of expanding the loop: {items:?}"
    );
    assert!(items.iter().any(|item| item.source.ends_with("loop")));
    assert!(
        items.iter().all(|item| {
            let relative = item
                .source
                .strip_prefix(source.as_str())
                .unwrap_or(&item.source);
            relative
                .split(['\\', '/'])
                .filter(|component| *component == "loop")
                .count()
                <= 1
        }),
        "the loop junction must not be entered: {items:?}"
    );
}

#[test]
fn follow_policy_stops_at_the_symlink_depth_bound() {
    // A deliberately short root keeps the chain itself inside the Win32 path limits so only the
    // engine's own Follow depth bound can stop the traversal.
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.subsec_nanos())
        .unwrap_or(0);
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("integration-tmp")
        .join(format!("sd_{}_{unique}", std::process::id()));
    let root_str = root.to_string_lossy().into_owned();
    let source = combine_path(&root_str, "src");
    let chain = combine_path(&root_str, "c");
    std::fs::create_dir_all(&root).expect("create the depth-test root");
    assert!(ensure_directory_exists(&source));
    assert!(ensure_directory_exists(&chain));
    create_file_with_content(&combine_path(&source, "payload.txt"), b"payload");

    // A non-cyclic chain longer than the bound: only the depth limit can stop it.
    let depth = MAX_SYMLINK_FOLLOW_DEPTH + 2;
    for index in 0..depth {
        assert!(ensure_directory_exists(&combine_path(
            &chain,
            &format!("d{index}")
        )));
    }
    for index in 0..depth - 1 {
        let link = combine_path(&combine_path(&chain, &format!("d{index}")), "next");
        let target = combine_path(&chain, &format!("d{}", index + 1));
        create_junction(&link, &target).expect("create chain junction");
        assert!(
            is_reparse_point(&link),
            "chain junction {index} was not created: {link}"
        );
        let stored = read_link_target(&link).expect("stored chain target");
        assert!(
            stored.eq_ignore_ascii_case(&target),
            "chain junction {index} target mismatch: stored={stored} expected={target}"
        );
        assert!(
            supercopy::core::path_utils::directory_exists(&target),
            "chain target {index} missing: {target}"
        );
    }
    create_junction(
        &combine_path(&source, "start"),
        &combine_path(&chain, "d0"),
    )
    .expect("create start junction");

    let (items, issues) = scan(
        &source,
        &combine_path(&root_str, "dest"),
        JobKind::Copy,
        SymlinkPolicy::Follow,
    );
    common::remove_dir_all_safe(&root).ok();

    assert!(
        issues
            .iter()
            .any(|message| message.to_lowercase().contains("follow depth")),
        "the depth bound must be reported: {issues:?} (items: {})",
        items.len()
    );
    assert!(
        items.len() <= depth + 1,
        "no more than the bounded chain may be emitted, got {} items",
        items.len()
    );
}

#[test]
fn move_with_copy_as_link_removes_only_the_source_link() {
    let temp = TestTempDir::new("symlink_move_link");
    let (source, dest, target_dir) = build_tree(&temp);
    let source_junction = combine_path(&source, "junction");
    let dest_root = combine_path(&dest, "source");

    let (items, issues) = scan(&source, &dest_root, JobKind::Move, SymlinkPolicy::CopyAsLink);
    assert!(issues.is_empty(), "{issues:?}");
    assert_eq!(items.iter().filter(|item| item.kind == JobKind::Move).count(), items.len());

    let mut engine = CopyEngine::new();
    assert!(engine.start(&items, &copy_options(SymlinkPolicy::CopyAsLink, true)));
    engine.wait();

    assert_eq!(
        engine.state(),
        EngineState::Completed,
        "failure details: {:?}",
        failure_details()
    );
    // Only the source link disappeared; its target directory and content are untouched.
    assert!(
        !is_reparse_point(&source_junction) && !std::path::Path::new(&source_junction).exists(),
        "the source link must be removed by the Move"
    );
    let target_content = fs::read_to_string(combine_path(&target_dir, "target_only.txt"))
        .expect("the junction target must still exist after the Move");
    assert_eq!(target_content, "target bytes must not be copied");

    let dest_junction = combine_path(&dest_root, "junction");
    assert!(is_reparse_point(&dest_junction));
    assert!(is_same_path(&dest_junction, &target_dir));
}

#[test]
fn delete_link_only_removes_the_junction_but_not_its_target() {
    // The primitive the engine uses for a Move under Skip/CopyAsLink: deleting a link must never
    // recurse into, or delete anything inside, the directory it points at.
    let temp = TestTempDir::new("symlink_delete_link");
    let target_dir = temp.join_str("target");
    assert!(ensure_directory_exists(&target_dir));
    create_file_with_content(&combine_path(&target_dir, "keep.txt"), b"keep");
    let junction = temp.join_str("junction");
    create_junction(&junction, &target_dir).expect("create junction");
    assert!(is_reparse_point(&junction));

    delete_link_only(&junction).expect("delete the junction link");
    assert!(
        !is_reparse_point(&junction) && !std::path::Path::new(&junction).exists(),
        "the link itself must be gone"
    );
    let content = fs::read_to_string(combine_path(&target_dir, "keep.txt"))
        .expect("the junction target must survive");
    assert_eq!(content, "keep");
}

#[test]
fn copy_as_link_recreates_file_symlinks_or_reports_the_missing_privilege() {
    let temp = TestTempDir::new("symlink_file_link");
    let target = temp.join_str("target.txt");
    create_file_with_content(&target, b"file symlink target");

    let probe = temp.join_str("probe_link.txt");
    match create_symbolic_link(&probe, &target, false) {
        Ok(()) => {
            // Privileged / Developer Mode environment: exercise the real file-symlink copy.
            let destination = temp.join_str("copied_link.txt");
            let items = [make_item(
                1,
                &probe,
                &destination,
                JobKind::Copy,
            )];
            let mut engine = CopyEngine::new();
            assert!(engine.start(&items, &copy_options(SymlinkPolicy::CopyAsLink, true)));
            engine.wait();
            assert_eq!(
                engine.state(),
                EngineState::Completed,
                "failure details: {:?}",
                failure_details()
            );
            assert!(is_reparse_point(&destination));
            assert!(!is_directory_link(&destination));
            assert_eq!(
                read_link_target(&destination).expect("destination link target"),
                target
            );
            assert_eq!(engine.progress().completed_bytes, 0);
        }
        Err(error) if error == ERROR_PRIVILEGE_NOT_HELD.0 => {
            // This is exactly the condition CopyAsLink must explain instead of failing opaquely.
            let message = describe_link_copy_error(ERROR_PRIVILEGE_NOT_HELD.0);
            assert!(
                message.contains("SeCreateSymbolicLinkPrivilege"),
                "the error must name the missing privilege: {message}"
            );
            assert!(message.contains("administrator") || message.contains("Developer Mode"));
        }
        Err(other) => panic!("unexpected symbolic-link creation error: {other}"),
    }
}
