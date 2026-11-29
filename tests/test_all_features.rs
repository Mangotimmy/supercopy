//! End-to-end integration tests for Features #2, #3, #6, #7, #8, #9, #10, #11, #12, #14, #15,
//! #18, #19, and #20.

use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use supercopy::core::archive::{
    compress_directory_to_zip, crc32, deflate_compress, deflate_decompress,
    extract_zip_to_directory, ZipCompression,
};
use supercopy::core::bandwidth_schedule::{
    BandwidthRule, BandwidthSchedule, DAYS_WEEKDAYS, DAY_FRI, DAY_MON, DAY_SAT,
};
use supercopy::core::dedupe::{dedupe_directories, DedupeOptions};
use supercopy::core::delta_copy::{apply_delta_copy, DEFAULT_DELTA_BLOCK_SIZE};
use supercopy::core::encryption::{decrypt_file, encrypt_file};
use supercopy::core::preflight::{
    auto_fix_filename, run_preflight_check, validate_filename, PreflightKind,
};
use supercopy::core::priority_queue::{JobPriority, PriorityJobQueue, QueuedJobStatus};
use supercopy::core::remote::cloud::{
    parse_cloud_url, sign_azure_request, sign_s3_request, AzureBlobConfig, CloudTarget, S3Config,
};
use supercopy::core::report::{ReportHistory, RunReport, RunReportEntry};
use supercopy::core::smart_filter::{FileCategory, GitIgnoreMatcher, SimpleRegex, SmartFilter};
use supercopy::core::types::TransferMode;
use supercopy::platform::device_profiles::{
    decode_device_arrival_drives, load_device_profiles, match_device_profiles,
    query_volume_identity, save_device_profiles, DeviceProfile, VolumeIdentity,
};
use supercopy::platform::folder_watch::{FolderWatcher, WatchEventKind};
use supercopy::platform::portable::{
    disable_portable_mode, enable_portable_mode, generate_sparse_appx_manifest, is_portable_dir,
    Win11ContextMenuConfig, EXPLORER_COMMAND_CLSID,
};
use supercopy::platform::vss::{extract_drive_root, is_locked_file_error, map_path_to_shadow};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test_tmp")
            .join(format!(
                "supercopy_allfeat_{tag}_{}_{nanos}",
                std::process::id()
            ));
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }
    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn feature_02_bandwidth_schedule_windows_overnight_and_persistence() {
    let tmp = TempDir::new("bw");
    let mut sched = BandwidthSchedule::new(0); // unlimited by default
    sched.add_rule(BandwidthRule::new(
        "Work hours",
        9,
        0,
        18,
        0,
        DAYS_WEEKDAYS,
        20_000_000,
    ));
    sched.add_rule(BandwidthRule::new(
        "Overnight cap",
        22,
        0,
        6,
        0,
        DAY_FRI,
        5_000_000,
    ));

    // Monday 10:30 -> 20 MB/s
    assert_eq!(sched.effective_limit_at(1, 10 * 60 + 30), 20_000_000);
    // Saturday 10:30 -> unlimited
    assert_eq!(sched.effective_limit_at(6, 10 * 60 + 30), 0);
    // Friday 23:00 -> 5 MB/s; Saturday 03:00 (wrap from Friday) -> 5 MB/s
    assert_eq!(sched.effective_limit_at(5, 23 * 60), 5_000_000);
    assert_eq!(sched.effective_limit_at(6, 3 * 60), 5_000_000);
    // Throttle delay math
    let delay = BandwidthSchedule::throttle_delay(1_000_000, Duration::from_millis(10), 10_000_000);
    assert!(delay >= Duration::from_millis(85) && delay <= Duration::from_millis(95));
    let _ = (DAY_MON, DAY_SAT);

    let file = tmp.path().join("bw.txt");
    sched.save(&file).expect("save");
    let loaded = BandwidthSchedule::load(&file).expect("load");
    assert_eq!(loaded, sched);
}

#[test]
fn feature_03_dedupe_to_hardlinks_reclaims_space_safely() {
    let tmp = TempDir::new("dedupe");
    let payload = b"SuperCopy duplicate content block 1234567890".repeat(200);
    let a = tmp.path().join("a.bin");
    let b = tmp.path().join("b.bin");
    let c = tmp.path().join("unique.bin");
    fs::write(&a, &payload).unwrap();
    fs::write(&b, &payload).unwrap();
    fs::write(&c, b"different content").unwrap();

    // Dry run first
    let dry = dedupe_directories(
        &[tmp.path().to_path_buf()],
        &DedupeOptions {
            dry_run: true,
            ..DedupeOptions::default()
        },
    );
    assert_eq!(dry.duplicate_groups.len(), 1);
    assert_eq!(dry.linked_files, 0);
    assert_eq!(dry.bytes_reclaimed, payload.len() as u64);

    // Apply hardlink deduplication
    let applied = dedupe_directories(
        &[tmp.path().to_path_buf()],
        &DedupeOptions {
            dry_run: false,
            ..DedupeOptions::default()
        },
    );
    assert_eq!(applied.linked_files, 1);
    assert!(applied.errors.is_empty(), "errors: {:?}", applied.errors);
    assert_eq!(fs::read(&a).unwrap(), payload);
    assert_eq!(fs::read(&b).unwrap(), payload);

    // Re-running should find 0 unlinked duplicates (already hardlinked)
    let second = dedupe_directories(
        &[tmp.path().to_path_buf()],
        &DedupeOptions {
            dry_run: true,
            ..DedupeOptions::default()
        },
    );
    assert!(second.duplicate_groups.is_empty());
}

#[test]
fn feature_06_cloud_s3_and_azure_url_and_signing() {
    assert_eq!(
        parse_cloud_url("s3://my-bucket/backups/2026/a.zip").unwrap(),
        CloudTarget::S3 {
            bucket: "my-bucket".to_string(),
            key: "backups/2026/a.zip".to_string(),
        }
    );
    assert_eq!(
        parse_cloud_url("azblob://myacct/mycontainer/dir/file.bin").unwrap(),
        CloudTarget::AzureBlob {
            account: "myacct".to_string(),
            container: "mycontainer".to_string(),
            blob: "dir/file.bin".to_string(),
        }
    );

    let s3 = S3Config {
        endpoint_host: "s3.us-east-1.amazonaws.com".to_string(),
        port: 443,
        use_https: true,
        region: "us-east-1".to_string(),
        bucket: "my-bucket".to_string(),
        access_key_id: "AKIAIOSFODNN7EXAMPLE".to_string(),
        secret_access_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".to_string(),
        path_style: true,
    };
    let s3_hdrs =
        sign_s3_request(&s3, "PUT", "/my-bucket/test.txt", "", b"hello", "20261119T120000Z")
            .expect("sign s3");
    let auth = &s3_hdrs
        .iter()
        .find(|(k, _)| k == "Authorization")
        .unwrap()
        .1;
    assert!(auth.starts_with("AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20261119/us-east-1/s3/aws4_request"));

    let az = AzureBlobConfig {
        account_name: "myacct".to_string(),
        container: "mycontainer".to_string(),
        account_key_b64: "MDEyMzQ1Njc4OTAxMjM0NTY3ODkwMTIzNDU2Nzg5MDE=".to_string(),
        sas_token: String::new(),
        custom_host: None,
        port: 443,
        use_https: true,
    };
    let az_hdrs = sign_azure_request(
        &az,
        "PUT",
        "dir/file.bin",
        128,
        "Thu, 19 Nov 2026 12:00:00 GMT",
        "2023-11-03",
    )
    .expect("sign azure");
    assert!(az_hdrs
        .iter()
        .any(|(k, v)| k == "Authorization" && v.starts_with("SharedKey myacct:")));
}

#[test]
fn feature_07_device_insert_profiles_matching_and_mask() {
    let tmp = TempDir::new("devprof");
    let drives = decode_device_arrival_drives((1 << 3) | (1 << 4)); // D:\ and E:\
    assert_eq!(drives, vec!["D:\\".to_string(), "E:\\".to_string()]);

    // Real Win32 query on C:\ should succeed on Windows.
    let c_vol = query_volume_identity("C:\\").expect("query C:\\");
    assert!(!c_vol.filesystem.is_empty());

    let sd = VolumeIdentity {
        root: "E:\\".to_string(),
        label: "CAMERA_SD".to_string(),
        serial_hex: "1A2B-3C4D".to_string(),
        filesystem: "exFAT".to_string(),
        removable: true,
    };
    let profiles = vec![DeviceProfile {
        name: "Sony A7".to_string(),
        volume_label: "camera_sd".to_string(),
        serial_hex: "1a2b-3c4d".to_string(),
        job_name: "ImportRAW".to_string(),
        auto_run: true,
        enabled: true,
    }];
    assert_eq!(match_device_profiles(&profiles, &sd).len(), 1);

    let path = tmp.path().join("profiles.tsv");
    save_device_profiles(&path, &profiles).unwrap();
    assert_eq!(load_device_profiles(&path).unwrap(), profiles);
}

#[test]
fn feature_08_folder_watcher_detects_live_changes() {
    let tmp = TempDir::new("watch");
    let events = Arc::new(Mutex::new(Vec::new()));
    let events_cb = Arc::clone(&events);

    let mut watcher = FolderWatcher::start(tmp.path(), true, 40, move |batch| {
        if let Ok(mut guard) = events_cb.lock() {
            guard.extend(batch);
        }
    })
    .expect("start watcher");

    std::thread::sleep(Duration::from_millis(60));
    fs::write(tmp.path().join("watched_hello.txt"), b"live sync").unwrap();

    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while std::time::Instant::now() < deadline {
        if let Ok(guard) = events.lock() {
            if guard.iter().any(|e| e.relative_path.contains("watched_hello.txt")) {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    watcher.stop();

    let captured = events.lock().unwrap();
    assert!(
        captured.iter().any(|e| {
            e.relative_path.contains("watched_hello.txt")
                && matches!(e.kind, WatchEventKind::Created | WatchEventKind::Modified)
        }),
        "expected watched_hello.txt event, got {:?}",
        *captured
    );
}

#[test]
fn feature_09_vss_path_mapping_and_locked_error_detection() {
    assert!(is_locked_file_error(32)); // ERROR_SHARING_VIOLATION
    assert!(is_locked_file_error(33)); // ERROR_LOCK_VIOLATION
    assert!(!is_locked_file_error(5)); // ERROR_ACCESS_DENIED

    assert_eq!(
        extract_drive_root(std::path::Path::new(r"\\?\d:\data\db.sqlite")).as_deref(),
        Some("D:\\")
    );
    let mapped = map_path_to_shadow(
        std::path::Path::new(r"C:\Users\demo\outlook.pst"),
        r"\\?\GLOBALROOT\Device\HarddiskVolumeShadowCopy4",
    )
    .expect("map shadow path");
    assert_eq!(
        mapped.to_string_lossy(),
        r"\\?\GLOBALROOT\Device\HarddiskVolumeShadowCopy4\Users\demo\outlook.pst"
    );
}

#[test]
fn feature_10_zip_on_the_fly_deflate_roundtrip() {
    let tmp = TempDir::new("zip");
    let src = tmp.path().join("src");
    fs::create_dir_all(src.join("nested")).unwrap();
    let repetitive = b"SuperCopy fast copy engine deflate test data! ".repeat(250);
    fs::write(src.join("hello.txt"), &repetitive).unwrap();
    fs::write(src.join("nested\\tiny.bin"), &[1u8, 2, 3, 4, 5]).unwrap();

    // Direct deflate roundtrip + compression check
    let deflated = deflate_compress(&repetitive);
    assert!(deflated.len() < repetitive.len() / 5);
    assert_eq!(deflate_decompress(&deflated).unwrap(), repetitive);
    assert_eq!(crc32(b"123456789"), 0xCBF4_3926);

    let zip_path = tmp.path().join("out.zip");
    let summary = compress_directory_to_zip(&src, &zip_path, ZipCompression::Deflate).unwrap();
    assert_eq!(summary.files_archived, 2);
    assert!(summary.compressed_bytes < summary.uncompressed_bytes);

    let extracted = tmp.path().join("extracted");
    let entries = extract_zip_to_directory(&zip_path, &extracted).unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(fs::read(extracted.join("hello.txt")).unwrap(), repetitive);
    assert_eq!(
        fs::read(extracted.join("nested\\tiny.bin")).unwrap(),
        vec![1u8, 2, 3, 4, 5]
    );
}

#[test]
fn feature_11_destination_encryption_aes_gcm_roundtrip_and_tamper_detect() {
    let tmp = TempDir::new("enc");
    let plain_path = tmp.path().join("secret.dat");
    let enc_path = tmp.path().join("secret.dat.scenc");
    let dec_path = tmp.path().join("secret_dec.dat");

    let payload: Vec<u8> = (0..150_000).map(|i| (i % 251) as u8).collect(); // spans 3 chunks
    fs::write(&plain_path, &payload).unwrap();

    // Use 1_000 iterations in tests for speed while exercising full PBKDF2 + AES-256-GCM.
    let n = encrypt_file(&plain_path, &enc_path, "correct-horse-battery", 1_000).unwrap();
    assert_eq!(n, payload.len() as u64);
    assert_ne!(fs::read(&enc_path).unwrap(), payload);

    let dec_n = decrypt_file(&enc_path, &dec_path, "correct-horse-battery").unwrap();
    assert_eq!(dec_n, payload.len() as u64);
    assert_eq!(fs::read(&dec_path).unwrap(), payload);

    // Wrong passphrase must fail authentication and clean up partial output.
    let bad_out = tmp.path().join("bad_out.dat");
    assert!(decrypt_file(&enc_path, &bad_out, "wrong-password").is_err());
    assert!(!bad_out.exists());

    // Tampering a ciphertext byte must also fail authentication.
    let mut tampered = fs::read(&enc_path).unwrap();
    let idx = tampered.len() - 25;
    tampered[idx] ^= 0xFF;
    fs::write(&enc_path, &tampered).unwrap();
    assert!(decrypt_file(&enc_path, &bad_out, "correct-horse-battery").is_err());
}

#[test]
fn feature_12_priority_queue_reorder_and_per_job_pause() {
    let mut q = PriorityJobQueue::new();
    let low_id = q.enqueue("Low", vec!["a".into()], "dst", TransferMode::DiffSizeDate, JobPriority::Low);
    let norm1 = q.enqueue("N1", vec!["b".into()], "dst", TransferMode::DiffSizeDate, JobPriority::Normal);
    let high_id = q.enqueue("High", vec!["c".into()], "dst", TransferMode::DiffSizeDate, JobPriority::High);
    let norm2 = q.enqueue("N2", vec!["d".into()], "dst", TransferMode::DiffSizeDate, JobPriority::Normal);

    // Pause High job -> Normal job should run first
    assert!(q.pause_job(high_id));
    assert!(q.reorder(3, 1)); // drag N2 ahead of N1
    let first = q.take_next_runnable().unwrap();
    assert_eq!(first.id, norm2);

    // Resume High job -> High runs next ahead of N1 and Low
    assert!(q.resume_job(high_id));
    let second = q.take_next_runnable().unwrap();
    assert_eq!(second.id, high_id);

    assert!(q.finish_job(first.id, true));
    assert!(q.cancel_job(low_id));
    assert_eq!(q.jobs().iter().find(|j| j.id == low_id).unwrap().status, QueuedJobStatus::Cancelled);
    assert_eq!(q.jobs().iter().find(|j| j.id == norm1).unwrap().status, QueuedJobStatus::Pending);
}

#[test]
fn feature_14_run_reports_html_csv_and_searchable_history() {
    let tmp = TempDir::new("report");
    let report = RunReport {
        run_id: "run-2026-01".to_string(),
        timestamp_utc: "2026-11-19T12:00:00Z".to_string(),
        mode: "Sync".to_string(),
        total_files: 2,
        completed_files: 1,
        failed_files: 1,
        skipped_files: 0,
        total_bytes: 4096,
        elapsed_ms: 250,
        entries: vec![
            RunReportEntry {
                source: r"C:\src\a,b.txt".to_string(),
                destination: r"D:\dst\a,b.txt".to_string(),
                bytes: 4096,
                status: "OK".to_string(),
                sha256: Some("deadbeef".to_string()),
                error: None,
            },
            RunReportEntry {
                source: r"C:\src\<bad>.txt".to_string(),
                destination: r"D:\dst\<bad>.txt".to_string(),
                bytes: 0,
                status: "Failed".to_string(),
                sha256: None,
                error: Some("Access denied".to_string()),
            },
        ],
    };

    let html_p = tmp.path().join("report.html");
    let csv_p = tmp.path().join("report.csv");
    let hist_p = tmp.path().join("history.tsv");
    report.export_html(&html_p).unwrap();
    report.export_csv(&csv_p).unwrap();
    ReportHistory::append(&hist_p, &report, "Daily NAS sync").unwrap();

    let html = fs::read_to_string(&html_p).unwrap();
    assert!(html.contains("&lt;bad&gt;.txt")); // HTML-escaped
    let csv = fs::read_to_string(&csv_p).unwrap();
    assert!(csv.contains("\"C:\\src\\a,b.txt\"")); // CSV-quoted comma

    let loaded = ReportHistory::load(&hist_p).unwrap();
    assert_eq!(ReportHistory::search(&loaded, "nas", true).len(), 1);
    assert_eq!(ReportHistory::search(&loaded, "missing", false).len(), 0);
}

#[test]
fn feature_15_smart_filters_regex_gitignore_category_content() {
    let tmp = TempDir::new("sfilter");
    let re = SimpleRegex::compile(r"^report_\d+\.(csv|json)$", true).unwrap();
    assert!(re.is_match("REPORT_2026.CSV"));
    assert!(!re.is_match("notes.txt"));

    let gi = GitIgnoreMatcher::parse("# comment\n*.log\n!important.log\nbuild/\n**/temp/*.tmp\n");
    assert!(gi.is_ignored("app.log", false));
    assert!(!gi.is_ignored("important.log", false));
    assert!(gi.is_ignored("build", true));
    assert!(!gi.is_ignored("build", false));
    assert!(gi.is_ignored("a/b/temp/x.tmp", false));

    let code_file = tmp.path().join("main.rs");
    fs::write(&code_file, b"fn main() { /* MAGIC_TOKEN */ }").unwrap();
    let sf = SmartFilter {
        include_regex: Some(SimpleRegex::compile(r"\.rs$", true).unwrap()),
        exclude_regex: None,
        gitignore: Some(gi),
        categories: vec![FileCategory::Code],
        content_contains: Some(b"MAGIC_TOKEN".to_vec()),
        content_scan_bytes: 4096,
    };
    assert!(sf.matches_file(&code_file, "src/main.rs", false));
}

#[test]
fn feature_18_delta_block_copy_reuses_shifted_unchanged_blocks() {
    let tmp = TempDir::new("delta");
    let src = tmp.path().join("src.bin");
    let dst = tmp.path().join("dst.bin");

    // 10 distinct 4 KiB blocks in destination.
    let mut old_data = Vec::new();
    for blk in 0..10u8 {
        for i in 0..DEFAULT_DELTA_BLOCK_SIZE {
            old_data.push(blk.wrapping_mul(31).wrapping_add((i & 0xFF) as u8));
        }
    }
    fs::write(&dst, &old_data).unwrap();

    // Source inserts 123 bytes at the front (shifting every block!) and modifies 1 block.
    let mut new_data = vec![0xAAu8; 123];
    new_data.extend_from_slice(&old_data);
    new_data[123 + 3 * DEFAULT_DELTA_BLOCK_SIZE + 10] ^= 0xFF;
    fs::write(&src, &new_data).unwrap();

    let stats = apply_delta_copy(&src, &dst, DEFAULT_DELTA_BLOCK_SIZE).unwrap();
    assert_eq!(fs::read(&dst).unwrap(), new_data);
    assert_eq!(stats.blocks_reused, 9);
    assert!(stats.savings_ratio() > 0.85, "savings={}", stats.savings_ratio());
}

#[test]
fn feature_19_preflight_health_check_and_autofix() {
    let tmp = TempDir::new("preflight");
    let src = tmp.path().join("src");
    let dst = tmp.path().join("dst");
    fs::create_dir_all(&src).unwrap();
    fs::create_dir_all(&dst).unwrap();
    fs::write(src.join("good.txt"), b"ok").unwrap();

    assert!(validate_filename("CON.txt").contains(&PreflightKind::ReservedDeviceName));
    assert!(validate_filename("bad:name?.txt").contains(&PreflightKind::IllegalCharacters));
    assert!(validate_filename("trail. ").contains(&PreflightKind::TrailingDotOrSpace));
    assert_eq!(auto_fix_filename("CON.txt"), "_CON.txt");
    assert_eq!(auto_fix_filename("bad:name?.txt"), "bad_name_.txt");
    assert_eq!(auto_fix_filename("trail. "), "trail");

    let rep = run_preflight_check(&[src], &dst);
    assert!(!rep.has_blockers(), "unexpected blockers: {}", rep.format_summary());
    assert_eq!(rep.scanned_files, 1);
    assert!(rep.available_dest_bytes > 0);
}

#[test]
fn feature_20_portable_mode_and_win11_modern_context_menu() {
    let tmp = TempDir::new("portable");
    assert!(!is_portable_dir(tmp.path()));
    let data_dir = enable_portable_mode(tmp.path()).unwrap();
    assert!(is_portable_dir(tmp.path()));
    assert!(data_dir.exists());
    disable_portable_mode(tmp.path()).unwrap();
    assert!(!is_portable_dir(tmp.path()));

    let xml = generate_sparse_appx_manifest(&Win11ContextMenuConfig::default());
    assert!(xml.contains("desktop4:FileExplorerContextMenus"));
    assert!(xml.contains(EXPLORER_COMMAND_CLSID.trim_matches(['{', '}'])));
    assert!(xml.contains("SuperCopy.exe"));
}
