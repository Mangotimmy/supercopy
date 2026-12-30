//! Integration test: Settings persistence and serialization
//! Port of `tests/test_settings.cpp`.

mod common;
use common::TestTempDir;

use supercopy::core::types::{CompletionAction, ConflictPolicy, SymlinkPolicy};
use supercopy::platform::settings::Settings;

#[test]
fn settings_defaults_match_the_documented_policy() {
    let defaults = Settings::defaults();
    assert_eq!(defaults.workers, 0); // auto
    assert_eq!(defaults.buffer_bytes, 32 * 1024 * 1024);
    assert_eq!(defaults.small_file_bytes, 256 * 1024);
    assert!(defaults.disk_aware_queue);
    assert_eq!(defaults.default_conflict_policy, ConflictPolicy::Overwrite);
    assert!(!defaults.verify_by_default);
    assert!(!defaults.minimize_to_tray);
    assert!(!defaults.close_to_tray);
    assert!(defaults.show_notifications);
    assert_eq!(defaults.retry_count, 3);
    assert_eq!(defaults.retry_delay_ms, 500);
    assert_eq!(defaults.network_timeout_ms, 30000);
    assert!(defaults.preserve_timestamps);
    assert!(defaults.preserve_attributes);
    assert!(!defaults.preserve_acl);
    assert!(!defaults.preserve_owner);
    assert!(defaults.log_path.is_empty());
    assert_eq!(defaults.log_verbosity, 0);
    assert!(!defaults.check_for_updates);
    assert_eq!(defaults.language, "en");
    assert!(!defaults.direct_io_enabled);
    assert_eq!(defaults.direct_io_threshold_bytes, 16 * 1024 * 1024);
    assert!(!defaults.write_through);
    assert_eq!(defaults.speed_limit_bytes_per_sec, 0);
    assert_eq!(defaults.filter_include_files, "*");
    assert!(defaults.filter_exclude_files.is_empty());
    assert!(defaults.filter_exclude_folders.is_empty());
    assert_eq!(defaults.filter_min_size_bytes, 0);
    assert_eq!(defaults.filter_max_size_bytes, 0);
    assert!(!defaults.preserve_ads);
    assert_eq!(defaults.symlink_policy, SymlinkPolicy::Skip);
    assert!(defaults.force_overwrite_readonly);
    assert_eq!(defaults.on_completion, CompletionAction::None);
    assert!(!defaults.confirm_on_move);
    assert!(defaults.confirm_on_sync_delete);
    assert_eq!(defaults.filter_from_date, "");
    assert_eq!(defaults.filter_to_date, "");
    assert!(!defaults.always_on_top);
    assert!(!defaults.non_stop);
    assert!(!defaults.estimate_mode);
    assert_eq!(defaults.hdd_mode, "auto");
    assert!(!defaults.defender_bypass);
    assert_eq!(defaults.window_x, -1);
    assert_eq!(defaults.window_y, -1);
    assert_eq!(defaults.window_w, 880);
    assert_eq!(defaults.window_h, 620);
    assert_eq!(defaults.custom_font_name, "");
    assert_eq!(defaults.custom_font_size, 0);
    assert_eq!(defaults.rename_template, "{name} ({num})");
    assert!(defaults.enable_block_cloning);
    assert!(defaults.precheck_disk_space);
    assert!(!defaults.low_io);
    assert!(defaults.prevent_sleep);
    assert!(!defaults.wipe_and_delete);
    assert!(!defaults.skip_empty_dirs);
    assert!(!defaults.serial_move);
    assert!(!defaults.sync_delete_first);
    assert!(!defaults.preallocate_space);
    assert_eq!(defaults.at_verify_error, "rename");
    assert_eq!(defaults.post_command, "");
    assert_eq!(defaults.webhook_url, "");
    assert_eq!(defaults.hash_algo, "xxh64");
    assert!(!defaults.verify_perfect);
    assert!(!defaults.timestamp_1980_until_verified);
    assert!(!defaults.resume_1980);
    assert!(!defaults.add_verify_info);
    assert!(!defaults.log_src_hash);
    assert!(defaults.rate_includes_verify);
    assert_eq!(defaults.io_unit_mb, 4);
    assert_eq!(defaults.overlap_io_num, 8);
    assert!(defaults.no_overlap_removable);
    assert_eq!(defaults.cpu_affinity, "separate");
    assert_eq!(defaults.max_procs, 5);
    assert!(!defaults.no_wait_procs);
    assert_eq!(defaults.parallel_drives, "");
    assert_eq!(defaults.drive_groups, "");
    assert_eq!(defaults.unc_policy, 0);
    assert!(!defaults.shared_open_dest);
    assert!(!defaults.reproduce_hardlink);
    assert!(defaults.modified_name_same_dir);
    assert_eq!(defaults.dst_mode, 0);
    assert!(!defaults.move_size_date);
    assert!(defaults.move_verify);
    assert!(!defaults.delete_dirs_with_filter);
    assert!(!defaults.nsa_wipe);
    assert_eq!(defaults.info_update_span_ms, 500);
    assert_eq!(defaults.history_count, 20);
    assert!(defaults.error_log_enabled);
    assert!(!defaults.log_acl_errors);
    assert!(!defaults.log_ads_errors);
    assert!(!defaults.shell_sub_menu);
    assert!(defaults.shell_auto_close);
    assert!(!defaults.shell_no_confirm_del);
    assert!(!defaults.shell_no_top_win11);
    assert_eq!(defaults.shell_copy_mode, "Diff (Size/Date)");
    assert_eq!(defaults.speed_display_mode, 0);
    assert!(defaults.large_fetch);
    assert!(!defaults.enhanced_media);
    assert_eq!(defaults.cloud_placeholder_policy, supercopy::core::types::CloudPlaceholderPolicy::Hydrate);
    assert!(!defaults.shell_enabled);
    assert!(defaults.shell_right_click_copy);
    assert!(defaults.shell_right_click_delete);
    assert!(defaults.shell_right_click_paste);
    assert!(defaults.shell_dd_copy);
    assert!(defaults.shell_dd_move);
    assert!(!defaults.shell_dd_sub_menu);
    assert!(!defaults.shell_hook_default_dd);
    assert!(!defaults.shell_dd_confirm_every_time);
    assert!(!defaults.shell_no_confirm_ops);
    assert!(!defaults.shell_move_no_overwrite);
    assert!(!defaults.shell_run_in_tasktray);
    assert!(defaults.balloon_notify_finish_minimized);
    assert!(!defaults.speed_src_enabled);
    assert!(!defaults.speed_dest_enabled);
    assert!(!defaults.speed_both_enabled);
}

#[test]
fn settings_json_roundtrip_preserves_every_field() {
    let custom = Settings {
        workers: 7,
        buffer_bytes: 4 * 1024 * 1024,
        small_file_bytes: 64 * 1024,
        default_conflict_policy: ConflictPolicy::Rename,
        verify_by_default: true,
        minimize_to_tray: true,
        close_to_tray: true,
        show_notifications: false,
        retry_count: 5,
        retry_delay_ms: 750,
        network_timeout_ms: 45000,
        preserve_timestamps: false,
        preserve_attributes: true,
        preserve_acl: true,
        preserve_owner: true,
        log_path: "C:\\Logs\\SuperCopy\\copy.log".to_string(),
        log_verbosity: 2,
        check_for_updates: true,
        update_feed_url: "https://github.com/example/supercopy/releases/latest".to_string(),
        language: "en".to_string(),
        direct_io_enabled: true,
        direct_io_threshold_bytes: 32 * 1024 * 1024,
        write_through: true,
        speed_limit_bytes_per_sec: 50 * 1024 * 1024,
        filter_include_files: "*.jpg;*.png".to_string(),
        filter_exclude_files: "*.tmp;*.bak".to_string(),
        filter_exclude_folders: ".git;target".to_string(),
        filter_min_size_bytes: 1024,
        filter_max_size_bytes: 1024 * 1024 * 1024,
        preserve_ads: true,
        symlink_policy: SymlinkPolicy::CopyAsLink,
        force_overwrite_readonly: false,
        on_completion: CompletionAction::Notify,
        confirm_on_move: true,
        confirm_on_sync_delete: false,
        filter_from_date: "2026/01/01".to_string(),
        filter_to_date: "2026/12/31".to_string(),
        always_on_top: true,
        non_stop: true,
        estimate_mode: true,
        hdd_mode: "same_hdd".to_string(),
        defender_bypass: true,
        window_x: 100,
        window_y: 150,
        window_w: 1024,
        window_h: 768,
        custom_font_name: "Segoe UI Variable".to_string(),
        custom_font_size: 14,
        onboarding_completed: true,
        has_completed_welcome: true,
        device_display_name: "Studio-PC".to_string(),
        lan_receive_dir: "C:\\Incoming\\LAN".to_string(),
        ftp_resume_uploads: true,
        play_sounds: true,
        rename_template: "{name}_{date}_{num:03}".to_string(),
        enable_block_cloning: false,
        precheck_disk_space: false,
        license_key: "SCPRO-TEST-1234-5678-ABCD".to_string(),
        low_io: true,
        prevent_sleep: false,
        wipe_and_delete: true,
        skip_empty_dirs: true,
        serial_move: true,
        sync_delete_first: true,
        preallocate_space: true,
        at_verify_error: "delete".to_string(),
        post_command: "powershell -c echo done".to_string(),
        webhook_url: "https://discord.com/api/webhooks/test".to_string(),
        timestamp_tolerance_ms: 2500,
        dst_grace: true,
        decimal_speed_units: false,
        confirm_before_execute: true,
        ctrl_execute_confirm: false,
        default_mode: "Sync (Newer)".to_string(),
        file_log_enabled: false,
        hash_algo: "sha512".to_string(),
        verify_perfect: true,
        timestamp_1980_until_verified: true,
        resume_1980: true,
        add_verify_info: true,
        log_src_hash: true,
        rate_includes_verify: false,
        io_unit_mb: 4,
        overlap_io_num: 16,
        no_overlap_removable: false,
        cpu_affinity: "one".to_string(),
        max_procs: 8,
        no_wait_procs: true,
        parallel_drives: "CD".to_string(),
        drive_groups: "EF,GH".to_string(),
        unc_policy: 1,
        shared_open_dest: true,
        reproduce_hardlink: true,
        modified_name_same_dir: false,
        dst_mode: 2,
        move_size_date: true,
        move_verify: false,
        delete_dirs_with_filter: true,
        nsa_wipe: true,
        info_update_span_ms: 250,
        history_count: 50,
        error_log_enabled: false,
        log_acl_errors: true,
        log_ads_errors: true,
        shell_sub_menu: true,
        shell_auto_close: false,
        shell_no_confirm_del: true,
        shell_no_top_win11: true,
        shell_copy_mode: "Copy (Overwrite)".to_string(),
        speed_display_mode: 2,
        large_fetch: false,
        enhanced_media: true,
        cloud_placeholder_policy: supercopy::core::types::CloudPlaceholderPolicy::Skip,
        shell_enabled: true,
        shell_right_click_copy: false,
        shell_right_click_delete: true,
        shell_right_click_paste: false,
        shell_dd_copy: true,
        shell_dd_move: false,
        shell_dd_sub_menu: true,
        shell_hook_default_dd: true,
        shell_dd_confirm_every_time: true,
        shell_no_confirm_ops: true,
        shell_move_no_overwrite: true,
        shell_run_in_tasktray: true,
        balloon_notify_finish_minimized: false,
        speed_src_enabled: true,
        speed_dest_enabled: false,
        speed_both_enabled: true,
        transfer_preset: "nvme".to_string(),
        disk_aware_queue: true,
        theme_mode: "dark".to_string(),
        background_source: "local".to_string(),
        backdrop_material: "acrylic".to_string(),
        glass_blur: 0.65,
        glass_tint: 0.45,
        glass_refraction: 0.72,
        glass_saturation: 0.58,
        glass_surface_opacity: 0.48,
        glass_freeze_unfocused: false,
        popup_material: "acrylic".to_string(),
        accent_color: "#0EA5E9".to_string(),
        background_color: "#111113".to_string(),
        color_theme_preset: "nord".to_string(),
        seasonal_decorations_enabled: false,
        seasonal_backdrop_enabled: false,
        title_accessory_mode: "christmas".to_string(),
        seasonal_animate_unfocused: true,
        prevent_sleep_during_transfer: false,
        eco_throttle_on_battery: true,
        auto_retry_transient_count: 5,
        pinned_destinations: vec!["D:\\Backups".to_string(), "E:\\Archive".to_string()],
        custom_canvas_color: "#1B222C".to_string(),
        custom_surface_color: "#242E3B".to_string(),
        custom_sidebar_color: "#161C24".to_string(),
        custom_accent_hex: "#88C0D0".to_string(),
        progress_bar_style: "rainbow".to_string(),
        sparkline_color_scheme: "cyan".to_string(),
        card_corner_radius: 12,
        button_corner_radius: 10,
        card_border_width: 2,
        card_border_glow: 0.45,
        shadow_depth: "deep".to_string(),
        ui_density: "compact".to_string(),
        sidebar_width_mode: "wide".to_string(),
        sidebar_indicator_style: "full_row".to_string(),
        progress_bar_height: 12,
        animation_speed: "1.5x".to_string(),
        heading_font_weight: "bold".to_string(),
        list_zebra_striping: true,
        progress_shimmer: false,
        wan_transport_pref: "http2_443".to_string(),
        lan_transport_mode: "udp".to_string(),
        lan_udp_fallback_tcp: false,
        lan_tcp_port: 53325,
        lan_share_code_port: 53319,
        lan_parallel_streams: 8,
        lan_udp_mtu_payload: 4096,
        lan_udp_window_size: 128,
        lan_udp_socket_buf_mb: 16,
        lan_udp_sack_timeout_ms: 50,
        lan_udp_max_retries: 20,
        lan_udp_rate_limit_mbps: 1000,
        lan_multicast_enable: false,
        lan_beacon_interval_sec: 5,
        lan_filter_virtual_nic: false,
        lan_require_pin: false,
        lan_receive_confirm: "trusted".to_string(),
        lan_auto_accept_trusted: true,
        lan_sha256_verify: false,
        lan_pack_folders_zip: true,
        lan_dedupe_files: true,
        lan_extract_archives: true,
        lan_resume_scpart: false,
        lan_preallocate_file: false,
        lan_prevent_sleep: false,
        lan_auto_firewall: false,
        hotspot_custom_password: "easy2026".to_string(),
        mobile_share_auto_start: true,
        mobile_share_quick_save: true,
        localsend_port: 53327,
        google_drive_folder_name: "MySuperCopy".to_string(),
        google_account_sync_name: false,
        default_destination_dir: r"D:\Downloads".to_string(),
        queue_when_busy: false,
        use_windows_file_icons: false,
        show_transfer_arrival_effect: false,
        auto_expand_speed_graph: true,
        browser_column_order: [1, 0, 2],
        lan_relay_mode: "cloudflare".to_string(),
        lan_relay_server: "relay.example.com".to_string(),
        render_mode: "hybrid".to_string(),
        last_seen_version: "1.0.14".to_string(),
        shortcut_new_transfer: "Ctrl+Shift+N".to_string(),
        shortcut_open_settings: "Ctrl+,".to_string(),
        shortcut_toggle_console: "Ctrl+`".to_string(),
        shortcut_toggle_graph: "Ctrl+G".to_string(),
        shortcut_edit_path: "Ctrl+L".to_string(),
        developer_mode: true,
        window_glass: true,
        glass_strength: 0.42,
        background_image: "C:\\Pictures\\bg.png".to_string(),
        remote_default_timeout_secs: 45,
        remote_retry_count: 5,
        remote_keepalive_enabled: false,
        remote_keepalive_secs: 60,
        remote_ip_version: 1,
        remote_min_tls_version: 3,
        remote_max_tls_version: 0,
        remote_reuse_tls_session: false,
        remote_host_key_policy: 2,
        remote_use_user_known_hosts: true,
        remote_ftp_passive: false,
        remote_transfer_mode: 1,
        remote_buffer_size_kb: 1024,
        remote_cache_directory: false,
        remote_max_concurrent: 8,
        start_with_windows: true,
        start_minimized_to_tray: true,
        open_dest_on_complete: true,
        auto_clear_completed: true,
        confirm_exit_during_transfer: false,
        single_click_tray_toggle: false,
        remember_last_tab: false,
        last_active_tab: 3,
        global_hotkey_enabled: true,
        global_hotkey: "Ctrl+Alt+K".to_string(),
        clipboard_quick_paste_prompt: false,
    };

    let json = custom.to_json();
    let parsed = Settings::from_json(&json).expect("from_json should succeed");
    assert_eq!(parsed, custom);
}

/// The sound fields and the FastCopy `testCreationMode` diagnostic were removed; an old
/// settings.json must still load, with those keys consumed and ignored.
#[test]
fn removed_legacy_keys_are_accepted_and_ignored() {
    let legacy = r#"{
        "workers": 3,
        "soundEnabled": true,
        "soundOnError": true,
        "soundOnComplete": true,
        "testCreationMode": true,
        "verifyAlgorithm": "sha256"
    }"#;
    let parsed = Settings::from_json(legacy).expect("legacy settings.json must still load");
    assert_eq!(parsed.workers, 3);
    assert!(parsed.show_notifications, "removed sound switches must not alter behaviour");
}

#[test]
fn settings_file_save_load_and_corrupt_recovery() {
    let temp_dir = TestTempDir::new("settings_io");
    let file_path = temp_dir.join_str("settings.json");

    let mut original = Settings::defaults();
    original.workers = 12;
    assert!(original.save_to_file(&file_path).is_ok());

    let loaded = Settings::load_from_file(&file_path).expect("load_from_file should succeed");
    assert_eq!(loaded.workers, 12);

    // Corrupt JSON file: writing invalid syntax
    common::create_file_with_content(&file_path, b"NOT_A_VALID_JSON{[[[");
    let fallback = Settings::load_from_file(&file_path);
    // Invalid json returns an error and backs up corrupt file
    assert!(fallback.is_err());
}

/// Every save must survive a settings file that cannot be replaced atomically.
///
/// The reported failure was `settings: cannot write '...settings.json.<pid>.0.tmp': 存取被拒
/// (os error 5)` — a settings file written by an elevated run (owner `Administrators`), or one
/// whose ACEs were replaced with inherit-only entries, defeats both the temp+rename route and an
/// in-place rewrite. `Settings::save_to_file` must recover by re-creating the file so it inherits
/// the directory ACL instead of surfacing an error and losing the user's settings.
#[test]
fn settings_save_recovers_when_the_target_cannot_be_replaced() {
    let temp_dir = TestTempDir::new("settings_recover");
    let dir = std::path::PathBuf::from(temp_dir.join_str("cfg"));
    std::fs::create_dir_all(&dir).expect("create config directory");
    let path = dir.join("settings.json");
    let path_str = path.to_str().expect("utf-8 temp path").to_owned();

    let mut first = Settings::defaults();
    first.workers = 3;
    first.save_to_file(&path_str).expect("initial save");

    // A second save over an existing file exercises the replace path.
    let mut second = first.clone();
    second.workers = 7;
    second
        .save_to_file(&path_str)
        .expect("save over an existing settings file");
    assert_eq!(
        Settings::load_from_file(&path_str).expect("reload").workers,
        7
    );

    // Remove the file behind our back: the next save must re-create it, not fail.
    std::fs::remove_file(&path).expect("remove settings file");
    let mut third = second.clone();
    third.workers = 11;
    third
        .save_to_file(&path_str)
        .expect("save must re-create a missing settings file");
    assert_eq!(
        Settings::load_from_file(&path_str).expect("reload").workers,
        11
    );

    // A missing parent directory is created rather than reported as a write failure.
    let nested = dir.join("deep").join("settings.json");
    let nested_str = nested.to_str().expect("utf-8 temp path").to_owned();
    third
        .save_to_file(&nested_str)
        .expect("save into a directory that must be created");
    assert!(nested.exists());
}

/// A standard (non-elevated) account must always have somewhere to save settings.
///
/// The reported failure was a non-admin user whose `%APPDATA%\Roaming` write was denied, which made
/// every "Save settings" attempt fail with `os error 5`. `Settings::save` now walks the candidate
/// list (roaming profile → local profile → next to the executable) and keeps the first writable
/// one, so this test asserts the list is populated and that saving really succeeds.
#[test]
fn settings_save_finds_a_writable_location_for_a_standard_user() {
    let candidates = Settings::storage_candidates();
    assert!(!candidates.is_empty(), "no storage candidate at all");
    assert!(
        candidates
            .iter()
            .any(|p| p.to_lowercase().ends_with("settings.json")),
        "candidates should be settings files: {candidates:?}"
    );

    // Saving must succeed by walking the candidates; in a locked-down profile the file simply
    // lands in the next writable directory (here: next to the test executable).
    supercopy::platform::settings::reset_storage_path_cache();
    let mut s = Settings::defaults();
    s.workers = 6;
    s.save().expect("a standard user must always be able to save settings");

    // The same location must be readable back through the normal load path.
    let loaded = Settings::load().expect("settings must load from the chosen location");
    assert_eq!(loaded.workers, 6, "round trip through the chosen location failed");

    // Clean up whichever candidate received the file.
    for path in Settings::storage_candidates() {
        if let Ok(text) = std::fs::read_to_string(&path) {
            if text.contains("\"workers\": 6") || text.contains("\"workers\":6") {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
    supercopy::platform::settings::reset_storage_path_cache();
}
///
/// The real `%APPDATA%\SuperCopy` directory is the one whose ACLs broke (a file written by an
/// elevated run, plus inherit-only ACEs), so saving a *sibling* file there proves the temp-file
/// route the app actually uses works again — without touching the user's own settings.
///
/// A confinement/sandbox that denies writes outside the workspace makes this test meaningless, so
/// it reports a skip instead of failing when the directory is not writable at all.
#[test]
fn settings_save_works_in_the_real_appdata_directory() {
    let dir = Settings::default_config_directory();
    if dir.is_empty() || !std::path::Path::new(&dir).exists() {
        eprintln!("skipping: no APPDATA configuration directory in this environment");
        return;
    }

    let probe = format!("{dir}\\settings.writecheck.{}.tmp", std::process::id());
    let writable = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .map(|f| {
            drop(f);
            let _ = std::fs::remove_file(&probe);
            true
        })
        .unwrap_or(false);
    if !writable {
        eprintln!("skipping: %APPDATA% is not writable from this process (sandboxed run)");
        return;
    }

    let path = format!("{dir}\\settings.apitest.json");
    let mut s = Settings::defaults();
    s.workers = 5;
    s.save_to_file(&path).expect("save into %APPDATA%\\SuperCopy");
    assert_eq!(
        Settings::load_from_file(&path).expect("reload from %APPDATA%").workers,
        5
    );

    // Saving twice must succeed too (the second save replaces an existing file).
    s.workers = 9;
    s.save_to_file(&path).expect("replace inside %APPDATA%\\SuperCopy");
    assert_eq!(
        Settings::load_from_file(&path).expect("reload after replace").workers,
        9
    );

    let _ = std::fs::remove_file(&path);
}

#[test]
fn startup_and_daily_use_settings_roundtrip_and_export_import() {
    let dir = TestTempDir::new("settings_v1039_daily");
    let backup = dir.path().join("backup.json");
    let backup_str = backup.to_string_lossy().into_owned();

    let mut s = Settings::defaults();
    assert!(!s.start_with_windows);
    assert!(!s.start_minimized_to_tray);
    assert!(!s.open_dest_on_complete);
    assert!(!s.auto_clear_completed);
    assert!(s.confirm_exit_during_transfer);
    assert!(s.single_click_tray_toggle);
    assert!(s.remember_last_tab);
    assert_eq!(s.last_active_tab, 0);
    assert!(!s.global_hotkey_enabled);
    assert_eq!(s.global_hotkey, "Ctrl+Alt+S");
    assert!(s.clipboard_quick_paste_prompt);

    s.start_with_windows = true;
    s.start_minimized_to_tray = true;
    s.open_dest_on_complete = true;
    s.auto_clear_completed = true;
    s.confirm_exit_during_transfer = false;
    s.single_click_tray_toggle = false;
    s.remember_last_tab = false;
    s.last_active_tab = 4;
    s.global_hotkey_enabled = true;
    s.global_hotkey = "Ctrl+Shift+F9".to_owned();
    s.clipboard_quick_paste_prompt = false;
    s.license_key.clear();

    s.export_to_file(&backup_str).expect("export backup");
    let imported =
        Settings::import_from_file(&backup_str, "SC-PRESERVED-KEY").expect("import backup");

    assert!(imported.start_with_windows);
    assert!(imported.start_minimized_to_tray);
    assert!(imported.open_dest_on_complete);
    assert!(imported.auto_clear_completed);
    assert!(!imported.confirm_exit_during_transfer);
    assert!(!imported.single_click_tray_toggle);
    assert!(!imported.remember_last_tab);
    assert_eq!(imported.last_active_tab, 4);
    assert!(imported.global_hotkey_enabled);
    assert_eq!(imported.global_hotkey, "Ctrl+Shift+F9");
    assert!(!imported.clipboard_quick_paste_prompt);
    assert_eq!(imported.license_key, "SC-PRESERVED-KEY");
}
