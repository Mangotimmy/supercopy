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
