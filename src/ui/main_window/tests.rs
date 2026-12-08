use super::*;

#[test]
fn hidden_files_filtered_by_default_and_toggled_cleanly() {
    let mut window = MainWindow::new();
    window.browser_panes[0].all_entries = vec![
        crate::core::browser::BrowserEntry {
            name: "docs".to_owned(),
            path: r"C:\docs".to_owned(),
            is_dir: true,
            size: 0,
            modified: String::new(),
            modified_ts: 0,
            is_hidden: false,
        },
        crate::core::browser::BrowserEntry {
            name: "$Recycle.Bin".to_owned(),
            path: r"C:\$Recycle.Bin".to_owned(),
            is_dir: true,
            size: 0,
            modified: String::new(),
            modified_ts: 0,
            is_hidden: true,
        },
        crate::core::browser::BrowserEntry {
            name: ".Encrypted".to_owned(),
            path: "/.Encrypted".to_owned(),
            is_dir: true,
            size: 0,
            modified: String::new(),
            modified_ts: 0,
            is_hidden: true,
        },
    ];
    window.apply_pane_filter_and_sort(0);
    assert_eq!(window.browser_panes[0].entries.len(), 1);
    assert_eq!(window.browser_panes[0].entries[0].name, "docs");

    window.toggle_show_hidden_files();
    assert!(window.show_hidden_files);
    assert_eq!(window.browser_panes[0].entries.len(), 3);

    window.toggle_show_hidden_files();
    assert!(!window.show_hidden_files);
    assert_eq!(window.browser_panes[0].entries.len(), 1);
}

#[test]
fn dual_pane_focus_model_dims_inactive_pane() {
    let mut window = MainWindow::new();
    window.browser_dual_pane = true;
    window.browser_active_pane = 0;
    let left = window.build_browser_pane_model(0);
    let right = window.build_browser_pane_model(1);
    assert!(left.is_active);
    assert!(!right.is_active);

    window.browser_active_pane = 1;
    let left2 = window.build_browser_pane_model(0);
    let right2 = window.build_browser_pane_model(1);
    assert!(!left2.is_active);
    assert!(right2.is_active);
}

#[test]
fn scan_worker_publishes_window_target_before_starting() {
    let mut worker = ScanWorker::start_with_target(
        ScanRequest {
            entries: Vec::new(),
            normalized_destination: String::new(),
            kind: JobKind::Copy,
            transfer_mode: TransferMode::DiffSizeDate,
            filter: FileFilter::default(),
            symlink_policy: SymlinkPolicy::Skip,
            large_fetch: false,
        },
        1,
    )
    .unwrap();

    worker.thread.take().unwrap().join().unwrap();

    assert_eq!(worker.shared.post_target.load(Ordering::Acquire), 1);
    assert!(worker.take_outcome().is_some());
}

fn test_pending_scan(entry_count: usize) -> PendingScan {
    PendingScan {
        normalized_destination: r"C:\Temp\dest".to_owned(),
        dest_is_remote: false,
        is_delete_mode: false,
        is_verify_mode: false,
        entry_count,
    }
}

fn prepare_scanning_window(window: &mut MainWindow, entry_count: usize, auto_close: bool) {
    window.scanning = true;
    window.running = true;
    window.engine_state = EngineState::Scanning;
    window.result_text = crate::ui::i18n::t("ui.state.listing").to_owned();
    window.pending_scan = Some(test_pending_scan(entry_count));
    window.cli_no_confirm_ops = auto_close;
    window.cli_auto_close = auto_close;
}

#[test]
fn empty_and_filtered_scan_outcomes_leave_listing_and_cooperate_with_no_confirm_auto_close() {
    let listing_label = crate::ui::i18n::t("ui.state.listing");

    // 1. Direct empty outcome with --no-confirm --auto-close leaves Listing and requests close.
    let mut window = MainWindow::new();
    prepare_scanning_window(&mut window, 1, true);
    let mut worker =
        ScanWorker::start_with_fn(0, |_cancel, _report| ScanOutcome::default()).unwrap();
    let _ = worker.thread.take().unwrap().join();
    window.scan_worker = Some(worker);

    window.on_scan_finished();
    assert!(!window.scanning);
    assert!(!window.running);
    assert_eq!(window.engine_state, EngineState::Idle);
    assert!(!window.result_text.contains(&listing_label));
    assert!(window.exit_requested);
    assert!(!window.cli_auto_close);

    // 2. Small file filtered out by min_size_bytes (0 items after filter) also leaves Listing
    //    and triggers auto-close without hanging.
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let scratch = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("integration-tmp")
        .join(format!(
            "supercopy_empty_scan_test_{}_{}",
            std::process::id(),
            stamp
        ));
    let _ = std::fs::remove_dir_all(&scratch);
    let src_dir = scratch.join("src");
    let dst_dir = scratch.join("dst");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(&dst_dir).unwrap();
    std::fs::write(src_dir.join("tiny.bin"), vec![1u8; 64]).unwrap();

    let request = ScanRequest {
        entries: vec![ScanEntry {
            path: src_dir.to_string_lossy().into_owned(),
            is_directory: true,
            size: 0,
        }],
        normalized_destination: dst_dir.to_string_lossy().into_owned(),
        kind: JobKind::Copy,
        transfer_mode: TransferMode::DiffSizeDate,
        filter: FileFilter {
            min_size_bytes: 10_240,
            ..FileFilter::default()
        },
        symlink_policy: SymlinkPolicy::Skip,
        large_fetch: false,
    };

    let mut filtered_window = MainWindow::new();
    prepare_scanning_window(&mut filtered_window, 1, true);
    let mut filtered_worker = ScanWorker::start(request).unwrap();
    let _ = filtered_worker.thread.take().unwrap().join();
    assert!(filtered_worker.has_outcome());
    filtered_window.scan_worker = Some(filtered_worker);

    filtered_window.on_scan_finished();
    assert!(!filtered_window.scanning);
    assert!(!filtered_window.running);
    assert_eq!(filtered_window.engine_state, EngineState::Idle);
    assert!(!filtered_window.result_text.contains(&listing_label));
    assert!(filtered_window.exit_requested);

    let _ = std::fs::remove_dir_all(&scratch);

    // 3. Empty outcome WITH issues leaves Listing but keeps the window open so issues stay visible.
    let mut issue_window = MainWindow::new();
    prepare_scanning_window(&mut issue_window, 1, true);
    let mut issue_worker = ScanWorker::start_with_fn(0, |_cancel, _report| ScanOutcome {
        issues: vec!["Access denied on subfolder".to_owned()],
        ..ScanOutcome::default()
    })
    .unwrap();
    let _ = issue_worker.thread.take().unwrap().join();
    issue_window.scan_worker = Some(issue_worker);

    issue_window.on_scan_finished();
    assert!(!issue_window.scanning);
    assert!(!issue_window.running);
    assert_eq!(issue_window.engine_state, EngineState::Idle);
    assert!(!issue_window.result_text.contains(&listing_label));
    assert!(!issue_window.exit_requested);
}

#[test]
fn scan_completion_fallback_recovers_and_consumes_outcome_once_when_post_fails() {
    // 1. Target HWND = 1 fails PostMessageW after bounded retries, yet outcome remains in shared
    //    state and on_scan_progress recovers and consumes it once.
    let mut worker = ScanWorker::start_with_target(
        ScanRequest {
            entries: Vec::new(),
            normalized_destination: String::new(),
            kind: JobKind::Copy,
            transfer_mode: TransferMode::DiffSizeDate,
            filter: FileFilter::default(),
            symlink_policy: SymlinkPolicy::Skip,
            large_fetch: false,
        },
        1,
    )
    .unwrap();
    worker.thread.take().unwrap().join().unwrap();
    assert!(worker.has_outcome());

    let mut window = MainWindow::new();
    prepare_scanning_window(&mut window, 0, true);
    window.scan_worker = Some(worker);

    window.on_scan_progress(0);
    assert!(!window.scanning);
    assert!(!window.running);
    assert!(window.scan_worker.is_none());
    assert!(window.exit_requested);

    // Idempotency: late MSG_SCAN_FINISHED and timer ticks must not re-consume or panic.
    window.cli_auto_close = false;
    window.exit_requested = false;
    window.on_scan_finished();
    window.on_motion_timer();
    window.on_snapshot_retry_timer();
    assert!(!window.scanning);
    assert!(!window.exit_requested);

    // 2. Recovery via motion timer when MSG_SCAN_FINISHED was dropped.
    let mut motion_window = MainWindow::new();
    prepare_scanning_window(&mut motion_window, 1, true);
    let mut motion_worker =
        ScanWorker::start_with_fn(1, |_cancel, _report| ScanOutcome::default()).unwrap();
    let _ = motion_worker.thread.take().unwrap().join();
    motion_window.scan_worker = Some(motion_worker);

    motion_window.on_motion_timer();
    assert!(!motion_window.scanning);
    assert!(motion_window.scan_worker.is_none());
    assert!(motion_window.exit_requested);

    // 3. Recovery via snapshot retry timer (e.g. reduced_motion enabled).
    let mut retry_window = MainWindow::new();
    retry_window.reduced_motion = true;
    prepare_scanning_window(&mut retry_window, 1, true);
    let mut retry_worker =
        ScanWorker::start_with_fn(1, |_cancel, _report| ScanOutcome::default()).unwrap();
    let _ = retry_worker.thread.take().unwrap().join();
    retry_window.scan_worker = Some(retry_worker);

    retry_window.on_snapshot_retry_timer();
    assert!(!retry_window.scanning);
    assert!(retry_window.scan_worker.is_none());
    assert!(retry_window.exit_requested);
}

#[test]
fn scan_worker_panic_drop_guard_records_error_outcome_without_hanging() {
    let mut worker = ScanWorker::start_with_fn(0, |_cancel, _report| -> ScanOutcome {
        panic!("simulated scan worker panic");
    })
    .unwrap();

    // Thread panics without catch_unwind here to prove ScanFinishGuard::drop runs on unwind.
    let join_result = worker.thread.take().unwrap().join();
    assert!(join_result.is_err());
    assert!(worker.has_outcome());

    let mut window = MainWindow::new();
    prepare_scanning_window(&mut window, 1, false);
    window.scan_worker = Some(worker);

    window.on_scan_finished();
    assert!(!window.scanning);
    assert!(!window.running);
    assert_eq!(window.engine_state, EngineState::Failed);
    assert!(window.last_failure_reason.contains("stopped unexpectedly"));
}

#[test]
fn lan_manual_ip_edit_hidden_on_connected_peer_page_and_modals() {
    // Visible only on LAN discovery page with no overlays active.
    assert!(lan_manual_ip_edit_visible(
        false,
        false,
        false,
        false,
        TAB_LAN_TRANSFER,
        false,
        false
    ));
    // Must be hidden when connected peer drop view ("已連線至 外網朋友") is open.
    assert!(!lan_manual_ip_edit_visible(
        false,
        false,
        false,
        false,
        TAB_LAN_TRANSFER,
        true,
        true
    ));
    // Must be hidden when any Fluent modal, composer, startup layer, onboarding, or other tab is active.
    assert!(!lan_manual_ip_edit_visible(
        false,
        false,
        true,
        false,
        TAB_LAN_TRANSFER,
        false,
        false
    ));
    assert!(!lan_manual_ip_edit_visible(
        false,
        true,
        false,
        false,
        TAB_LAN_TRANSFER,
        false,
        false
    ));
    assert!(!lan_manual_ip_edit_visible(
        true,
        false,
        false,
        false,
        TAB_LAN_TRANSFER,
        false,
        false
    ));
    assert!(!lan_manual_ip_edit_visible(
        false,
        false,
        false,
        true,
        TAB_LAN_TRANSFER,
        false,
        false
    ));
    assert!(!lan_manual_ip_edit_visible(
        false,
        false,
        false,
        false,
        TAB_HISTORY,
        false,
        false
    ));
}

#[test]
fn cli_settings_and_settings_page_flags_parse_correctly() {
    let opts = CommandLineOptions::parse_args(["--tab", "settings", "--settings-page", "5"]);
    assert_eq!(opts.initial_tab, Some(TAB_SETTINGS));
    assert_eq!(opts.initial_settings_page, Some(5));

    let opts2 = CommandLineOptions::parse_args(["--settings"]);
    assert_eq!(opts2.initial_tab, Some(TAB_SETTINGS));
    assert_eq!(opts2.initial_settings_page, None);
}

#[test]
fn p2p_received_summary_merges_lan_and_wan_completions_without_duplicates() {
    let dir = std::path::PathBuf::from(r"C:\recv");
    let mut pending = None;
    // LAN completion.
    merge_pending_received(
        &mut pending,
        dir.clone(),
        vec![dir.join("a.bin"), dir.join("b.bin")],
        true,
    );
    // A WAN batch finishes before the window is shown: paths join, duplicates are ignored
    // case-insensitively, and the merged summary is no longer "fully verified".
    merge_pending_received(
        &mut pending,
        dir.clone(),
        vec![dir.join("B.BIN"), dir.join("c.bin")],
        false,
    );
    let (pending_dir, items, verified) = pending.expect("one pending summary");
    assert_eq!(pending_dir, dir);
    assert_eq!(items.len(), 3, "duplicate path merged twice: {items:?}");
    assert!(!verified);
}

#[test]
fn stopped_p2p_session_drops_a_queued_received_summary() {
    let mut ws = LanWorkspaceState::new();
    ws.pending_received_dialog = Some((
        std::path::PathBuf::from(r"C:\recv"),
        vec![std::path::PathBuf::from(r"C:\recv\a.bin")],
        true,
    ));
    ws.reset_stopped("stopped".to_string());
    assert!(
        ws.pending_received_dialog.is_none(),
        "a cancelled session must not pop a stale received-files summary"
    );
}

#[test]
fn peer_disconnected_event_renders_a_translated_status() {
    let text = share_event_text(
        &crate::net_transfer::share_code::ShareCodeEvent::SenderPeerDisconnected,
    );
    assert!(!text.is_empty());
    assert_ne!(
        text, "share.status.peer_disconnected",
        "the disconnect status must be translated, not a raw i18n key"
    );
}
