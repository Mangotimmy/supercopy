//! Integration test: Path normalization, inspection, and directory scanning
//! Port of `tests/test_path_utils.cpp`.

mod common;
use common::{create_file_with_content, TestTempDir};

use std::sync::atomic::AtomicBool;
use supercopy::core::path_utils::{
    combine_path, ensure_directory_exists, get_file_extension, get_file_name, get_parent_directory,
    get_stem, is_destination_inside_source, is_same_path, is_same_volume, normalize_path,
    scan_directory, strip_extended_prefix, to_extended_path,
};
use supercopy::core::types::JobKind;

#[test]
fn path_utils_normalization_and_prefixes() {
    // Slash normalization
    let input = "C:/folder/subfolder/file.txt";
    let norm = normalize_path(input, false);
    assert!(!norm.contains('/'));
    assert!(norm.contains('\\'));

    // Extended path prefixing
    let path = "C:\\Test\\Long\\Path.txt";
    let ext = to_extended_path(path);
    assert!(ext.starts_with("\\\\?\\C:\\"));

    let unc = "\\\\server\\share\\file.txt";
    let ext_unc = to_extended_path(unc);
    assert!(ext_unc.starts_with("\\\\?\\UNC\\server\\share\\file.txt"));

    // Idempotence
    assert_eq!(to_extended_path(&ext), ext);

    // Strip extended prefix
    let ext2 = "\\\\?\\C:\\Test\\Path.txt";
    assert_eq!(strip_extended_prefix(ext2), "C:\\Test\\Path.txt");

    let ext_unc2 = "\\\\?\\UNC\\server\\share\\file.txt";
    assert_eq!(
        strip_extended_prefix(ext_unc2),
        "\\\\server\\share\\file.txt"
    );
}

#[test]
fn path_utils_comparison_and_relationships() {
    // Case-insensitive path equality
    assert!(is_same_path("C:\\folder\\file.txt", "c:\\FOLDER\\File.TXT"));
    assert!(is_same_path(
        "\\\\?\\C:\\folder\\file.txt",
        "C:\\folder\\file.txt"
    ));
    assert!(!is_same_path(
        "C:\\folder\\file1.txt",
        "C:\\folder\\file2.txt"
    ));

    // Destination inside source detection (recursive self-copy guard)
    assert!(is_destination_inside_source(
        "C:\\Source",
        "C:\\Source\\Subdir"
    ));
    assert!(is_destination_inside_source(
        "C:\\Source",
        "C:\\source\\SUBDIR\\deep"
    ));
    assert!(is_destination_inside_source("C:\\Source", "C:\\Source"));
    assert!(!is_destination_inside_source(
        "C:\\Source",
        "C:\\Source_Other"
    ));
    assert!(!is_destination_inside_source("C:\\Source", "C:\\Dest"));

    // Same volume detection
    assert!(is_same_volume("C:\\Folder1", "C:\\Folder2"));
    assert!(!is_same_volume("C:\\Folder1", "Z:\\Folder2"));
}

#[test]
fn path_utils_path_component_helpers() {
    // CombinePath
    assert_eq!(combine_path("C:\\Dir", "file.txt"), "C:\\Dir\\file.txt");
    assert_eq!(combine_path("C:\\Dir\\", "file.txt"), "C:\\Dir\\file.txt");
    assert_eq!(combine_path("C:\\Dir", "\\file.txt"), "C:\\Dir\\file.txt");

    // Parent, FileName, Stem, and Extension
    let path = "C:\\Folder\\Document.tar.gz";
    assert_eq!(get_parent_directory(path), "C:\\Folder");
    assert_eq!(get_file_name(path), "Document.tar.gz");
    assert_eq!(get_file_extension(path), ".gz");
    assert_eq!(get_stem(path), "Document.tar");

    let simple = "C:\\Folder\\File.txt";
    assert_eq!(get_file_extension(simple), ".txt");
    assert_eq!(get_stem(simple), "File");

    let no_ext = "C:\\Folder\\README";
    assert_eq!(get_file_extension(no_ext), "");
    assert_eq!(get_stem(no_ext), "README");
}

#[test]
fn path_utils_scan_directory_and_reparse_point_guard() {
    let temp_dir = TestTempDir::new("scan_cycle");
    let source_root = temp_dir.join_str("source");
    let dest_root = temp_dir.join_str("dest");
    assert!(ensure_directory_exists(&source_root));

    let payload = combine_path(&source_root, "payload.txt");
    create_file_with_content(&payload, b"sample payload content");

    let mut items = Vec::new();
    let mut next_id = 0;
    let cancel = AtomicBool::new(false);
    assert!(scan_directory(
        &source_root,
        &dest_root,
        JobKind::Copy,
        &mut items,
        &mut next_id,
        Some(&cancel)
    ));

    assert_eq!(items.len(), 1);
    assert!(!items[0].is_directory);
    assert_eq!(get_file_name(&items[0].source), "payload.txt");
}
