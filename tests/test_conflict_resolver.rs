//! Integration test: Conflict resolution and unique renaming
//! Port of `tests/test_conflict_resolver.cpp`.

mod common;
use common::{create_file_with_content, TestTempDir};

use supercopy::core::conflict::{generate_renamed_path, resolve_conflict};
use supercopy::core::path_utils::get_file_name;
use supercopy::core::types::{ConflictPolicy, ConflictResolution, ItemState, JobItem};

#[test]
fn conflict_resolver_unique_rename_numbering() {
    let temp_dir = TestTempDir::new("conflict_rename");
    let original = temp_dir.join_str("sample.txt");
    create_file_with_content(&original, b"");

    // First collision yields (1)
    let renamed1 = generate_renamed_path(&original);
    assert_eq!(get_file_name(&renamed1), "sample (1).txt");

    // Subsequent collisions increment properly
    let f1 = temp_dir.join_str("sample (1).txt");
    create_file_with_content(&f1, b"");

    let renamed2 = generate_renamed_path(&original);
    assert_eq!(get_file_name(&renamed2), "sample (2).txt");

    let f2 = temp_dir.join_str("sample (2).txt");
    create_file_with_content(&f2, b"");

    let renamed3 = generate_renamed_path(&original);
    assert_eq!(get_file_name(&renamed3), "sample (3).txt");

    // Collision on file already named (1)
    let renamed_from_f1 = generate_renamed_path(&f1);
    assert_eq!(get_file_name(&renamed_from_f1), "sample (3).txt");

    // File with no extension
    let no_ext = temp_dir.join_str("sample_noext");
    create_file_with_content(&no_ext, b"");
    let renamed_no_ext = generate_renamed_path(&no_ext);
    assert_eq!(get_file_name(&renamed_no_ext), "sample_noext (1)");
}

#[test]
fn conflict_resolver_policy_application() {
    let temp_dir = TestTempDir::new("conflict_policy");
    let existing = temp_dir.join_str("existing_policy.txt");
    create_file_with_content(&existing, b"");

    // Overwrite policy
    let mut item_overwrite = JobItem {
        destination: existing.clone(),
        ..JobItem::default()
    };
    let res = resolve_conflict(&mut item_overwrite, ConflictPolicy::Overwrite, None);
    assert_eq!(res, ConflictResolution::Overwrite);
    assert_eq!(item_overwrite.destination, existing);

    // Skip policy
    let mut item_skip = JobItem {
        destination: existing.clone(),
        ..JobItem::default()
    };
    let res_skip = resolve_conflict(&mut item_skip, ConflictPolicy::Skip, None);
    assert_eq!(res_skip, ConflictResolution::Skip);
    assert_eq!(item_skip.state, ItemState::Skipped);

    // Rename policy
    let mut item_rename = JobItem {
        destination: existing.clone(),
        ..JobItem::default()
    };
    let res_rename = resolve_conflict(&mut item_rename, ConflictPolicy::Rename, None);
    assert_eq!(res_rename, ConflictResolution::Rename);
    assert_ne!(item_rename.destination, existing);
    assert_eq!(
        get_file_name(&item_rename.destination),
        "existing_policy (1).txt"
    );

    // Ask policy with callback
    let mut item_ask = JobItem {
        destination: existing.clone(),
        ..JobItem::default()
    };
    let callback_called = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cc = std::sync::Arc::clone(&callback_called);
    let existing_capture = existing.clone();
    let cb: supercopy::core::types::ConflictCallback =
        std::sync::Arc::new(move |_it: &JobItem, dest: &str| -> ConflictResolution {
            cc.store(true, std::sync::atomic::Ordering::SeqCst);
            assert_eq!(dest, existing_capture);
            ConflictResolution::Rename
        });
    let res_ask = resolve_conflict(&mut item_ask, ConflictPolicy::Ask, Some(&cb));
    assert!(callback_called.load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(res_ask, ConflictResolution::Rename);
    assert_ne!(item_ask.destination, existing);
}

#[test]
fn conflict_resolver_custom_template_renaming() {
    use supercopy::core::conflict::resolve_conflict_ext;

    let temp_dir = TestTempDir::new("conflict_custom_template");
    let existing = temp_dir.join_str("report.pdf");
    create_file_with_content(&existing, b"");

    let mut item = JobItem {
        source: temp_dir.join_str("report.pdf"),
        destination: existing.clone(),
        size: 1024,
        ..JobItem::default()
    };

    let template = "{name}_copy_{num:02}";
    let res = resolve_conflict_ext(&mut item, ConflictPolicy::Rename, None, template);
    assert_eq!(res, ConflictResolution::Rename);
    let renamed_name = get_file_name(&item.destination);
    assert_eq!(renamed_name, "report_copy_01.pdf");

    // Collide again
    create_file_with_content(&item.destination, b"");
    let mut item2 = JobItem {
        source: temp_dir.join_str("report.pdf"),
        destination: existing.clone(),
        size: 1024,
        ..JobItem::default()
    };
    let res2 = resolve_conflict_ext(&mut item2, ConflictPolicy::Rename, None, template);
    assert_eq!(res2, ConflictResolution::Rename);
    assert_eq!(get_file_name(&item2.destination), "report_copy_02.pdf");
}
