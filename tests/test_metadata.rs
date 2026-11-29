//! Integration test: Metadata attributes and timestamps
//! Port of `tests/test_metadata.cpp`.

mod common;
use common::{create_file_with_content, TestTempDir};

use supercopy::core::metadata::{
    clear_read_only, copy_attributes, copy_timestamps, get_attributes, get_timestamps,
    set_attributes, set_timestamps, FileTimestamps,
};
use windows::Win32::Foundation::FILETIME;
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY,
};

#[test]
fn metadata_file_attributes() {
    let temp_dir = TestTempDir::new("metadata_attrs");
    let test_file = temp_dir.join_str("attrs_test.txt");
    create_file_with_content(&test_file, b"Attributes test data");

    // Set and retrieve Read-Only and Hidden attributes
    let target_attrs = FILE_ATTRIBUTE_READONLY.0 | FILE_ATTRIBUTE_HIDDEN.0;
    assert!(set_attributes(&test_file, target_attrs));

    let retrieved = get_attributes(&test_file);
    assert_ne!(retrieved & FILE_ATTRIBUTE_READONLY.0, 0);
    assert_ne!(retrieved & FILE_ATTRIBUTE_HIDDEN.0, 0);

    // Clear Read-Only
    assert!(clear_read_only(&test_file));
    let cleared = get_attributes(&test_file);
    assert_eq!(cleared & FILE_ATTRIBUTE_READONLY.0, 0);
    assert_ne!(cleared & FILE_ATTRIBUTE_HIDDEN.0, 0);

    // Reset to normal
    set_attributes(&test_file, FILE_ATTRIBUTE_NORMAL.0);

    // Copy attributes between files
    let src_file = temp_dir.join_str("src_attrs.txt");
    let dst_file = temp_dir.join_str("dst_attrs.txt");
    create_file_with_content(&src_file, b"Source content");
    create_file_with_content(&dst_file, b"Destination content");

    set_attributes(&src_file, FILE_ATTRIBUTE_HIDDEN.0);
    assert!(copy_attributes(&src_file, &dst_file));

    let dst_attrs = get_attributes(&dst_file);
    assert_ne!(dst_attrs & FILE_ATTRIBUTE_HIDDEN.0, 0);

    set_attributes(&src_file, FILE_ATTRIBUTE_NORMAL.0);
    set_attributes(&dst_file, FILE_ATTRIBUTE_NORMAL.0);
}

#[test]
fn metadata_timestamps() {
    let temp_dir = TestTempDir::new("metadata_times");
    let src_file = temp_dir.join_str("src_time.txt");
    let dst_file = temp_dir.join_str("dst_time.txt");
    create_file_with_content(&src_file, b"Timestamp source");
    create_file_with_content(&dst_file, b"Timestamp dest");

    // Set custom timestamps on src
    let ct = FILETIME {
        dwLowDateTime: 1000000,
        dwHighDateTime: 2000000,
    };
    let at = FILETIME {
        dwLowDateTime: 3000000,
        dwHighDateTime: 4000000,
    };
    let wt = FILETIME {
        dwLowDateTime: 5000000,
        dwHighDateTime: 6000000,
    };
    let custom_times = FileTimestamps {
        creation: ct,
        last_access: at,
        last_write: wt,
    };

    assert!(set_timestamps(&src_file, &custom_times));

    let read_times = get_timestamps(&src_file).expect("should get timestamps");
    assert_eq!(read_times.creation.dwLowDateTime, ct.dwLowDateTime);
    assert_eq!(read_times.creation.dwHighDateTime, ct.dwHighDateTime);
    assert_eq!(read_times.last_write.dwLowDateTime, wt.dwLowDateTime);
    assert_eq!(read_times.last_write.dwHighDateTime, wt.dwHighDateTime);

    // Copy timestamps to destination
    assert!(copy_timestamps(&src_file, &dst_file));

    let dst_times = get_timestamps(&dst_file).expect("should get dest timestamps");
    assert_eq!(dst_times.creation.dwLowDateTime, ct.dwLowDateTime);
    assert_eq!(dst_times.creation.dwHighDateTime, ct.dwHighDateTime);
    assert_eq!(dst_times.last_write.dwLowDateTime, wt.dwLowDateTime);
    assert_eq!(dst_times.last_write.dwHighDateTime, wt.dwHighDateTime);
}
