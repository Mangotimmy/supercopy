//! Integration tests for FileFilter and wildcard pattern engine.

use supercopy::core::filter::{wildcard_match, FileFilter};
use supercopy::core::types::{ItemState, JobItem, JobKind};
use supercopy::platform::settings::Settings;

#[test]
fn test_wildcard_matching_comprehensive() {
    assert!(wildcard_match("*.txt", "sample.txt"));
    assert!(wildcard_match("*.TXT", "sample.txt"));
    assert!(wildcard_match("*.txt", "SAMPLE.TXT"));
    assert!(!wildcard_match("*.txt", "sample.doc"));
    assert!(wildcard_match("photo_???.jpg", "photo_001.jpg"));
    assert!(!wildcard_match("photo_???.jpg", "photo_01.jpg"));
    assert!(wildcard_match("*", "anything"));
    assert!(wildcard_match("~$*", "~$Report.docx"));
    assert!(!wildcard_match("~$*", "Report.docx"));
    assert!(wildcard_match(".git", ".git"));
    assert!(wildcard_match("node_modules", "node_modules"));
}

#[test]
fn test_filter_from_settings_and_should_include() {
    let mut settings = Settings::defaults();
    settings.filter_include_files = "*.jpg;*.png".to_owned();
    settings.filter_exclude_files = "*.tmp;~$*".to_owned();
    settings.filter_exclude_folders = ".git;target".to_owned();
    settings.filter_min_size_bytes = 100;
    settings.filter_max_size_bytes = 10_000;

    let filter = FileFilter::from_settings(&settings);

    // Matching image file
    let img = JobItem {
        id: 1,
        source: "C:\\Photos\\vacation.jpg".to_owned(),
        destination: "D:\\Backup\\vacation.jpg".to_owned(),
        size: 5000,
        kind: JobKind::Copy,
        state: ItemState::Queued,
        bytes_transferred: 0,
        error_code: 0,
        error_message: String::new(),
        is_directory: false,
            verified: false,
    };
    assert!(filter.should_include(&img));

    // Non-included extension
    let pdf = JobItem {
        id: 2,
        source: "C:\\Photos\\manual.pdf".to_owned(),
        destination: "D:\\Backup\\manual.pdf".to_owned(),
        size: 5000,
        kind: JobKind::Copy,
        state: ItemState::Queued,
        bytes_transferred: 0,
        error_code: 0,
        error_message: String::new(),
        is_directory: false,
            verified: false,
    };
    assert!(!filter.should_include(&pdf));

    // Excluded extension (.tmp)
    let tmp = JobItem {
        id: 3,
        source: "C:\\Photos\\vacation.tmp".to_owned(),
        destination: "D:\\Backup\\vacation.tmp".to_owned(),
        size: 5000,
        kind: JobKind::Copy,
        state: ItemState::Queued,
        bytes_transferred: 0,
        error_code: 0,
        error_message: String::new(),
        is_directory: false,
            verified: false,
    };
    assert!(!filter.should_include(&tmp));

    // Inside excluded folder (.git)
    let git_file = JobItem {
        id: 4,
        source: "C:\\Photos\\.git\\HEAD.jpg".to_owned(),
        destination: "D:\\Backup\\.git\\HEAD.jpg".to_owned(),
        size: 5000,
        kind: JobKind::Copy,
        state: ItemState::Queued,
        bytes_transferred: 0,
        error_code: 0,
        error_message: String::new(),
        is_directory: false,
            verified: false,
    };
    assert!(!filter.should_include(&git_file));

    // Below minimum size
    let tiny = JobItem {
        id: 5,
        source: "C:\\Photos\\tiny.png".to_owned(),
        destination: "D:\\Backup\\tiny.png".to_owned(),
        size: 50,
        kind: JobKind::Copy,
        state: ItemState::Queued,
        bytes_transferred: 0,
        error_code: 0,
        error_message: String::new(),
        is_directory: false,
            verified: false,
    };
    assert!(!filter.should_include(&tiny));
}

#[test]
fn test_date_parsing_and_conversion() {
    use supercopy::core::filter::{parse_date_to_unix, ymd_to_unix};
    assert_eq!(ymd_to_unix(1970, 1, 1), 0);
    let s2026 = ymd_to_unix(2026, 1, 1);
    assert!(s2026 > 1_700_000_000);
    assert_eq!(parse_date_to_unix("2026/01/01"), s2026);
    assert_eq!(parse_date_to_unix("2026-01-01"), s2026);
    assert_eq!(parse_date_to_unix(""), 0);
}
