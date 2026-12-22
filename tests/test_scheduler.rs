//! Task Scheduler builders and unattended `/job=` behaviour.
//!
//! These tests never execute `schtasks.exe`: the argument builders and the CSV parser are pure, and
//! the job application path is driven through `MainWindow` without creating a window.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Once;

use supercopy::core::types::TransferMode;
use supercopy::platform::jobs::{
    append_job_log, build_create_task_args, build_delete_task_args, build_query_tasks_args,
    build_task_run_value, job_log_path, normalize_start_time, parse_task_list_csv,
    scheduled_task_name, validate_job_name, JobDefinition,
};
use supercopy::ui::main_window::MainWindow;

static UNIQUE_COUNTER: AtomicUsize = AtomicUsize::new(0);
static LOG_DIR_ONCE: Once = Once::new();

/// Every test in this binary shares one isolated job-log directory, so `apply_job_definition`
/// never writes into the real `%APPDATA%\SuperCopy`.
fn isolate_job_log_dir() -> PathBuf {
    LOG_DIR_ONCE.call_once(|| {
        let dir = PathBuf::from("target").join(format!(
            "test-scheduler-logs-{}-{}",
            std::process::id(),
            UNIQUE_COUNTER.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create the isolated job-log directory");
        std::env::set_var("SUPERCOPY_JOB_LOG_DIR", &dir);
    });
    PathBuf::from(
        std::env::var("SUPERCOPY_JOB_LOG_DIR").expect("job-log directory override"),
    )
}

fn scratch_dir(label: &str) -> PathBuf {
    let dir = PathBuf::from("target").join(format!(
        "test-scheduler-{}-{}-{}",
        label,
        std::process::id(),
        UNIQUE_COUNTER.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create the scratch folder");
    dir
}

fn write_file(path: &PathBuf, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create the file's parent");
    }
    std::fs::write(path, bytes).expect("write the file");
}

#[test]
fn task_names_are_stable_legal_and_unique_per_job_name() {
    assert_eq!(scheduled_task_name("DailyBackup"), "SuperCopy_DailyBackup");
    assert_eq!(scheduled_task_name("Daily Backup"), "SuperCopy_Daily_Backup");
    assert_eq!(scheduled_task_name("backup/2026:Q1"), "SuperCopy_backup_2026_Q1");
    // A name that sanitizes to nothing still gets a stable, distinct task name.
    let cjk = scheduled_task_name("同步 每日");
    assert!(cjk.starts_with("SuperCopy_Job_"), "{cjk}");
    assert_eq!(cjk, scheduled_task_name("同步 每日"));
    assert_ne!(cjk, scheduled_task_name("另一个"));
}

#[test]
fn create_arguments_are_quote_safe_and_ordered() {
    let args = build_create_task_args(
        r"C:\Program Files\SuperCopy\SuperCopy.exe",
        "Daily Backup",
        "2:05",
    )
    .expect("a valid task must build");
    assert_eq!(
        args,
        vec![
            "/Create".to_owned(),
            "/TN".to_owned(),
            "SuperCopy_Daily_Backup".to_owned(),
            "/TR".to_owned(),
            r#""C:\Program Files\SuperCopy\SuperCopy.exe" /job="Daily Backup""#.to_owned(),
            "/SC".to_owned(),
            "DAILY".to_owned(),
            "/ST".to_owned(),
            "02:05".to_owned(),
            "/F".to_owned(),
        ]
    );

    // Empty time -> documented 02:00 default; /TR keeps both quotes.
    let args = build_create_task_args(r"C:\Tools\SuperCopy.exe", "nightly", "").expect("default time");
    assert_eq!(args[8], "02:00");
    assert_eq!(args[4], r#""C:\Tools\SuperCopy.exe" /job="nightly""#);
    assert_eq!(
        build_task_run_value(r"C:\Tools\SuperCopy.exe", "nightly").unwrap(),
        r#""C:\Tools\SuperCopy.exe" /job="nightly""#
    );
}

#[test]
fn bad_times_names_and_paths_are_rejected_before_schtasks() {
    assert_eq!(normalize_start_time("").unwrap(), "02:00");
    assert_eq!(normalize_start_time(" 2:05 ").unwrap(), "02:05");
    for bad in ["25:00", "12:60", "2:5", "abc", "12", "-1:00"] {
        assert!(normalize_start_time(bad).is_err(), "{bad} must be rejected");
    }

    for bad_name in ["", "   ", "say \"hi\"", "line\nbreak"] {
        assert!(validate_job_name(bad_name).is_err(), "{bad_name:?}");
        assert!(build_create_task_args(r"C:\x.exe", bad_name, "02:00").is_err());
    }
    assert!(build_create_task_args("", "job", "02:00").is_err());
    assert!(build_create_task_args("C:\\bad\".exe", "job", "02:00").is_err());
}

#[test]
fn delete_and_query_arguments_are_pure() {
    assert_eq!(
        build_delete_task_args("Daily Backup").unwrap(),
        vec![
            "/Delete".to_owned(),
            "/TN".to_owned(),
            "SuperCopy_Daily_Backup".to_owned(),
            "/F".to_owned(),
        ]
    );
    assert_eq!(
        build_query_tasks_args(),
        vec!["/Query".to_owned(), "/FO".to_owned(), "CSV".to_owned(), "/NH".to_owned()]
    );
}

#[test]
fn the_task_list_parser_keeps_only_supercopy_tasks() {
    let csv = "\"SuperCopy_Daily_Backup\",\"6/12/2026 2:00:00\",\"Ready\"\r\n\
               \"SuperCopy_nightly\",\"6/12/2026 3:00:00\",\"Running\"\r\n\
               \"\\Microsoft\\Windows\\Defrag\\ScheduledDefrag\",\"N/A\",\"Ready\"\r\n\
               \"Other_tool\",\"N/A\",\"Ready\"\r\n\
               INFO: There are scheduled tasks in the folder.\r\n";
    assert_eq!(
        parse_task_list_csv(csv),
        vec!["SuperCopy_Daily_Backup".to_owned(), "SuperCopy_nightly".to_owned()]
    );
    assert!(parse_task_list_csv("").is_empty());
    // Escaped quotes and the prefix check still work.
    assert_eq!(
        parse_task_list_csv("\"SuperCopy_a\"\"b\",\"Ready\"\r\n"),
        vec!["SuperCopy_a\"b".to_owned()]
    );
}

#[test]
fn job_paths_round_trip_through_jobs_json_without_escape_mangling() {
    // Regression: the old chained replace turned `\\target` into a TAB ("t" escape).
    let jobs = vec![JobDefinition {
        name: "Round Trip".to_owned(),
        source: r"C:\backup\target\source;C:\other\night\dir".to_owned(),
        destination: r"D:\backup\dest\target".to_owned(),
        mode: "Diff (Newer)".to_owned(),
        include_filter: "*.txt;*.log".to_owned(),
        exclude_filter: "*.tmp".to_owned(),
        verify: false,
        preserve_acl: false,
        preserve_timestamps: true,
        schedule: "Daily 02:00".to_owned(),
        allow_sync_delete: false,
    }];
    let json = supercopy::platform::jobs::serialize_jobs(&jobs);
    let parsed = supercopy::platform::jobs::parse_jobs(&json);
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].source, jobs[0].source);
    assert_eq!(parsed[0].destination, jobs[0].destination);
    assert_eq!(parsed[0].include_filter, "*.txt;*.log");
    assert_eq!(parsed[0].mode, "Diff (Newer)");
    assert!(parsed[0].preserve_timestamps);
    assert!(!parsed[0].verify);
}

#[test]
fn job_logs_are_written_to_the_isolated_directory() {
    let dir = isolate_job_log_dir();
    append_job_log("Daily Backup", "run started: test").expect("append a job-log line");
    let path = job_log_path("Daily Backup");
    assert!(path.starts_with(&dir), "{}", path.display());
    let text = std::fs::read_to_string(&path).expect("read the job log");
    assert!(text.contains("run started: test"), "{text}");
    assert!(text.trim_start().starts_with('['), "each line is timestamped: {text}");
}

#[test]
fn a_job_is_applied_with_its_sources_mode_filters_verify_and_preserve_flags() {
    isolate_job_log_dir();
    let root = scratch_dir("apply");
    let source = root.join("source");
    write_file(&source.join("a.txt"), b"a");
    let destination = root.join("dest");
    std::fs::create_dir_all(&destination).unwrap();

    let job = JobDefinition {
        name: "Nightly Sync".to_owned(),
        source: source.to_string_lossy().into_owned(),
        destination: destination.to_string_lossy().into_owned(),
        mode: "Sync (Size/Date)".to_owned(),
        include_filter: "*.txt".to_owned(),
        exclude_filter: "*.tmp".to_owned(),
        verify: true,
        preserve_acl: true,
        preserve_timestamps: false,
        schedule: String::new(),
        allow_sync_delete: false,
    };
    let mut window = MainWindow::new();
    window.set_unattended_mode(true);
    window
        .apply_job_definition(&job)
        .expect("a complete job must apply");
    assert!(window.unattended_for_test());
    assert_eq!(window.entry_count_for_test(), 1, "the job's source becomes the entry list");
    assert_eq!(
        window.destination_for_test(),
        destination.to_string_lossy()
    );
    assert_eq!(window.transfer_mode_for_test(), TransferMode::SyncSizeDate);
    let (verify, preserve_acl, preserve_timestamps, include, exclude) =
        window.applied_job_options_for_test();
    assert!(verify);
    assert!(preserve_acl);
    assert!(!preserve_timestamps);
    assert_eq!(include, "*.txt");
    assert_eq!(exclude, "*.tmp");

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn an_unusable_job_is_rejected_with_an_honest_error() {
    isolate_job_log_dir();
    let mut window = MainWindow::new();

    let mut job = JobDefinition {
        name: "Broken".to_owned(),
        source: String::new(),
        destination: String::new(),
        mode: "Diff (Size/Date)".to_owned(),
        include_filter: String::new(),
        exclude_filter: String::new(),
        verify: false,
        preserve_acl: false,
        preserve_timestamps: true,
        schedule: String::new(),
        allow_sync_delete: false,
    };
    let error = window.apply_job_definition(&job).unwrap_err();
    assert!(error.contains("no source"), "{error}");

    let root = scratch_dir("reject");
    let source = root.join("source");
    write_file(&source.join("a.txt"), b"a");
    job.source = source.to_string_lossy().into_owned();
    let error = window.apply_job_definition(&job).unwrap_err();
    assert!(error.contains("no destination"), "{error}");

    job.destination = root.join("dest").to_string_lossy().into_owned();
    job.mode = "Not a mode".to_owned();
    let error = window.apply_job_definition(&job).unwrap_err();
    assert!(error.contains("unknown transfer mode"), "{error}");

    // A Delete job needs no destination.
    job.mode = "Delete all".to_owned();
    job.destination = String::new();
    window
        .apply_job_definition(&job)
        .expect("Delete jobs do not need a destination");

    let _ = std::fs::remove_dir_all(&root);
}
