//! Persisted application settings — port of `src/core/Settings.h` (DESIGN.md section 12).
//!
//! The on-disk format is the same hand-written UTF-8 JSON as the C++ implementation:
//! `%APPDATA%\SuperCopy\settings.json`, one scalar field per key, ending with a newline. Unknown
//! keys are ignored on read (forward compatibility) and malformed input is rejected so the caller
//! can back the file up.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime};

use windows::core::PCWSTR;
use windows::Win32::Storage::FileSystem::{
    MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
};

use crate::core::types::{CompletionAction, ConflictPolicy, SymlinkPolicy};

/// Settings failures are reported as display-ready strings (mirrors the C++ `std::wstring* error`
/// out-parameter without exposing a custom error enum to the UI).
pub type SettingsResult<T> = Result<T, String>;

const MIN_BUFFER_BYTES: u64 = 256 * 1024;
const MAX_BUFFER_BYTES: u64 = 4096 * 1024 * 1024;
const MAX_SMALL_FILE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_SETTINGS_FILE_BYTES: u64 = 1024 * 1024;

/// Appended to settings write failures so the message is actionable rather than only a Win32 code.
///
/// `os error 5` (`ERROR_ACCESS_DENIED`) most often means the app was started from a restricted
/// context that cannot write outside its own folder, or the settings file is owned by an
/// administrator from an earlier elevated run.
const SAVE_HINT: &str = " (settings could not be written: run SuperCopy normally, not from a \
restricted/sandboxed shell, or delete %APPDATA%\\SuperCopy\\settings.json so it is re-created)";

/// Persisted application settings (port of `struct Settings`).
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    // ---- General ----
    /// Worker count; `0` = auto (hardware concurrency clamped 1..=32).
    pub workers: i32,
    /// Streaming chunk size in bytes.
    pub buffer_bytes: u64,
    /// Small-file fast-path threshold in bytes.
    pub small_file_bytes: u64,
    /// Default conflict policy for new transfers.
    pub default_conflict_policy: ConflictPolicy,
    /// Verify copied files by default.
    pub verify_by_default: bool,
    // NOTE: the legacy `verifyAlgorithm` field was removed. It was persisted but never read — the
    // engine and the Verify page both use `hash_algo`, so the "Verify algorithm" setting silently
    // did nothing. Old settings files that still contain the key are accepted and the key ignored.

    // ---- Behavior ----
    /// Minimize to the notification area instead of the taskbar.
    pub minimize_to_tray: bool,
    /// Closing the window hides it to the tray instead of exiting.
    pub close_to_tray: bool,
    /// Show visual notifications (never plays a sound).
    pub show_notifications: bool,

    // ---- Transfer ----
    /// Retry count for transient failures.
    pub retry_count: i32,
    /// Backoff between retries.
    pub retry_delay_ms: u32,
    /// Network timeout for SMB/cloud paths.
    pub network_timeout_ms: u32,

    // ---- Advanced ----
    /// Restore timestamps after a copy.
    pub preserve_timestamps: bool,
    /// Restore attributes after a copy.
    pub preserve_attributes: bool,
    /// Copy the ACL (needs elevation; best effort).
    pub preserve_acl: bool,
    /// Copy the owner (needs elevation; best effort).
    pub preserve_owner: bool,
    /// Log file path; empty selects `%APPDATA%\SuperCopy\supercopy.log`.
    pub log_path: String,
    /// Log verbosity (`0` = normal).
    pub log_verbosity: i32,

    // ---- Update ----
    /// Check for updates on startup.
    pub check_for_updates: bool,
    /// GitHub Releases feed URL.
    pub update_feed_url: String,

    // ---- Localization ----
    /// Selected interface language ("en", "zh-tw", "zh-hk", "zh-cn", "ja", "de").
    pub language: String,

    // ---- Performance & Low-Level I/O (Stage 3) ----
    /// Enable Direct I/O (FILE_FLAG_NO_BUFFERING) to bypass OS cache.
    pub direct_io_enabled: bool,
    /// Minimum file size in bytes to engage Direct I/O (default: 16 MiB).
    pub direct_io_threshold_bytes: u64,
    /// Flush immediately with FILE_FLAG_WRITE_THROUGH.
    pub write_through: bool,
    /// Speed limit in bytes per second (0 = unlimited).
    pub speed_limit_bytes_per_sec: u64,

    // ---- Filters (Stage 3) ----
    /// Semicolon-delimited wildcard include patterns (default: "*").
    pub filter_include_files: String,
    /// Semicolon-delimited wildcard exclude file patterns.
    pub filter_exclude_files: String,
    /// Semicolon-delimited wildcard exclude folder patterns.
    pub filter_exclude_folders: String,
    /// Minimum file size filter in bytes (0 = no limit).
    pub filter_min_size_bytes: u64,
    /// Maximum file size filter in bytes (0 = no limit).
    pub filter_max_size_bytes: u64,

    // ---- Filesystem & NTFS (Stage 3) ----
    /// Preserve NTFS Alternate Data Streams (ADS).
    pub preserve_ads: bool,
    /// Handling of symbolic links and junctions.
    pub symlink_policy: SymlinkPolicy,
    /// Force overwrite destination files even if read-only.
    pub force_overwrite_readonly: bool,

    // ---- Automation (Stage 3) ----
    /// Action upon transfer completion.
    pub on_completion: CompletionAction,
    /// Confirm before executing Move operations.
    pub confirm_on_move: bool,
    /// Confirm before executing Sync deletions.
    pub confirm_on_sync_delete: bool,

    // ---- Professional & FastCopy Parity (Stage 4) ----
    /// Filter: modified on or after date ("YYYY-MM-DD" or empty).
    pub filter_from_date: String,
    /// Filter: modified on or before date ("YYYY-MM-DD" or empty).
    pub filter_to_date: String,
    /// Keep window always on top of other windows.
    pub always_on_top: bool,
    /// Continue on read/write/sharing errors without stopping.
    pub non_stop: bool,
    /// Pre-flight fast estimation of total files and bytes before starting.
    pub estimate_mode: bool,
    /// HDD topology mode ("auto", "same_hdd", "diff_hdd").
    pub hdd_mode: String,
    /// Windows Defender real-time scanning exclusion during transfers.
    pub defender_bypass: bool,
    /// Saved window X coordinate (-1 = default).
    pub window_x: i32,
    /// Saved window Y coordinate (-1 = default).
    pub window_y: i32,
    /// Saved window width (default 880).
    pub window_w: i32,
    /// Saved window height (default 620).
    pub window_h: i32,
    /// Custom typography font family (empty = system Fluent font).
    pub custom_font_name: String,
    /// Custom typography font size in DIPs (0 = system default).
    pub custom_font_size: u32,
    /// Whether the first-start interactive coach-mark onboarding guide has been completed or dismissed.
    pub onboarding_completed: bool,
    /// First-run Welcome Wizard completed (language, device name, receive folder, receive mode).
    pub has_completed_welcome: bool,
    /// P2P display name (defaults to the computer name when empty).
    pub device_display_name: String,
    /// Default LAN receive folder (empty = `Downloads\SuperCopy LAN`).
    pub lan_receive_dir: String,
    /// Resume FTP uploads from the remote file size (SIZE + REST). Off by default because an
    /// unrelated existing remote file of a smaller size would otherwise be appended.
    pub ftp_resume_uploads: bool,
    /// Play subtle native Windows system sound on transfer completion or warning/error.
    pub play_sounds: bool,

    // ---- Stage 5: Advanced Parity & Modern Windows Innovations ----
    /// Custom collision & renaming format template (e.g. `"{name} ({num})"`).
    pub rename_template: String,
    /// ReFS and Dev Drive Copy-on-Write Block Cloning.
    pub enable_block_cloning: bool,
    /// Pre-flight free disk space verification and safety barrier.
    pub precheck_disk_space: bool,
    /// SuperCopy Pro registered license key.
    pub license_key: String,

    // ---- FastCopy Full Parity Fields ----
    /// FastCopy Low I/O: reduce thread priority to prioritize other apps.
    pub low_io: bool,
    /// Prevent OS standby/sleep during transfers (ES_SYSTEM_REQUIRED).
    pub prevent_sleep: bool,
    /// Wipe & Delete: overwrite file content with 0x00 before deletion.
    pub wipe_and_delete: bool,
    /// Skip creating empty directories if filtering is active.
    pub skip_empty_dirs: bool,
    /// Serial move: delete each source file immediately after successful copy.
    pub serial_move: bool,
    /// Sync delete first: prune destination orphans before copying.
    pub sync_delete_first: bool,
    /// Pre-allocate destination file space.
    pub preallocate_space: bool,
    /// Verification error action: "rename", "delete", "timestamp1980", "none".
    pub at_verify_error: String,
    /// External command line executed on job completion.
    pub post_command: String,
    /// WebHook URL for completion notifications (Slack/Discord/Teams).
    pub webhook_url: String,

    // ---- settings_page.md parity: Copy Options / Misc / Mode customize / Log ----
    /// Tolerance (milliseconds) added to the timestamp comparison (FastCopy "Tolerance").
    pub timestamp_tolerance_ms: u32,
    /// Treat files whose timestamps differ by exactly 60 minutes as equal (DST grace time).
    pub dst_grace: bool,
    /// Show speeds with decimal MB/s (10^6) instead of binary MiB/s (2^20).
    pub decimal_speed_units: bool,
    /// Ask for confirmation every time Execute (Copy/Move) is pressed.
    pub confirm_before_execute: bool,
    /// Holding Ctrl while pressing Execute forces the confirmation dialog.
    pub ctrl_execute_confirm: bool,
    /// Transfer mode selected at startup (`TransferMode::label()` text).
    pub default_mode: String,
    /// Append a per-transfer summary line to the file log.
    pub file_log_enabled: bool,

    // ---- FastCopy Full Settings Parity (settings_page.md) ----
    /// Verification hash algorithm: "xxh64", "md5", "sha1", "sha256", "sha512", "sha3-256", "sha3-512".
    pub hash_algo: String,
    /// Verification mode: false = Conventional (stream hash), true = Perfect (re-read both).
    pub verify_perfect: bool,
    /// Set destination timestamp to 1980 until verification succeeds.
    pub timestamp_1980_until_verified: bool,
    /// Resume verification directly if destination is dated 1980.
    pub resume_1980: bool,
    /// Write :sc_verify alternate data stream with completion hash info.
    pub add_verify_info: bool,
    /// Record source hash in log even when not verifying.
    pub log_src_hash: bool,
    /// Include verification speed in transfer rate calculation.
    pub rate_includes_verify: bool,
    /// Single I/O unit block size in MB (default 2).
    pub io_unit_mb: u32,
    /// Number of overlapped I/O requests (default 8).
    pub overlap_io_num: u32,
    /// Disable overlapped I/O for removable/SD media.
    pub no_overlap_removable: bool,
    /// CPU affinity: "none", "one", "separate".
    pub cpu_affinity: String,
    /// Maximum parallel running SuperCopy processes.
    pub max_procs: u32,
    /// Don't wait for other running SuperCopy processes.
    pub no_wait_procs: bool,
    /// Drive letters that always run in parallel (e.g. "CE").
    pub parallel_drives: String,
    /// Manual physical drive groups (e.g. "CD,EF").
    pub drive_groups: String,
    /// Network drive physical group policy: 0 = same share, 1 = same server, 2 = all UNC.
    pub unc_policy: u32,
    /// Open destination with FILE_SHARE_WRITE.
    pub shared_open_dest: bool,
    /// Re-create NTFS hard links instead of re-copying data.
    pub reproduce_hardlink: bool,
    /// Use modified name if destination directory is same as source parent.
    pub modified_name_same_dir: bool,
    /// DST mode: 0 = disallow, 1 = allow with FAT, 2 = always allow.
    pub dst_mode: u32,
    /// Move(Overwrite) behaves like Move(Size/Date).
    pub move_size_date: bool,
    /// Move one by one verifies before deleting source.
    pub move_verify: bool,
    /// Delete mode: try to remove empty directories even if filter is checked.
    pub delete_dirs_with_filter: bool,
    /// Wipe & Delete uses NSA 3-pass overwrite method.
    pub nsa_wipe: bool,
    /// Info update span in milliseconds (250, 500, 1000).
    pub info_update_span_ms: u32,
    /// Number of history items for source/dest paths.
    pub history_count: u32,
    /// Write errors to error log.
    pub error_log_enabled: bool,
    /// Write ACL errors to error log.
    pub log_acl_errors: bool,
    /// Write AltStream errors to error log.
    pub log_ads_errors: bool,
    /// Shell right click menu sub options.
    pub shell_sub_menu: bool,
    pub shell_auto_close: bool,
    pub shell_no_confirm_del: bool,
    pub shell_no_top_win11: bool,
    pub shell_copy_mode: String,
    /// Shows current speed in TransRate (0 = total, 1 = src, 2 = dest, 3 = src+dest).
    pub speed_display_mode: u32,
    /// Directory listing large fetch mode (FIND_FIRST_EX_LARGE_FETCH).
    pub large_fetch: bool,
    pub enhanced_media: bool,
    pub cloud_placeholder_policy: crate::core::types::CloudPlaceholderPolicy,

    // FastCopy Shell Extension Parity Options (Image 1)
    pub shell_enabled: bool,
    pub shell_right_click_copy: bool,
    pub shell_right_click_delete: bool,
    pub shell_right_click_paste: bool,
    pub shell_dd_copy: bool,
    pub shell_dd_move: bool,
    pub shell_dd_sub_menu: bool,
    pub shell_hook_default_dd: bool,
    pub shell_dd_confirm_every_time: bool,
    pub shell_no_confirm_ops: bool,
    pub shell_move_no_overwrite: bool,
    pub shell_run_in_tasktray: bool,

    // FastCopy Misc Settings Parity Options (Image 2)
    pub balloon_notify_finish_minimized: bool,
    pub speed_src_enabled: bool,
    pub speed_dest_enabled: bool,
    pub speed_both_enabled: bool,

    // ---- Phase 3: Pro Transfer Presets & Disk-Aware Queue ----
    /// Active performance preset key: "balanced", "nvme", "hdd", "nas", "custom".
    pub transfer_preset: String,
    /// Serialize jobs targeting the same physical drive/mount while parallelizing across drives.
    pub disk_aware_queue: bool,
    /// UI theme preference: "system", "dark", or "light".
    pub theme_mode: String,
    /// App-drawn glass transparency (translucent sidebar/top bar over the backdrop).
    pub window_glass: bool,
    /// Background source selector: "none", "supercopy_girl", "local", or "url".
    pub background_source: String,
    /// Optional background image path or URL shown behind the glass (empty = none).
    pub background_image: String,
    /// Liquid-glass intensity (0.0 = lightest, 1.0 = strongest); drives blur, tint and rim light.
    pub glass_strength: f32,
    /// Window backdrop material: "solid", "mica", "mica_alt", "acrylic", "liquid_glass".
    pub backdrop_material: String,
    /// HyperGlass fine-grained frosting / blur (0.0..=1.0, default 0.52).
    pub glass_blur: f32,
    /// HyperGlass tint opacity (0.0..=1.0, default 0.50).
    pub glass_tint: f32,
    /// HyperGlass edge refraction / rim specular intensity (0.0..=1.0, default 0.67).
    pub glass_refraction: f32,
    /// HyperGlass backdrop saturation (0.0..=1.0, default 0.62).
    pub glass_saturation: f32,
    /// HyperGlass surface coverage opacity (0.0..=1.0, default 0.50).
    pub glass_surface_opacity: f32,
    /// Freeze dynamic glass updates when the main window is unfocused.
    pub glass_freeze_unfocused: bool,
    /// Popup / context menu material: "auto", "acrylic", "solid".
    pub popup_material: String,
    /// Custom UI accent color: "system" or "#RRGGBB".
    pub accent_color: String,
    /// Optional custom solid background color: "default" or "#RRGGBB".
    pub background_color: String,
    // ---- v1.0.33: 20 Custom Style, Color & Theme Settings ----
    /// 1. Built-in color theme preset: "default", "nord", "dracula", "catppuccin", "tokyo_night",
    ///    "rose_pine", "forest", "ocean", "midnight_oled", "solarized", "auto_seasonal",
    ///    "cny", "easter", "sakura", "mid_autumn", "halloween", "christmas", "custom".
    pub color_theme_preset: String,
    /// Enable floating holiday decorations & corner ornaments when a holiday theme is active.
    pub seasonal_decorations_enabled: bool,
    /// Enable subtle Nano Banana holiday backdrop blending when a holiday theme is active.
    pub seasonal_backdrop_enabled: bool,
    /// Branded title bar hat/charm override: "auto" (match seasonal theme), "none", or any of
    /// "cny", "easter", "sakura", "mid_autumn", "halloween", "christmas" (mix-and-match on any theme).
    pub title_accessory_mode: String,
    /// Keep holiday particles animating at full rate while the window is unfocused (default false = low-FPS power save).
    pub seasonal_animate_unfocused: bool,
    /// Prevent Windows display/system sleep (`SetThreadExecutionState`) while a transfer is active.
    pub prevent_sleep_during_transfer: bool,
    /// Automatically apply gentle eco-throttling when the PC is running on battery power.
    pub eco_throttle_on_battery: bool,
    /// Automatic exponential-backoff retry attempts for transient network/sharing/I/O errors (0..=10).
    pub auto_retry_transient_count: u32,
    /// User-pinned favorite destination folders (max 6) shown in Sidebar and Composer for 1-click targeting.
    pub pinned_destinations: Vec<String>,
    /// 2. Optional custom canvas hex color (`#RRGGBB` or empty for preset default).
    pub custom_canvas_color: String,
    /// 3. Optional custom card surface hex color (`#RRGGBB` or empty).
    pub custom_surface_color: String,
    /// 4. Optional custom sidebar hex color (`#RRGGBB` or empty).
    pub custom_sidebar_color: String,
    /// 5. Optional custom accent hex color (`#RRGGBB` or empty).
    pub custom_accent_hex: String,
    /// 6. Progress bar fill style: "solid", "gradient", "rainbow".
    pub progress_bar_style: String,
    /// 7. Speed sparkline color scheme: "accent", "cyan", "emerald", "amber".
    pub sparkline_color_scheme: String,
    /// 8. Card corner radius in DIPs: 4, 8, 12, or 16.
    pub card_corner_radius: u32,
    /// 9. Button corner radius in DIPs: 4, 6, 10, or 16.
    pub button_corner_radius: u32,
    /// 10. Card border stroke width: 0 (none), 1 (1px), 2 (1.5px).
    pub card_border_width: u32,
    /// 11. Card border specular accent glow intensity (0.0..=1.0).
    pub card_border_glow: f32,
    /// 12. Modal/card shadow elevation depth: "none", "soft", "deep".
    pub shadow_depth: String,
    /// 13. UI layout density: "compact", "comfortable", "spacious".
    pub ui_density: String,
    /// 14. Sidebar width preset: "slim", "normal", "wide".
    pub sidebar_width_mode: String,
    /// 15. Active sidebar nav indicator style: "pill", "full_row", "underline".
    pub sidebar_indicator_style: String,
    /// 16. Progress bar height in DIPs: 4, 8, or 12.
    pub progress_bar_height: u32,
    /// 17. UI animation speed multiplier: "0.5x", "1.0x", "1.5x", "2.0x".
    pub animation_speed: String,
    /// 18. Heading font weight: "regular", "semibold", "bold".
    pub heading_font_weight: String,
    /// 19. Alternating row tint (zebra striping) in file/history lists.
    pub list_zebra_striping: bool,
    /// 20. Specular shimmer sweep animation on active progress bars.
    pub progress_shimmer: bool,
    /// WAN restricted-network transport preference: "auto", "bbr_direct", "http3_quic", "http2_443".
    pub wan_transport_pref: String,

    // ---- Phase 4: Native Win32 P2P LAN & RUDP 20 Detailed Settings ----
    /// 1. Default LAN/WAN transport protocol mode: "duplex" (Single Full-Duplex Stream), "auto", "udp", "tcp".
    pub lan_transport_mode: String,
    /// 2. Automatically fall back to multi-stream TCP if UDP RUDP handshake/packets are blocked.
    pub lan_udp_fallback_tcp: bool,
    /// 3. Base TCP/UDP listener port for P2P LAN transfers (default 53318).
    pub lan_tcp_port: u16,
    /// Fixed WAN share-code listener port (default 53319). Stable across sessions so a router
    /// port-forward made once keeps working; the app auto-opens it with UPnP/NAT-PMP/PCP.
    pub lan_share_code_port: u16,
    /// Optional custom WPA2 passphrase for Mobile Hotspot (8..=63 ASCII; empty = auto 8-char unambiguous password).
    pub hotspot_custom_password: String,
    /// Auto-start Android Quick Share + LocalSend v2 receiver on application launch (default false).
    pub mobile_share_auto_start: bool,
    /// Quick Save mode for incoming Quick Share / LocalSend transfers: auto-accept without confirmation dialog (default false).
    pub mobile_share_quick_save: bool,
    /// LocalSend v2 TCP/UDP port (default 53317).
    pub localsend_port: u16,
    /// Google Drive folder name used by Google Account Mode (`"SuperCopy"` by default).
    pub google_drive_folder_name: String,
    /// When signed into Google Account Mode, sync Google display name as default mobile share alias.
    pub google_account_sync_name: bool,
    /// 4. Number of parallel worker streams for P2P LAN transfers (1, 2, 4, 8, 16; default 4).
    pub lan_parallel_streams: u32,
    /// 5. RUDP single packet payload size in bytes (1200, 1400, 4096, 8192; default 1400).
    pub lan_udp_mtu_payload: u32,
    /// 6. RUDP sliding window size in packets (16, 32, 64, 128; default 64).
    pub lan_udp_window_size: u32,
    /// 7. Kernel UDP socket buffer size (`SO_RCVBUF`/`SO_SNDBUF`) in MiB (2, 4, 8, 16, 32; default 8).
    pub lan_udp_socket_buf_mb: u32,
    /// 8. RUDP selective ACK retransmission timeout in milliseconds (10, 25, 50, 100; default 25).
    pub lan_udp_sack_timeout_ms: u32,
    /// 9. RUDP maximum retransmission attempts per packet window before fallback/abort (5, 10, 20, 50; default 10).
    pub lan_udp_max_retries: u32,
    /// 10. Dedicated P2P LAN bandwidth limit in Mbps (0 = unlimited, 100, 500, 1000, 2500).
    pub lan_udp_rate_limit_mbps: u32,
    /// 11. Enable UDP multicast automatic peer discovery (`224.0.0.167`).
    pub lan_multicast_enable: bool,
    /// 12. Multicast discovery beacon broadcast interval in seconds (1, 2, 5, 10; default 2).
    pub lan_beacon_interval_sec: u32,
    /// 13. Strictly exclude virtual network adapters (WSL, Hyper-V, Docker, VPN) via `GetAdaptersAddresses`.
    pub lan_filter_virtual_nic: bool,
    /// 14. Require 4-digit pairing PIN verification on transfer manifest offer.
    pub lan_require_pin: bool,
    /// 15. Auto-accept incoming LAN transfers when PIN matches on the local subnet.
    pub lan_auto_accept_trusted: bool,
    /// 15b. Receive confirmation mode: `"ask"`, `"trusted"`, or `"auto"`.
    pub lan_receive_confirm: String,
    /// 16. Enforce end-to-end Win32 CNG SHA-256 hash verification on every transferred file.
    pub lan_sha256_verify: bool,
    pub lan_pack_folders_zip: bool,
    pub lan_dedupe_files: bool,
    pub lan_extract_archives: bool,
    /// 17. Use `.scpart` atomic staging files and byte-offset resume for interrupted LAN transfers.
    pub lan_resume_scpart: bool,
    /// 18. Pre-allocate destination disk space before receiving large LAN files.
    pub lan_preallocate_file: bool,
    /// 19. Prevent OS sleep/standby (`ES_SYSTEM_REQUIRED`) during active LAN transfers.
    pub lan_prevent_sleep: bool,
    /// 20. Automatically inspect Windows Firewall state at startup and offer one-click elevation rule.
    pub lan_auto_firewall: bool,
    /// Default destination folder (empty = Windows Downloads folder via `FOLDERID_Downloads`).
    pub default_destination_dir: String,
    /// Automatically enqueue new transfers into the waiting list when a transfer is already running.
    pub queue_when_busy: bool,
    /// Render native Windows Shell file icons (`SHGetFileInfoW`) instead of vector icons.
    pub use_windows_file_icons: bool,
    /// Show green arrival glow & file drop-in animation on target folder/PC.
    pub show_transfer_arrival_effect: bool,
    /// Expand the real-time transfer speed graph by default on the active transfer card.
    pub auto_expand_speed_graph: bool,
    /// File Explorer column order (`[0, 1, 2]` = Name, Size, Modified).
    pub browser_column_order: [u8; 3],
    /// WAN Share Code relay backend: `"bore"` (built-in) or `"cloudflare"` (`cloudflared`).
    pub lan_relay_mode: String,
    /// Custom Bore relay server host (default `"bore.pub"`).
    pub lan_relay_server: String,
    /// UI rendering & data compute backend: `"gpu"` (Full GPU), `"hybrid"` (GPU + CPU), or `"cpu"` (CPU Only).
    pub render_mode: String,
    /// Last app version the user saw the "What's New" dialog for (empty on fresh install).
    pub last_seen_version: String,
    /// Customizable keyboard shortcuts (e.g. `"Ctrl+N"`, `"Ctrl+,"`, `"Ctrl+`"`, `"Ctrl+G"`, `"Ctrl+L"`).
    pub shortcut_new_transfer: String,
    pub shortcut_open_settings: String,
    pub shortcut_toggle_console: String,
    pub shortcut_toggle_graph: String,
    pub shortcut_edit_path: String,
    /// Shows the live Developer Mode HUD (Graphics/Compute API, hot-swap count, DPI, frame time).
    pub developer_mode: bool,
    // ---- Global Remote Site Defaults (Settings Page 10: Remote Sites) ----
    /// Default remote server response timeout in seconds (5..=600, default 30).
    pub remote_default_timeout_secs: u32,
    /// Automatic retry attempts for transient remote transfer failures (0..=10, default 3).
    pub remote_retry_count: u32,
    /// Enable periodic NOOP keep-alive probes for new remote sites (default true).
    pub remote_keepalive_enabled: bool,
    /// Keep-alive probe interval in seconds (5..=300, default 30).
    pub remote_keepalive_secs: u32,
    /// Default IP protocol version: 0 = Auto, 1 = IPv4, 2 = IPv6.
    pub remote_ip_version: u8,
    /// Default minimum TLS version: 0 = TLS 1.0, 1 = TLS 1.1, 2 = TLS 1.2, 3 = TLS 1.3.
    pub remote_min_tls_version: u8,
    /// Default maximum TLS version: 0 = TLS 1.2, 1 = TLS 1.3.
    pub remote_max_tls_version: u8,
    /// Default TLS session reuse for FTPS data channels (default true).
    pub remote_reuse_tls_session: bool,
    /// Default SSH/SFTP host-key policy: 0 = Ask, 1 = Accept New, 2 = Strict.
    pub remote_host_key_policy: u8,
    /// Read `%USERPROFILE%\.ssh\known_hosts` by default for new SFTP sites.
    pub remote_use_user_known_hosts: bool,
    /// Default FTP passive mode (PASV) for new FTP/FTPS sites (default true).
    pub remote_ftp_passive: bool,
    /// Default remote transfer mode: 0 = Auto/Binary, 1 = ASCII.
    pub remote_transfer_mode: u8,
    /// Default remote I/O buffer size in KiB (64..=4096, default 256).
    pub remote_buffer_size_kb: u32,
    /// Cache browsed remote directory listings by default (default true).
    pub remote_cache_directory: bool,
    /// Maximum concurrent remote transfer connections (1..=16, default 4).
    pub remote_max_concurrent: u32,

    // ---- v1.0.39: Startup & Daily-Use Essentials ----
    /// Launch SuperCopy automatically on Windows user sign-in (`HKCU\...\Run\SuperCopy`).
    pub start_with_windows: bool,
    /// Start SuperCopy minimized in the Windows notification area (`--tray`).
    pub start_minimized_to_tray: bool,
    /// Automatically open the destination folder in Explorer after a successful local transfer.
    pub open_dest_on_complete: bool,
    /// Automatically clear completed items from the transfer queue after a successful run.
    pub auto_clear_completed: bool,
    /// Prompt before closing SuperCopy while a transfer is actively running (default true).
    pub confirm_exit_during_transfer: bool,
    /// Left-clicking the tray icon once toggles show/hide (false = double-click to show).
    pub single_click_tray_toggle: bool,
    /// Remember and reopen the last active workspace tab on launch (default true).
    pub remember_last_tab: bool,
    /// Persisted last active primary tab index (`0..=5`, excluding transient Settings tab).
    pub last_active_tab: u8,
    /// Register a system-wide Windows hotkey (`RegisterHotKey`) to summon/hide SuperCopy.
    pub global_hotkey_enabled: bool,
    /// Global summon hotkey chord (default `"Ctrl+Alt+S"`).
    pub global_hotkey: String,
    /// Show a one-click "Paste N copied files" pill on the Transfers empty state when clipboard has files.
    pub clipboard_quick_paste_prompt: bool,
}

/// Segmented performance preset profiles for `Settings > Transfer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferPreset {
    Balanced,
    NvmeTurbo,
    HddQuiet,
    NasNetwork,
    Custom,
}

impl TransferPreset {
    pub fn key(self) -> &'static str {
        match self {
            Self::Balanced => "balanced",
            Self::NvmeTurbo => "nvme",
            Self::HddQuiet => "hdd",
            Self::NasNetwork => "nas",
            Self::Custom => "custom",
        }
    }

    pub fn parse(text: &str) -> Self {
        match text.trim().to_ascii_lowercase().as_str() {
            "nvme" | "nvme_turbo" => Self::NvmeTurbo,
            "hdd" | "hdd_quiet" => Self::HddQuiet,
            "nas" | "nas_network" => Self::NasNetwork,
            "custom" => Self::Custom,
            _ => Self::Balanced,
        }
    }

    /// Applies the preset's hardware-tuned parameters onto `settings`.
    pub fn apply_to_settings(self, s: &mut Settings) {
        s.transfer_preset = self.key().to_owned();
        match self {
            Self::Balanced => {
                s.workers = 0;
                s.buffer_bytes = 32 * 1024 * 1024;
                s.small_file_bytes = 256 * 1024;
                s.io_unit_mb = 4;
                s.overlap_io_num = 8;
                s.retry_count = 3;
                s.network_timeout_ms = 30_000;
                s.hdd_mode = "auto".to_owned();
                s.direct_io_enabled = false;
                s.low_io = false;
            }
            Self::NvmeTurbo => {
                s.workers = 16;
                s.buffer_bytes = 128 * 1024 * 1024;
                s.small_file_bytes = 512 * 1024;
                s.io_unit_mb = 8;
                s.overlap_io_num = 16;
                s.retry_count = 3;
                s.network_timeout_ms = 30_000;
                s.hdd_mode = "diff_hdd".to_owned();
                s.direct_io_enabled = true;
                s.low_io = false;
            }
            Self::HddQuiet => {
                s.workers = 1;
                s.buffer_bytes = 32 * 1024 * 1024;
                s.small_file_bytes = 256 * 1024;
                s.io_unit_mb = 4;
                s.overlap_io_num = 2;
                s.retry_count = 3;
                s.network_timeout_ms = 30_000;
                s.hdd_mode = "same_hdd".to_owned();
                s.direct_io_enabled = false;
                s.low_io = true;
            }
            Self::NasNetwork => {
                s.workers = 4;
                s.buffer_bytes = 16 * 1024 * 1024;
                s.small_file_bytes = 512 * 1024;
                s.io_unit_mb = 4;
                s.overlap_io_num = 4;
                s.retry_count = 5;
                s.network_timeout_ms = 60_000;
                s.hdd_mode = "auto".to_owned();
                s.direct_io_enabled = false;
                s.low_io = false;
            }
            Self::Custom => {}
        }
    }

    /// Detects whether `s` matches one of the fixed presets or has been customized.
    pub fn detect(s: &Settings) -> Self {
        let mut probe = s.clone();
        for preset in [Self::Balanced, Self::NvmeTurbo, Self::HddQuiet, Self::NasNetwork] {
            preset.apply_to_settings(&mut probe);
            if s.workers == probe.workers
                && s.buffer_bytes == probe.buffer_bytes
                && s.small_file_bytes == probe.small_file_bytes
                && s.io_unit_mb == probe.io_unit_mb
                && s.overlap_io_num == probe.overlap_io_num
                && s.retry_count == probe.retry_count
                && s.network_timeout_ms == probe.network_timeout_ms
                && s.hdd_mode == probe.hdd_mode
                && s.direct_io_enabled == probe.direct_io_enabled
                && s.low_io == probe.low_io
            {
                return preset;
            }
        }
        Self::Custom
    }
}

impl Default for Settings {
    /// The documented defaults (same values as `Settings::Defaults()` in C++).
    fn default() -> Self {
        Self {
            workers: 0,
            buffer_bytes: 32 * 1024 * 1024,
            small_file_bytes: 256 * 1024,
            default_conflict_policy: ConflictPolicy::Overwrite,
            verify_by_default: false,
            minimize_to_tray: false,
            close_to_tray: false,
            show_notifications: true,
            retry_count: 3,
            retry_delay_ms: 500,
            network_timeout_ms: 30_000,
            preserve_timestamps: true,
            preserve_attributes: true,
            preserve_acl: false,
            preserve_owner: false,
            log_path: String::new(),
            log_verbosity: 0,
            check_for_updates: false,
            update_feed_url: String::new(),
            language: "en".to_owned(),
            direct_io_enabled: false,
            direct_io_threshold_bytes: 16 * 1024 * 1024,
            write_through: false,
            speed_limit_bytes_per_sec: 0,
            filter_include_files: "*".to_owned(),
            filter_exclude_files: String::new(),
            filter_exclude_folders: String::new(),
            filter_min_size_bytes: 0,
            filter_max_size_bytes: 0,
            preserve_ads: false,
            symlink_policy: SymlinkPolicy::Skip,
            force_overwrite_readonly: true,
            on_completion: CompletionAction::None,
            confirm_on_move: false,
            confirm_on_sync_delete: true,
            filter_from_date: String::new(),
            filter_to_date: String::new(),
            always_on_top: false,
            non_stop: false,
            estimate_mode: false,
            hdd_mode: "auto".to_owned(),
            defender_bypass: false,
            window_x: -1,
            window_y: -1,
            window_w: 880,
            window_h: 620,
            custom_font_name: String::new(),
            custom_font_size: 0,
            onboarding_completed: false,
            has_completed_welcome: false,
            device_display_name: String::new(),
            lan_receive_dir: String::new(),
            ftp_resume_uploads: false,
            play_sounds: true,
            rename_template: "{name} ({num})".to_owned(),
            enable_block_cloning: true,
            precheck_disk_space: true,
            license_key: String::new(),
            low_io: false,
            prevent_sleep: true,
            wipe_and_delete: false,
            skip_empty_dirs: false,
            serial_move: false,
            sync_delete_first: false,
            preallocate_space: false,
            at_verify_error: "rename".to_owned(),
            post_command: String::new(),
            webhook_url: String::new(),
            timestamp_tolerance_ms: 0,
            dst_grace: false,
            decimal_speed_units: true,
            confirm_before_execute: false,
            ctrl_execute_confirm: true,
            default_mode: "Diff (Size/Date)".to_owned(),
            file_log_enabled: true,
            hash_algo: "xxh64".to_owned(),
            verify_perfect: false,
            timestamp_1980_until_verified: false,
            resume_1980: false,
            add_verify_info: false,
            log_src_hash: false,
            rate_includes_verify: true,
            io_unit_mb: 4,
            overlap_io_num: 8,
            no_overlap_removable: true,
            cpu_affinity: "separate".to_owned(),
            max_procs: 5,
            no_wait_procs: false,
            parallel_drives: String::new(),
            drive_groups: String::new(),
            unc_policy: 0,
            shared_open_dest: false,
            reproduce_hardlink: false,
            modified_name_same_dir: true,
            dst_mode: 0,
            move_size_date: false,
            move_verify: true,
            delete_dirs_with_filter: false,
            nsa_wipe: false,
            info_update_span_ms: 500,
            history_count: 20,
            error_log_enabled: true,
            log_acl_errors: false,
            log_ads_errors: false,
            shell_sub_menu: false,
            shell_auto_close: true,
            shell_no_confirm_del: false,
            shell_no_top_win11: false,
            shell_copy_mode: "Diff (Size/Date)".to_owned(),
            speed_display_mode: 0,
            large_fetch: true,
            enhanced_media: false,
            cloud_placeholder_policy: Default::default(),
            shell_enabled: false,
            shell_right_click_copy: true,
            shell_right_click_delete: true,
            shell_right_click_paste: true,
            shell_dd_copy: true,
            shell_dd_move: true,
            shell_dd_sub_menu: false,
            shell_hook_default_dd: false,
            shell_dd_confirm_every_time: false,
            shell_no_confirm_ops: false,
            shell_move_no_overwrite: false,
            shell_run_in_tasktray: false,
            balloon_notify_finish_minimized: true,
            speed_src_enabled: false,
            speed_dest_enabled: false,
            speed_both_enabled: false,
            transfer_preset: "balanced".to_owned(),
            disk_aware_queue: true,
            theme_mode: "system".to_owned(),
            window_glass: false,
            background_source: "none".to_owned(),
            background_image: String::new(),
            glass_strength: 0.55,
            backdrop_material: "liquid_glass".to_owned(),
            glass_blur: 0.52,
            glass_tint: 0.50,
            glass_refraction: 0.67,
            glass_saturation: 0.62,
            glass_surface_opacity: 0.50,
            glass_freeze_unfocused: true,
            popup_material: "auto".to_owned(),
            accent_color: "system".to_owned(),
            background_color: "default".to_owned(),
            color_theme_preset: "default".to_owned(),
            seasonal_decorations_enabled: true,
            seasonal_backdrop_enabled: true,
            title_accessory_mode: "auto".to_owned(),
            seasonal_animate_unfocused: false,
            prevent_sleep_during_transfer: true,
            eco_throttle_on_battery: false,
            auto_retry_transient_count: 3,
            pinned_destinations: Vec::new(),
            custom_canvas_color: String::new(),
            custom_surface_color: String::new(),
            custom_sidebar_color: String::new(),
            custom_accent_hex: String::new(),
            progress_bar_style: "gradient".to_owned(),
            sparkline_color_scheme: "accent".to_owned(),
            card_corner_radius: 8,
            button_corner_radius: 6,
            card_border_width: 1,
            card_border_glow: 0.0,
            shadow_depth: "soft".to_owned(),
            ui_density: "comfortable".to_owned(),
            sidebar_width_mode: "normal".to_owned(),
            sidebar_indicator_style: "pill".to_owned(),
            progress_bar_height: 8,
            animation_speed: "1.0x".to_owned(),
            heading_font_weight: "semibold".to_owned(),
            list_zebra_striping: false,
            progress_shimmer: true,
            wan_transport_pref: "auto".to_owned(),
            lan_transport_mode: "duplex".to_owned(),
            lan_udp_fallback_tcp: true,
            lan_tcp_port: 53318,
            lan_share_code_port: 53319,
            hotspot_custom_password: String::new(),
            mobile_share_auto_start: false,
            mobile_share_quick_save: false,
            localsend_port: 53317,
            google_drive_folder_name: "SuperCopy".to_owned(),
            google_account_sync_name: true,
            lan_parallel_streams: 4,
            lan_udp_mtu_payload: 1400,
            lan_udp_window_size: 64,
            lan_udp_socket_buf_mb: 8,
            lan_udp_sack_timeout_ms: 25,
            lan_udp_max_retries: 10,
            lan_udp_rate_limit_mbps: 0,
            lan_multicast_enable: true,
            lan_beacon_interval_sec: 2,
            lan_filter_virtual_nic: true,
            lan_require_pin: true,
            lan_auto_accept_trusted: false,
            lan_receive_confirm: "ask".to_owned(),
            lan_sha256_verify: false,
            lan_pack_folders_zip: false,
            lan_dedupe_files: false,
            lan_extract_archives: false,
            lan_resume_scpart: true,
            lan_preallocate_file: true,
            lan_prevent_sleep: true,
            lan_auto_firewall: true,
            default_destination_dir: String::new(),
            queue_when_busy: true,
            use_windows_file_icons: true,
            show_transfer_arrival_effect: true,
            auto_expand_speed_graph: false,
            browser_column_order: [0, 1, 2],
            lan_relay_mode: "bore".to_owned(),
            lan_relay_server: "bore.pub".to_owned(),
            render_mode: "gpu".to_owned(),
            last_seen_version: String::new(),
            shortcut_new_transfer: "Ctrl+N".to_owned(),
            shortcut_open_settings: "Ctrl+,".to_owned(),
            shortcut_toggle_console: "Ctrl+`".to_owned(),
            shortcut_toggle_graph: "Ctrl+G".to_owned(),
            shortcut_edit_path: "Ctrl+L".to_owned(),
            developer_mode: false,
            remote_default_timeout_secs: 30,
            remote_retry_count: 3,
            remote_keepalive_enabled: true,
            remote_keepalive_secs: 30,
            remote_ip_version: 0,
            remote_min_tls_version: 2,
            remote_max_tls_version: 1,
            remote_reuse_tls_session: true,
            remote_host_key_policy: 0,
            remote_use_user_known_hosts: false,
            remote_ftp_passive: true,
            remote_transfer_mode: 0,
            remote_buffer_size_kb: 256,
            remote_cache_directory: true,
            remote_max_concurrent: 4,
            start_with_windows: false,
            start_minimized_to_tray: false,
            open_dest_on_complete: false,
            auto_clear_completed: false,
            confirm_exit_during_transfer: true,
            single_click_tray_toggle: true,
            remember_last_tab: true,
            last_active_tab: 0,
            global_hotkey_enabled: false,
            global_hotkey: crate::platform::hotkey::DEFAULT_GLOBAL_HOTKEY.to_owned(),
            clipboard_quick_paste_prompt: true,
        }
    }
}

impl Settings {
    /// Returns a settings value with every documented default.
    pub fn defaults() -> Self {
        Self::default()
    }

    /// Restricts every field to its supported range and normalizes enums/algorithms.
    ///
    /// Port of `Settings::Clamp`.
    pub fn clamp(&mut self) {
        self.workers = self.workers.clamp(0, 32);
        self.buffer_bytes = self.buffer_bytes.clamp(MIN_BUFFER_BYTES, MAX_BUFFER_BYTES);
        self.small_file_bytes = self.small_file_bytes.clamp(0, MAX_SMALL_FILE_BYTES);
        if !Self::is_valid_conflict_policy(self.default_conflict_policy) {
            self.default_conflict_policy = ConflictPolicy::Overwrite;
        }
        self.retry_count = self.retry_count.clamp(0, 10);
        self.retry_delay_ms = self.retry_delay_ms.min(60_000);
        self.network_timeout_ms = self.network_timeout_ms.clamp(1_000, 600_000);
        self.log_verbosity = self.log_verbosity.clamp(0, 3);
        self.direct_io_threshold_bytes = self.direct_io_threshold_bytes.max(1024 * 1024);
        if self.filter_include_files.trim().is_empty() {
            self.filter_include_files = "*".to_owned();
        }
        if self.language.trim().is_empty() {
            self.language = "en".to_owned();
        }
        self.window_w = self.window_w.clamp(400, 4096);
        self.window_h = self.window_h.clamp(300, 2160);
        self.custom_font_size = self.custom_font_size.clamp(0, 72);
        if !["auto", "same_hdd", "diff_hdd"].contains(&self.hdd_mode.as_str()) {
            self.hdd_mode = "auto".to_owned();
        }
        if !["rename", "delete", "timestamp1980", "none"].contains(&self.at_verify_error.as_str()) {
            self.at_verify_error = "rename".to_owned();
        }
        self.timestamp_tolerance_ms = self.timestamp_tolerance_ms.min(3_600_000);
        if !crate::core::types::TransferMode::ALL
            .iter()
            .any(|mode| mode.label() == self.default_mode)
        {
            self.default_mode = "Diff (Size/Date)".to_owned();
        }
        self.io_unit_mb = self.io_unit_mb.clamp(1, 64);
        self.overlap_io_num = self.overlap_io_num.clamp(1, 32);
        self.max_procs = self.max_procs.min(64);
        self.unc_policy = self.unc_policy.min(2);
        self.dst_mode = self.dst_mode.min(2);
        self.speed_display_mode = self.speed_display_mode.min(3);
        self.info_update_span_ms = match self.info_update_span_ms {
            100 | 250 | 1000 => self.info_update_span_ms,
            _ => 500,
        };
        self.history_count = self.history_count.clamp(1, 100);
        self.hash_algo = crate::core::hash::HashAlgo::parse(&self.hash_algo).key().to_owned();
        self.cpu_affinity = crate::core::types::CpuAffinity::parse(&self.cpu_affinity).key().to_owned();
        self.transfer_preset = TransferPreset::parse(&self.transfer_preset).key().to_owned();
        if !["system", "dark", "light"].contains(&self.theme_mode.as_str()) {
            self.theme_mode = "system".to_owned();
        }
        if !["gpu", "hybrid", "cpu"].contains(&self.render_mode.as_str()) {
            self.render_mode = "gpu".to_owned();
        }
        if self.shortcut_new_transfer.trim().is_empty() {
            self.shortcut_new_transfer = "Ctrl+N".to_owned();
        }
        if self.shortcut_open_settings.trim().is_empty() {
            self.shortcut_open_settings = "Ctrl+,".to_owned();
        }
        if self.shortcut_toggle_console.trim().is_empty() {
            self.shortcut_toggle_console = "Ctrl+`".to_owned();
        }
        if self.shortcut_toggle_graph.trim().is_empty() {
            self.shortcut_toggle_graph = "Ctrl+G".to_owned();
        }
        if self.shortcut_edit_path.trim().is_empty() {
            self.shortcut_edit_path = "Ctrl+L".to_owned();
        }
        if !["duplex", "auto", "udp", "tcp"].contains(&self.lan_transport_mode.as_str()) {
            self.lan_transport_mode = "duplex".to_owned();
        }
        if ![
            "none",
            "supercopy_girl",
            "supercopy_girl_cyber",
            "supercopy_girl_live",
            "puppet_sakura",
            "puppet_aqua",
            "puppet_violet",
            "puppet_ember",
            "live2d_custom",
            "local",
            "url",
        ]
        .contains(&self.background_source.as_str())
        {
            let trimmed = self.background_image.trim();
            let lower = trimmed.to_ascii_lowercase();
            self.background_source = if trimmed.is_empty() {
                "none".to_owned()
            } else if trimmed.eq_ignore_ascii_case("preset:supercopy_girl_cyber") {
                "supercopy_girl_cyber".to_owned()
            } else if trimmed.eq_ignore_ascii_case("preset:supercopy_girl_live") {
                "supercopy_girl_live".to_owned()
            } else if trimmed.eq_ignore_ascii_case("preset:puppet_sakura") {
                "puppet_sakura".to_owned()
            } else if trimmed.eq_ignore_ascii_case("preset:puppet_aqua") {
                "puppet_aqua".to_owned()
            } else if trimmed.eq_ignore_ascii_case("preset:puppet_violet") {
                "puppet_violet".to_owned()
            } else if trimmed.eq_ignore_ascii_case("preset:puppet_ember") {
                "puppet_ember".to_owned()
            } else if lower.ends_with(".model3.json") || lower.ends_with("rig.json") {
                "live2d_custom".to_owned()
            } else if trimmed.eq_ignore_ascii_case("preset:supercopy_girl") {
                "supercopy_girl".to_owned()
            } else if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
                "url".to_owned()
            } else {
                "local".to_owned()
            };
        }
        if ![
            "default",
            "nord",
            "dracula",
            "catppuccin",
            "tokyo_night",
            "rose_pine",
            "forest",
            "ocean",
            "midnight_oled",
            "solarized",
            "auto_seasonal",
            "christmas",
            "cny",
            "easter",
            "sakura",
            "mid_autumn",
            "halloween",
            "custom",
        ]
        .contains(&self.color_theme_preset.as_str())
        {
            self.color_theme_preset = "default".to_owned();
        }
        if ![
            "auto",
            "none",
            "cny",
            "easter",
            "sakura",
            "mid_autumn",
            "halloween",
            "christmas",
        ]
        .contains(&self.title_accessory_mode.as_str())
        {
            self.title_accessory_mode = "auto".to_owned();
        }
        self.auto_retry_transient_count = self.auto_retry_transient_count.clamp(0, 10);
        self.pinned_destinations
            .retain(|p| !p.trim().is_empty() && !p.contains('\0'));
        let mut seen_pins: Vec<String> = Vec::new();
        self.pinned_destinations.retain(|p| {
            let norm = p.trim().to_ascii_lowercase();
            if seen_pins.contains(&norm) {
                false
            } else {
                seen_pins.push(norm);
                true
            }
        });
        self.pinned_destinations.truncate(6);
        self.remote_default_timeout_secs = self.remote_default_timeout_secs.clamp(5, 600);
        self.remote_retry_count = self.remote_retry_count.clamp(0, 10);
        self.remote_keepalive_secs = self.remote_keepalive_secs.clamp(5, 300);
        self.remote_ip_version = self.remote_ip_version.min(2);
        self.remote_min_tls_version = self.remote_min_tls_version.min(3);
        self.remote_max_tls_version = self.remote_max_tls_version.min(1);
        self.remote_host_key_policy = self.remote_host_key_policy.min(2);
        self.remote_transfer_mode = self.remote_transfer_mode.min(1);
        self.remote_buffer_size_kb = self.remote_buffer_size_kb.clamp(64, 4096);
        self.remote_max_concurrent = self.remote_max_concurrent.clamp(1, 16);
        if self.last_active_tab > 5 {
            self.last_active_tab = 0;
        }
        if self.global_hotkey.trim().is_empty() {
            self.global_hotkey = crate::platform::hotkey::DEFAULT_GLOBAL_HOTKEY.to_owned();
        } else {
            self.global_hotkey = self.global_hotkey.trim().to_owned();
        }
        if !["solid", "gradient", "rainbow"].contains(&self.progress_bar_style.as_str()) {
            self.progress_bar_style = "gradient".to_owned();
        }
        if !["accent", "cyan", "emerald", "amber"].contains(&self.sparkline_color_scheme.as_str()) {
            self.sparkline_color_scheme = "accent".to_owned();
        }
        self.card_corner_radius = self.card_corner_radius.clamp(0, 20);
        self.button_corner_radius = self.button_corner_radius.clamp(0, 20);
        self.card_border_width = self.card_border_width.clamp(0, 2);
        self.card_border_glow = self.card_border_glow.clamp(0.0, 1.0);
        if !["none", "soft", "deep"].contains(&self.shadow_depth.as_str()) {
            self.shadow_depth = "soft".to_owned();
        }
        if !["compact", "comfortable", "spacious"].contains(&self.ui_density.as_str()) {
            self.ui_density = "comfortable".to_owned();
        }
        if !["slim", "normal", "wide"].contains(&self.sidebar_width_mode.as_str()) {
            self.sidebar_width_mode = "normal".to_owned();
        }
        if !["pill", "full_row", "underline"].contains(&self.sidebar_indicator_style.as_str()) {
            self.sidebar_indicator_style = "pill".to_owned();
        }
        self.progress_bar_height = self.progress_bar_height.clamp(4, 16);
        if !["0.5x", "1.0x", "1.5x", "2.0x"].contains(&self.animation_speed.as_str()) {
            self.animation_speed = "1.0x".to_owned();
        }
        if !["regular", "semibold", "bold"].contains(&self.heading_font_weight.as_str()) {
            self.heading_font_weight = "semibold".to_owned();
        }
        if !["ask", "trusted", "auto"].contains(&self.lan_receive_confirm.as_str()) {
            self.lan_receive_confirm = if self.lan_auto_accept_trusted {
                "trusted".to_owned()
            } else {
                "ask".to_owned()
            };
        }
        self.lan_tcp_port = self.lan_tcp_port.clamp(1024, 65000);
        self.lan_share_code_port = self.lan_share_code_port.clamp(1024, 65000);
        self.localsend_port = self.localsend_port.clamp(1024, 65535);
        self.google_drive_folder_name = self.google_drive_folder_name.trim().to_owned();
        if self.google_drive_folder_name.is_empty() {
            self.google_drive_folder_name = "SuperCopy".to_owned();
        }
        if self.hotspot_custom_password.len() > 63 {
            self.hotspot_custom_password.truncate(63);
        }
        if self.lan_share_code_port == self.lan_tcp_port {
            // The WAN share-code listener can never share its port with the LAN listener.
            self.lan_share_code_port = if self.lan_share_code_port < 65000 {
                self.lan_share_code_port + 1
            } else {
                1024
            };
        }
        self.lan_parallel_streams = self.lan_parallel_streams.clamp(1, 128);
        self.lan_udp_mtu_payload = self.lan_udp_mtu_payload.clamp(512, 8192);
        self.lan_udp_window_size = self.lan_udp_window_size.clamp(8, 256);
        self.lan_udp_socket_buf_mb = self.lan_udp_socket_buf_mb.clamp(1, 64);
        self.lan_udp_sack_timeout_ms = self.lan_udp_sack_timeout_ms.clamp(5, 500);
        self.lan_udp_max_retries = self.lan_udp_max_retries.clamp(1, 100);
        self.lan_udp_rate_limit_mbps = self.lan_udp_rate_limit_mbps.min(100_000);
        self.lan_beacon_interval_sec = self.lan_beacon_interval_sec.clamp(1, 60);
    }

    /// `%APPDATA%\SuperCopy\settings.json` (falls back to the profile/temp directory when the
    /// environment variable is unavailable).
    ///
    /// Port of `Settings::DefaultStoragePath`.
    pub fn default_storage_path() -> String {
        let dir = Self::default_config_directory();
        if dir.is_empty() {
            String::new()
        } else {
            format!("{dir}\\settings.json")
        }
    }

    /// `%APPDATA%\SuperCopy`.
    ///
    /// Port of `Settings::DefaultConfigDirectory`.
    pub fn default_config_directory() -> String {
        let app_data = std::env::var("APPDATA")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                std::env::var("USERPROFILE")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .map(|p| format!("{p}\\AppData\\Roaming"))
            })
            .or_else(|| {
                std::env::temp_dir()
                    .to_str()
                    .map(|s| s.trim_end_matches('\\').to_owned())
            })
            .unwrap_or_default();

        if app_data.is_empty() {
            String::new()
        } else {
            format!("{app_data}\\SuperCopy")
        }
    }

    /// Default transfer log file path (`%LOCALAPPDATA%\SuperCopy\logs\supercopy.log`).
    pub fn default_log_path() -> String {
        let local_app_data = std::env::var("LOCALAPPDATA")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                std::env::var("USERPROFILE")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .map(|p| format!("{p}\\AppData\\Local"))
            })
            .unwrap_or_else(Self::default_config_directory);

        if local_app_data.is_empty() {
            "supercopy.log".to_owned()
        } else if local_app_data.ends_with("\\SuperCopy") {
            format!("{local_app_data}\\logs\\supercopy.log")
        } else {
            format!("{local_app_data}\\SuperCopy\\logs\\supercopy.log")
        }
    }

    /// Returns `self.log_path` when non-empty, or `Self::default_log_path()` as fallback.
    pub fn effective_log_path(&self) -> String {
        let trimmed = self.log_path.trim();
        if trimmed.is_empty() {
            Self::default_log_path()
        } else {
            trimmed.to_owned()
        }
    }

    /// Serializes to UTF-8 JSON object text ending with a newline.
    ///
    /// Port of `Settings::ToJson`.
    pub fn to_json(&self) -> String {
        let mut copy = self.clone();
        copy.clamp();

        let mut fields: Vec<(&'static str, String)> = Vec::with_capacity(22);
        fields.push(("schemaVersion", "2".to_owned()));
        fields.push(("workers", copy.workers.to_string()));
        fields.push(("bufferBytes", copy.buffer_bytes.to_string()));
        fields.push(("smallFileBytes", copy.small_file_bytes.to_string()));
        fields.push((
            "defaultConflictPolicy",
            format!(
                "\"{}\"",
                Self::conflict_policy_to_name(copy.default_conflict_policy)
            ),
        ));
        fields.push((
            "verifyByDefault",
            if copy.verify_by_default {
                "true"
            } else {
                "false"
            }
            .to_owned(),
        ));
        fields.push((
            "minimizeToTray",
            if copy.minimize_to_tray {
                "true"
            } else {
                "false"
            }
            .to_owned(),
        ));
        fields.push((
            "closeToTray",
            if copy.close_to_tray { "true" } else { "false" }.to_owned(),
        ));
        fields.push((
            "showNotifications",
            if copy.show_notifications {
                "true"
            } else {
                "false"
            }
            .to_owned(),
        ));
        fields.push(("retryCount", copy.retry_count.to_string()));
        fields.push(("retryDelayMs", copy.retry_delay_ms.to_string()));
        fields.push(("networkTimeoutMs", copy.network_timeout_ms.to_string()));
        fields.push((
            "preserveTimestamps",
            if copy.preserve_timestamps {
                "true"
            } else {
                "false"
            }
            .to_owned(),
        ));
        fields.push((
            "preserveAttributes",
            if copy.preserve_attributes {
                "true"
            } else {
                "false"
            }
            .to_owned(),
        ));
        fields.push((
            "preserveAcl",
            if copy.preserve_acl { "true" } else { "false" }.to_owned(),
        ));
        fields.push((
            "preserveOwner",
            if copy.preserve_owner { "true" } else { "false" }.to_owned(),
        ));
        fields.push(("logPath", escape_json_string(&copy.log_path)));
        fields.push(("logVerbosity", copy.log_verbosity.to_string()));
        fields.push((
            "checkForUpdates",
            if copy.check_for_updates {
                "true"
            } else {
                "false"
            }
            .to_owned(),
        ));
        fields.push(("updateFeedUrl", escape_json_string(&copy.update_feed_url)));
        fields.push(("language", escape_json_string(&copy.language)));
        fields.push((
            "directIoEnabled",
            if copy.direct_io_enabled { "true" } else { "false" }.to_owned(),
        ));
        fields.push(("directIoThresholdBytes", copy.direct_io_threshold_bytes.to_string()));
        fields.push((
            "writeThrough",
            if copy.write_through { "true" } else { "false" }.to_owned(),
        ));
        fields.push(("speedLimitBytesPerSec", copy.speed_limit_bytes_per_sec.to_string()));
        fields.push(("filterIncludeFiles", escape_json_string(&copy.filter_include_files)));
        fields.push(("filterExcludeFiles", escape_json_string(&copy.filter_exclude_files)));
        fields.push(("filterExcludeFolders", escape_json_string(&copy.filter_exclude_folders)));
        fields.push(("filterMinSizeBytes", copy.filter_min_size_bytes.to_string()));
        fields.push(("filterMaxSizeBytes", copy.filter_max_size_bytes.to_string()));
        fields.push((
            "preserveAds",
            if copy.preserve_ads { "true" } else { "false" }.to_owned(),
        ));
        fields.push(("symlinkPolicy", format!("\"{}\"", copy.symlink_policy.as_str())));
        fields.push((
            "forceOverwriteReadonly",
            if copy.force_overwrite_readonly { "true" } else { "false" }.to_owned(),
        ));
        fields.push(("onCompletion", format!("\"{}\"", copy.on_completion.as_str())));
        fields.push((
            "confirmOnMove",
            if copy.confirm_on_move { "true" } else { "false" }.to_owned(),
        ));
        fields.push((
            "confirmOnSyncDelete",
            if copy.confirm_on_sync_delete { "true" } else { "false" }.to_owned(),
        ));
        fields.push(("filterFromDate", escape_json_string(&copy.filter_from_date)));
        fields.push(("filterToDate", escape_json_string(&copy.filter_to_date)));
        fields.push((
            "alwaysOnTop",
            if copy.always_on_top { "true" } else { "false" }.to_owned(),
        ));
        fields.push((
            "nonStop",
            if copy.non_stop { "true" } else { "false" }.to_owned(),
        ));
        fields.push((
            "estimateMode",
            if copy.estimate_mode { "true" } else { "false" }.to_owned(),
        ));
        fields.push(("hddMode", escape_json_string(&copy.hdd_mode)));
        fields.push((
            "defenderBypass",
            if copy.defender_bypass { "true" } else { "false" }.to_owned(),
        ));
        fields.push(("windowX", copy.window_x.to_string()));
        fields.push(("windowY", copy.window_y.to_string()));
        fields.push(("windowW", copy.window_w.to_string()));
        fields.push(("windowH", copy.window_h.to_string()));
        fields.push(("customFontName", escape_json_string(&copy.custom_font_name)));
        fields.push(("customFontSize", copy.custom_font_size.to_string()));
        fields.push((
            "onboardingCompleted",
            if copy.onboarding_completed { "true" } else { "false" }.to_owned(),
        ));
        fields.push((
            "hasCompletedWelcome",
            if copy.has_completed_welcome { "true" } else { "false" }.to_owned(),
        ));
        fields.push((
            "deviceDisplayName",
            escape_json_string(&copy.device_display_name),
        ));
        fields.push(("lanReceiveDir", escape_json_string(&copy.lan_receive_dir)));
        fields.push((
            "ftpResumeUploads",
            if copy.ftp_resume_uploads { "true" } else { "false" }.to_owned(),
        ));
        fields.push((
            "playSounds",
            if copy.play_sounds { "true" } else { "false" }.to_owned(),
        ));
        fields.push(("renameTemplate", escape_json_string(&copy.rename_template)));
        fields.push((
            "enableBlockCloning",
            if copy.enable_block_cloning { "true" } else { "false" }.to_owned(),
        ));
        fields.push((
            "precheckDiskSpace",
            if copy.precheck_disk_space { "true" } else { "false" }.to_owned(),
        ));
        fields.push(("licenseKey", escape_json_string(&copy.license_key)));
        fields.push((
            "lowIo",
            if copy.low_io { "true" } else { "false" }.to_owned(),
        ));
        fields.push((
            "preventSleep",
            if copy.prevent_sleep { "true" } else { "false" }.to_owned(),
        ));
        fields.push((
            "wipeAndDelete",
            if copy.wipe_and_delete { "true" } else { "false" }.to_owned(),
        ));
        fields.push((
            "skipEmptyDirs",
            if copy.skip_empty_dirs { "true" } else { "false" }.to_owned(),
        ));
        fields.push((
            "serialMove",
            if copy.serial_move { "true" } else { "false" }.to_owned(),
        ));
        fields.push((
            "syncDeleteFirst",
            if copy.sync_delete_first { "true" } else { "false" }.to_owned(),
        ));
        fields.push((
            "preallocateSpace",
            if copy.preallocate_space { "true" } else { "false" }.to_owned(),
        ));
        fields.push(("atVerifyError", escape_json_string(&copy.at_verify_error)));
        fields.push(("postCommand", escape_json_string(&copy.post_command)));
        fields.push(("webhookUrl", escape_json_string(&copy.webhook_url)));
        fields.push(("timestampToleranceMs", copy.timestamp_tolerance_ms.to_string()));
        fields.push(("dstGrace", if copy.dst_grace { "true" } else { "false" }.to_owned()));
        fields.push((
            "decimalSpeedUnits",
            if copy.decimal_speed_units { "true" } else { "false" }.to_owned(),
        ));
        fields.push((
            "confirmBeforeExecute",
            if copy.confirm_before_execute { "true" } else { "false" }.to_owned(),
        ));
        fields.push((
            "ctrlExecuteConfirm",
            if copy.ctrl_execute_confirm { "true" } else { "false" }.to_owned(),
        ));
        fields.push(("defaultMode", escape_json_string(&copy.default_mode)));
        fields.push((
            "fileLogEnabled",
            if copy.file_log_enabled { "true" } else { "false" }.to_owned(),
        ));
        fields.push(("hashAlgo", escape_json_string(&copy.hash_algo)));
        fields.push(("verifyPerfect", if copy.verify_perfect { "true" } else { "false" }.to_owned()));
        fields.push(("timestamp1980UntilVerified", if copy.timestamp_1980_until_verified { "true" } else { "false" }.to_owned()));
        fields.push(("resume1980", if copy.resume_1980 { "true" } else { "false" }.to_owned()));
        fields.push(("addVerifyInfo", if copy.add_verify_info { "true" } else { "false" }.to_owned()));
        fields.push(("logSrcHash", if copy.log_src_hash { "true" } else { "false" }.to_owned()));
        fields.push(("rateIncludesVerify", if copy.rate_includes_verify { "true" } else { "false" }.to_owned()));
        fields.push(("ioUnitMb", copy.io_unit_mb.to_string()));
        fields.push(("overlapIoNum", copy.overlap_io_num.to_string()));
        fields.push(("noOverlapRemovable", if copy.no_overlap_removable { "true" } else { "false" }.to_owned()));
        fields.push(("cpuAffinity", escape_json_string(&copy.cpu_affinity)));
        fields.push(("maxProcs", copy.max_procs.to_string()));
        fields.push(("noWaitProcs", if copy.no_wait_procs { "true" } else { "false" }.to_owned()));
        fields.push(("parallelDrives", escape_json_string(&copy.parallel_drives)));
        fields.push(("driveGroups", escape_json_string(&copy.drive_groups)));
        fields.push(("uncPolicy", copy.unc_policy.to_string()));
        fields.push(("sharedOpenDest", if copy.shared_open_dest { "true" } else { "false" }.to_owned()));
        fields.push(("reproduceHardlink", if copy.reproduce_hardlink { "true" } else { "false" }.to_owned()));
        fields.push(("modifiedNameSameDir", if copy.modified_name_same_dir { "true" } else { "false" }.to_owned()));
        fields.push(("dstMode", copy.dst_mode.to_string()));
        fields.push(("moveSizeDate", if copy.move_size_date { "true" } else { "false" }.to_owned()));
        fields.push(("moveVerify", if copy.move_verify { "true" } else { "false" }.to_owned()));
        fields.push(("deleteDirsWithFilter", if copy.delete_dirs_with_filter { "true" } else { "false" }.to_owned()));
        fields.push(("nsaWipe", if copy.nsa_wipe { "true" } else { "false" }.to_owned()));
        fields.push(("infoUpdateSpanMs", copy.info_update_span_ms.to_string()));
        fields.push(("historyCount", copy.history_count.to_string()));
        fields.push(("errorLogEnabled", if copy.error_log_enabled { "true" } else { "false" }.to_owned()));
        fields.push(("logAclErrors", if copy.log_acl_errors { "true" } else { "false" }.to_owned()));
        fields.push(("logAdsErrors", if copy.log_ads_errors { "true" } else { "false" }.to_owned()));
        fields.push(("shellSubMenu", if copy.shell_sub_menu { "true" } else { "false" }.to_owned()));
        fields.push(("shellAutoClose", if copy.shell_auto_close { "true" } else { "false" }.to_owned()));
        fields.push(("shellNoConfirmDel", if copy.shell_no_confirm_del { "true" } else { "false" }.to_owned()));
        fields.push(("shellNoTopWin11", if copy.shell_no_top_win11 { "true" } else { "false" }.to_owned()));
        fields.push(("shellCopyMode", escape_json_string(&copy.shell_copy_mode)));
        fields.push(("speedDisplayMode", copy.speed_display_mode.to_string()));
        fields.push(("enhancedMedia", copy.enhanced_media.to_string()));
        fields.push(("cloudPlaceholderPolicy", escape_json_string(copy.cloud_placeholder_policy.as_str())));
        fields.push(("largeFetch", if copy.large_fetch { "true" } else { "false" }.to_owned()));
        fields.push(("shellEnabled", if copy.shell_enabled { "true" } else { "false" }.to_owned()));
        fields.push(("shellRightClickCopy", if copy.shell_right_click_copy { "true" } else { "false" }.to_owned()));
        fields.push(("shellRightClickDelete", if copy.shell_right_click_delete { "true" } else { "false" }.to_owned()));
        fields.push(("shellRightClickPaste", if copy.shell_right_click_paste { "true" } else { "false" }.to_owned()));
        fields.push(("shellDdCopy", if copy.shell_dd_copy { "true" } else { "false" }.to_owned()));
        fields.push(("shellDdMove", if copy.shell_dd_move { "true" } else { "false" }.to_owned()));
        fields.push(("shellDdSubMenu", if copy.shell_dd_sub_menu { "true" } else { "false" }.to_owned()));
        fields.push(("shellHookDefaultDd", if copy.shell_hook_default_dd { "true" } else { "false" }.to_owned()));
        fields.push(("shellDdConfirmEveryTime", if copy.shell_dd_confirm_every_time { "true" } else { "false" }.to_owned()));
        fields.push(("shellNoConfirmOps", if copy.shell_no_confirm_ops { "true" } else { "false" }.to_owned()));
        fields.push(("shellMoveNoOverwrite", if copy.shell_move_no_overwrite { "true" } else { "false" }.to_owned()));
        fields.push(("shellRunInTasktray", if copy.shell_run_in_tasktray { "true" } else { "false" }.to_owned()));
        fields.push(("balloonNotifyFinishMinimized", if copy.balloon_notify_finish_minimized { "true" } else { "false" }.to_owned()));
        fields.push(("speedSrcEnabled", if copy.speed_src_enabled { "true" } else { "false" }.to_owned()));
        fields.push(("speedDestEnabled", if copy.speed_dest_enabled { "true" } else { "false" }.to_owned()));
        fields.push(("speedBothEnabled", if copy.speed_both_enabled { "true" } else { "false" }.to_owned()));
        fields.push(("transferPreset", escape_json_string(&copy.transfer_preset)));
        fields.push(("diskAwareQueue", if copy.disk_aware_queue { "true" } else { "false" }.to_owned()));
        fields.push(("themeMode", escape_json_string(&copy.theme_mode)));
        fields.push(("windowGlass", if copy.window_glass { "true" } else { "false" }.to_owned()));
        fields.push(("backgroundSource", escape_json_string(&copy.background_source)));
        fields.push(("backgroundImage", escape_json_string(&copy.background_image)));
        fields.push(("glassStrength", format!("{:.3}", copy.glass_strength)));
        fields.push(("backdropMaterial", escape_json_string(&copy.backdrop_material)));
        fields.push(("glassBlur", format!("{:.3}", copy.glass_blur)));
        fields.push(("glassTint", format!("{:.3}", copy.glass_tint)));
        fields.push(("glassRefraction", format!("{:.3}", copy.glass_refraction)));
        fields.push(("glassSaturation", format!("{:.3}", copy.glass_saturation)));
        fields.push(("glassSurfaceOpacity", format!("{:.3}", copy.glass_surface_opacity)));
        fields.push(("glassFreezeUnfocused", if copy.glass_freeze_unfocused { "true" } else { "false" }.to_owned()));
        fields.push(("popupMaterial", escape_json_string(&copy.popup_material)));
        fields.push(("accentColor", escape_json_string(&copy.accent_color)));
        fields.push(("backgroundColor", escape_json_string(&copy.background_color)));
        fields.push(("colorThemePreset", escape_json_string(&copy.color_theme_preset)));
        fields.push((
            "seasonalDecorationsEnabled",
            if copy.seasonal_decorations_enabled { "true" } else { "false" }.to_owned(),
        ));
        fields.push((
            "seasonalBackdropEnabled",
            if copy.seasonal_backdrop_enabled { "true" } else { "false" }.to_owned(),
        ));
        fields.push(("titleAccessoryMode", escape_json_string(&copy.title_accessory_mode)));
        fields.push((
            "seasonalAnimateUnfocused",
            if copy.seasonal_animate_unfocused { "true" } else { "false" }.to_owned(),
        ));
        fields.push((
            "preventSleepDuringTransfer",
            if copy.prevent_sleep_during_transfer { "true" } else { "false" }.to_owned(),
        ));
        fields.push((
            "ecoThrottleOnBattery",
            if copy.eco_throttle_on_battery { "true" } else { "false" }.to_owned(),
        ));
        fields.push((
            "autoRetryTransientCount",
            copy.auto_retry_transient_count.to_string(),
        ));
        let pinned_json = format!(
            "[{}]",
            copy.pinned_destinations
                .iter()
                .map(|p| escape_json_string(p))
                .collect::<Vec<_>>()
                .join(", ")
        );
        fields.push(("pinnedDestinations", pinned_json));
        fields.push(("customCanvasColor", escape_json_string(&copy.custom_canvas_color)));
        fields.push(("customSurfaceColor", escape_json_string(&copy.custom_surface_color)));
        fields.push(("customSidebarColor", escape_json_string(&copy.custom_sidebar_color)));
        fields.push(("customAccentHex", escape_json_string(&copy.custom_accent_hex)));
        fields.push(("progressBarStyle", escape_json_string(&copy.progress_bar_style)));
        fields.push(("sparklineColorScheme", escape_json_string(&copy.sparkline_color_scheme)));
        fields.push(("cardCornerRadius", copy.card_corner_radius.to_string()));
        fields.push(("buttonCornerRadius", copy.button_corner_radius.to_string()));
        fields.push(("cardBorderWidth", copy.card_border_width.to_string()));
        fields.push(("cardBorderGlow", format!("{:.3}", copy.card_border_glow)));
        fields.push(("shadowDepth", escape_json_string(&copy.shadow_depth)));
        fields.push(("uiDensity", escape_json_string(&copy.ui_density)));
        fields.push(("sidebarWidthMode", escape_json_string(&copy.sidebar_width_mode)));
        fields.push(("sidebarIndicatorStyle", escape_json_string(&copy.sidebar_indicator_style)));
        fields.push(("progressBarHeight", copy.progress_bar_height.to_string()));
        fields.push(("animationSpeed", escape_json_string(&copy.animation_speed)));
        fields.push(("headingFontWeight", escape_json_string(&copy.heading_font_weight)));
        fields.push(("listZebraStriping", if copy.list_zebra_striping { "true" } else { "false" }.to_owned()));
        fields.push(("progressShimmer", if copy.progress_shimmer { "true" } else { "false" }.to_owned()));
        fields.push(("wanTransportPref", escape_json_string(&copy.wan_transport_pref)));
        fields.push(("lanTransportMode", escape_json_string(&copy.lan_transport_mode)));
        fields.push(("lanUdpFallbackTcp", if copy.lan_udp_fallback_tcp { "true" } else { "false" }.to_owned()));
        fields.push(("lanTcpPort", copy.lan_tcp_port.to_string()));
        fields.push(("lanShareCodePort", copy.lan_share_code_port.to_string()));
        fields.push(("hotspotCustomPassword", escape_json_string(&copy.hotspot_custom_password)));
        fields.push(("mobileShareAutoStart", if copy.mobile_share_auto_start { "true" } else { "false" }.to_owned()));
        fields.push(("mobileShareQuickSave", if copy.mobile_share_quick_save { "true" } else { "false" }.to_owned()));
        fields.push(("localsendPort", copy.localsend_port.to_string()));
        fields.push(("googleDriveFolderName", escape_json_string(&copy.google_drive_folder_name)));
        fields.push(("googleAccountSyncName", if copy.google_account_sync_name { "true" } else { "false" }.to_owned()));
        fields.push(("lanParallelStreams", copy.lan_parallel_streams.to_string()));
        fields.push(("lanUdpMtuPayload", copy.lan_udp_mtu_payload.to_string()));
        fields.push(("lanUdpWindowSize", copy.lan_udp_window_size.to_string()));
        fields.push(("lanUdpSocketBufMb", copy.lan_udp_socket_buf_mb.to_string()));
        fields.push(("lanUdpSackTimeoutMs", copy.lan_udp_sack_timeout_ms.to_string()));
        fields.push(("lanUdpMaxRetries", copy.lan_udp_max_retries.to_string()));
        fields.push(("lanUdpRateLimitMbps", copy.lan_udp_rate_limit_mbps.to_string()));
        fields.push(("lanMulticastEnable", if copy.lan_multicast_enable { "true" } else { "false" }.to_owned()));
        fields.push(("lanBeaconIntervalSec", copy.lan_beacon_interval_sec.to_string()));
        fields.push(("lanFilterVirtualNic", if copy.lan_filter_virtual_nic { "true" } else { "false" }.to_owned()));
        fields.push(("lanRequirePin", if copy.lan_require_pin { "true" } else { "false" }.to_owned()));
        fields.push(("lanAutoAcceptTrusted", if copy.lan_auto_accept_trusted { "true" } else { "false" }.to_owned()));
        fields.push((
            "lanReceiveConfirm",
            escape_json_string(&copy.lan_receive_confirm),
        ));
        fields.push(("lanDedupeFiles", copy.lan_dedupe_files.to_string()));
        fields.push(("lanPackFoldersZip", copy.lan_pack_folders_zip.to_string()));
        fields.push(("lanExtractArchives", copy.lan_extract_archives.to_string()));
        fields.push(("lanSha256Verify", if copy.lan_sha256_verify { "true" } else { "false" }.to_owned()));
        fields.push(("lanResumeScpart", if copy.lan_resume_scpart { "true" } else { "false" }.to_owned()));
        fields.push(("lanPreallocateFile", if copy.lan_preallocate_file { "true" } else { "false" }.to_owned()));
        fields.push(("lanPreventSleep", if copy.lan_prevent_sleep { "true" } else { "false" }.to_owned()));
        fields.push(("lanAutoFirewall", if copy.lan_auto_firewall { "true" } else { "false" }.to_owned()));
        fields.push(("defaultDestinationDir", escape_json_string(&copy.default_destination_dir)));
        fields.push(("queueWhenBusy", if copy.queue_when_busy { "true" } else { "false" }.to_owned()));
        fields.push(("useWindowsFileIcons", if copy.use_windows_file_icons { "true" } else { "false" }.to_owned()));
        fields.push(("showTransferArrivalEffect", if copy.show_transfer_arrival_effect { "true" } else { "false" }.to_owned()));
        fields.push(("autoExpandSpeedGraph", if copy.auto_expand_speed_graph { "true" } else { "false" }.to_owned()));
        fields.push((
            "browserColumnOrder",
            escape_json_string(&format!(
                "{},{},{}",
                copy.browser_column_order[0],
                copy.browser_column_order[1],
                copy.browser_column_order[2]
            )),
        ));
        fields.push(("lanRelayMode", escape_json_string(&copy.lan_relay_mode)));
        fields.push(("lanRelayServer", escape_json_string(&copy.lan_relay_server)));
        fields.push(("renderMode", escape_json_string(&copy.render_mode)));
        fields.push(("lastSeenVersion", escape_json_string(&copy.last_seen_version)));
        fields.push(("shortcutNewTransfer", escape_json_string(&copy.shortcut_new_transfer)));
        fields.push(("shortcutOpenSettings", escape_json_string(&copy.shortcut_open_settings)));
        fields.push(("shortcutToggleConsole", escape_json_string(&copy.shortcut_toggle_console)));
        fields.push(("shortcutToggleGraph", escape_json_string(&copy.shortcut_toggle_graph)));
        fields.push(("shortcutEditPath", escape_json_string(&copy.shortcut_edit_path)));
        fields.push((
            "developerMode",
            if copy.developer_mode { "true" } else { "false" }.to_owned(),
        ));
        fields.push(("remoteDefaultTimeoutSecs", copy.remote_default_timeout_secs.to_string()));
        fields.push(("remoteRetryCount", copy.remote_retry_count.to_string()));
        fields.push(("remoteKeepaliveEnabled", if copy.remote_keepalive_enabled { "true" } else { "false" }.to_owned()));
        fields.push(("remoteKeepaliveSecs", copy.remote_keepalive_secs.to_string()));
        fields.push(("remoteIpVersion", copy.remote_ip_version.to_string()));
        fields.push(("remoteMinTlsVersion", copy.remote_min_tls_version.to_string()));
        fields.push(("remoteMaxTlsVersion", copy.remote_max_tls_version.to_string()));
        fields.push(("remoteReuseTlsSession", if copy.remote_reuse_tls_session { "true" } else { "false" }.to_owned()));
        fields.push(("remoteHostKeyPolicy", copy.remote_host_key_policy.to_string()));
        fields.push(("remoteUseUserKnownHosts", if copy.remote_use_user_known_hosts { "true" } else { "false" }.to_owned()));
        fields.push(("remoteFtpPassive", if copy.remote_ftp_passive { "true" } else { "false" }.to_owned()));
        fields.push(("remoteTransferMode", copy.remote_transfer_mode.to_string()));
        fields.push(("remoteBufferSizeKb", copy.remote_buffer_size_kb.to_string()));
        fields.push(("remoteCacheDirectory", if copy.remote_cache_directory { "true" } else { "false" }.to_owned()));
        fields.push(("remoteMaxConcurrent", copy.remote_max_concurrent.to_string()));
        fields.push(("startWithWindows", if copy.start_with_windows { "true" } else { "false" }.to_owned()));
        fields.push(("startMinimizedToTray", if copy.start_minimized_to_tray { "true" } else { "false" }.to_owned()));
        fields.push(("openDestOnComplete", if copy.open_dest_on_complete { "true" } else { "false" }.to_owned()));
        fields.push(("autoClearCompleted", if copy.auto_clear_completed { "true" } else { "false" }.to_owned()));
        fields.push(("confirmExitDuringTransfer", if copy.confirm_exit_during_transfer { "true" } else { "false" }.to_owned()));
        fields.push(("singleClickTrayToggle", if copy.single_click_tray_toggle { "true" } else { "false" }.to_owned()));
        fields.push(("rememberLastTab", if copy.remember_last_tab { "true" } else { "false" }.to_owned()));
        fields.push(("lastActiveTab", copy.last_active_tab.to_string()));
        fields.push(("globalHotkeyEnabled", if copy.global_hotkey_enabled { "true" } else { "false" }.to_owned()));
        fields.push(("globalHotkey", escape_json_string(&copy.global_hotkey)));
        fields.push(("clipboardQuickPastePrompt", if copy.clipboard_quick_paste_prompt { "true" } else { "false" }.to_owned()));

        let mut json = String::with_capacity(2048);
        json.push_str("{\n");
        for (i, (key, val)) in fields.iter().enumerate() {
            json.push_str("  \"");
            json.push_str(key);
            json.push_str("\": ");
            json.push_str(val);
            if i + 1 < fields.len() {
                json.push(',');
            }
            json.push('\n');
        }
        json.push_str("}\n");
        json
    }

    /// Parses hand-written JSON. Unknown keys are ignored; missing keys keep their defaults;
    /// malformed input (bad types, trailing data, empty input) returns an error.
    ///
    /// Port of `Settings::FromJson`.
    pub fn from_json(json: &str) -> SettingsResult<Self> {
        // Tolerate a UTF-8 BOM.
        let json_text = json.strip_prefix('\u{FEFF}').unwrap_or(json);

        let mut reader = JsonReader::new(json_text);
        let mut parsed = Self::defaults();
        // Older profiles store only backgroundImage. Infer the source during normalization.
        parsed.background_source.clear();
        let mut schema_version: u64 = 1;

        reader.parse_top_level_object(|key, r| {
            match key {
                "schemaVersion" => {
                    schema_version = r.read_u64(key, 0, u64::MAX)?;
                }
                "workers" => {
                    parsed.workers = r.read_int(key, -1000, 1000)?;
                }
                "bufferBytes" => {
                    parsed.buffer_bytes = r.read_u64(key, 0, u64::MAX)?;
                }
                "smallFileBytes" => {
                    parsed.small_file_bytes = r.read_u64(key, 0, u64::MAX)?;
                }
                "defaultConflictPolicy" => {
                    parsed.default_conflict_policy = r.read_policy(key)?;
                }
                "verifyByDefault" => {
                    parsed.verify_by_default = r.read_bool(key)?;
                }
                // Legacy key from older builds: accepted and ignored (verification uses hashAlgo).
                "verifyAlgorithm" => {
                    let _ = r.read_string_no_nul(key)?;
                }
                "minimizeToTray" => {
                    parsed.minimize_to_tray = r.read_bool(key)?;
                }
                "closeToTray" => {
                    parsed.close_to_tray = r.read_bool(key)?;
                }
                "showNotifications" => {
                    parsed.show_notifications = r.read_bool(key)?;
                }
                // Legacy keys for the removed audible-feedback fields. They are accepted and
                // ignored so an old settings.json still loads; the app is visual-only now.
                "soundEnabled" | "soundOnError" | "soundOnComplete" => {
                    let _ = r.read_bool(key)?;
                }
                "retryCount" => {
                    parsed.retry_count = r.read_int(key, -1000, 1000)?;
                }
                "retryDelayMs" => {
                    let val = r.read_u64(key, 0, u32::MAX as u64)?;
                    parsed.retry_delay_ms = val as u32;
                }
                "networkTimeoutMs" => {
                    let val = r.read_u64(key, 0, u32::MAX as u64)?;
                    parsed.network_timeout_ms = val as u32;
                }
                "preserveTimestamps" => {
                    parsed.preserve_timestamps = r.read_bool(key)?;
                }
                "preserveAttributes" => {
                    parsed.preserve_attributes = r.read_bool(key)?;
                }
                "preserveAcl" => {
                    parsed.preserve_acl = r.read_bool(key)?;
                }
                "preserveOwner" => {
                    parsed.preserve_owner = r.read_bool(key)?;
                }
                "logPath" => {
                    parsed.log_path = r.read_string_no_nul(key)?;
                }
                "logVerbosity" => {
                    parsed.log_verbosity = r.read_int(key, -1000, 1000)?;
                }
                "checkForUpdates" => {
                    parsed.check_for_updates = r.read_bool(key)?;
                }
                "updateFeedUrl" => {
                    parsed.update_feed_url = r.read_string_no_nul(key)?;
                }
                "language" => {
                    parsed.language = r.read_string_no_nul(key)?;
                }
                "directIoEnabled" => {
                    parsed.direct_io_enabled = r.read_bool(key)?;
                }
                "directIoThresholdBytes" => {
                    parsed.direct_io_threshold_bytes = r.read_u64(key, 0, u64::MAX)?;
                }
                "writeThrough" => {
                    parsed.write_through = r.read_bool(key)?;
                }
                "speedLimitBytesPerSec" => {
                    parsed.speed_limit_bytes_per_sec = r.read_u64(key, 0, u64::MAX)?;
                }
                "filterIncludeFiles" => {
                    parsed.filter_include_files = r.read_string_no_nul(key)?;
                }
                "filterExcludeFiles" => {
                    parsed.filter_exclude_files = r.read_string_no_nul(key)?;
                }
                "filterExcludeFolders" => {
                    parsed.filter_exclude_folders = r.read_string_no_nul(key)?;
                }
                "filterMinSizeBytes" => {
                    parsed.filter_min_size_bytes = r.read_u64(key, 0, u64::MAX)?;
                }
                "filterMaxSizeBytes" => {
                    parsed.filter_max_size_bytes = r.read_u64(key, 0, u64::MAX)?;
                }
                "preserveAds" => {
                    parsed.preserve_ads = r.read_bool(key)?;
                }
                "symlinkPolicy" => {
                    let s = r.read_string_no_nul(key)?;
                    parsed.symlink_policy = SymlinkPolicy::parse(&s).unwrap_or(SymlinkPolicy::Skip);
                }
                "forceOverwriteReadonly" => {
                    parsed.force_overwrite_readonly = r.read_bool(key)?;
                }
                "onCompletion" => {
                    let s = r.read_string_no_nul(key)?;
                    parsed.on_completion =
                        CompletionAction::parse(&s).unwrap_or(CompletionAction::None);
                }
                "confirmOnMove" => {
                    parsed.confirm_on_move = r.read_bool(key)?;
                }
                "confirmOnSyncDelete" => {
                    parsed.confirm_on_sync_delete = r.read_bool(key)?;
                }
                "filterFromDate" => {
                    parsed.filter_from_date = r.read_string_no_nul(key)?;
                }
                "filterToDate" => {
                    parsed.filter_to_date = r.read_string_no_nul(key)?;
                }
                "alwaysOnTop" => {
                    parsed.always_on_top = r.read_bool(key)?;
                }
                "nonStop" => {
                    parsed.non_stop = r.read_bool(key)?;
                }
                "estimateMode" => {
                    parsed.estimate_mode = r.read_bool(key)?;
                }
                "hddMode" => {
                    parsed.hdd_mode = r.read_string_no_nul(key)?;
                }
                "defenderBypass" => {
                    parsed.defender_bypass = r.read_bool(key)?;
                }
                "windowX" => {
                    parsed.window_x = r.read_int(key, -10000, 10000)?;
                }
                "windowY" => {
                    parsed.window_y = r.read_int(key, -10000, 10000)?;
                }
                "windowW" => {
                    parsed.window_w = r.read_int(key, 100, 4096)?;
                }
                "windowH" => {
                    parsed.window_h = r.read_int(key, 100, 2160)?;
                }
                "customFontName" => {
                    parsed.custom_font_name = r.read_string_no_nul(key)?;
                }
                "customFontSize" => {
                    parsed.custom_font_size = r.read_int(key, 0, 100)? as u32;
                }
                "onboardingCompleted" => {
                    parsed.onboarding_completed = r.read_bool(key)?;
                }
                "hasCompletedWelcome" => {
                    parsed.has_completed_welcome = r.read_bool(key)?;
                }
                "deviceDisplayName" => {
                    parsed.device_display_name = r.read_string_no_nul(key)?;
                }
                "lanReceiveDir" => {
                    parsed.lan_receive_dir = r.read_string_no_nul(key)?;
                }
                "ftpResumeUploads" => {
                    parsed.ftp_resume_uploads = r.read_bool(key)?;
                }
                "playSounds" => {
                    parsed.play_sounds = r.read_bool(key)?;
                }
                "renameTemplate" => {
                    parsed.rename_template = r.read_string_no_nul(key)?;
                }
                "enableBlockCloning" => {
                    parsed.enable_block_cloning = r.read_bool(key)?;
                }
                "precheckDiskSpace" => {
                    parsed.precheck_disk_space = r.read_bool(key)?;
                }
                "licenseKey" => {
                    parsed.license_key = r.read_string_no_nul(key)?;
                }
                "lowIo" => {
                    parsed.low_io = r.read_bool(key)?;
                }
                "preventSleep" => {
                    parsed.prevent_sleep = r.read_bool(key)?;
                }
                "wipeAndDelete" => {
                    parsed.wipe_and_delete = r.read_bool(key)?;
                }
                "skipEmptyDirs" => {
                    parsed.skip_empty_dirs = r.read_bool(key)?;
                }
                "serialMove" => {
                    parsed.serial_move = r.read_bool(key)?;
                }
                "syncDeleteFirst" => {
                    parsed.sync_delete_first = r.read_bool(key)?;
                }
                "preallocateSpace" => {
                    parsed.preallocate_space = r.read_bool(key)?;
                }
                "atVerifyError" => {
                    parsed.at_verify_error = r.read_string_no_nul(key)?;
                }
                "postCommand" => {
                    parsed.post_command = r.read_string_no_nul(key)?;
                }
                "webhookUrl" => {
                    parsed.webhook_url = r.read_string_no_nul(key)?;
                }
                "timestampToleranceMs" => {
                    let val = r.read_u64(key, 0, u32::MAX as u64)?;
                    parsed.timestamp_tolerance_ms = val as u32;
                }
                "dstGrace" => {
                    parsed.dst_grace = r.read_bool(key)?;
                }
                "decimalSpeedUnits" => {
                    parsed.decimal_speed_units = r.read_bool(key)?;
                }
                "confirmBeforeExecute" => {
                    parsed.confirm_before_execute = r.read_bool(key)?;
                }
                "ctrlExecuteConfirm" => {
                    parsed.ctrl_execute_confirm = r.read_bool(key)?;
                }
                "defaultMode" => {
                    parsed.default_mode = r.read_string_no_nul(key)?;
                }
                "fileLogEnabled" => {
                    parsed.file_log_enabled = r.read_bool(key)?;
                }
                "hashAlgo" => {
                    parsed.hash_algo = r.read_string_no_nul(key)?;
                }
                "verifyPerfect" => {
                    parsed.verify_perfect = r.read_bool(key)?;
                }
                "timestamp1980UntilVerified" => {
                    parsed.timestamp_1980_until_verified = r.read_bool(key)?;
                }
                "resume1980" => {
                    parsed.resume_1980 = r.read_bool(key)?;
                }
                "addVerifyInfo" => {
                    parsed.add_verify_info = r.read_bool(key)?;
                }
                "logSrcHash" => {
                    parsed.log_src_hash = r.read_bool(key)?;
                }
                "rateIncludesVerify" => {
                    parsed.rate_includes_verify = r.read_bool(key)?;
                }
                "ioUnitMb" => {
                    let val = r.read_u64(key, 1, 64)?;
                    parsed.io_unit_mb = val as u32;
                }
                "overlapIoNum" => {
                    let val = r.read_u64(key, 1, 32)?;
                    parsed.overlap_io_num = val as u32;
                }
                "noOverlapRemovable" => {
                    parsed.no_overlap_removable = r.read_bool(key)?;
                }
                "cpuAffinity" => {
                    parsed.cpu_affinity = r.read_string_no_nul(key)?;
                }
                "maxProcs" => {
                    let val = r.read_u64(key, 0, 64)?;
                    parsed.max_procs = val as u32;
                }
                "noWaitProcs" => {
                    parsed.no_wait_procs = r.read_bool(key)?;
                }
                "parallelDrives" => {
                    parsed.parallel_drives = r.read_string_no_nul(key)?;
                }
                "driveGroups" => {
                    parsed.drive_groups = r.read_string_no_nul(key)?;
                }
                "uncPolicy" => {
                    let val = r.read_u64(key, 0, 2)?;
                    parsed.unc_policy = val as u32;
                }
                "sharedOpenDest" => {
                    parsed.shared_open_dest = r.read_bool(key)?;
                }
                "reproduceHardlink" => {
                    parsed.reproduce_hardlink = r.read_bool(key)?;
                }
                "modifiedNameSameDir" => {
                    parsed.modified_name_same_dir = r.read_bool(key)?;
                }
                "dstMode" => {
                    let val = r.read_u64(key, 0, 2)?;
                    parsed.dst_mode = val as u32;
                }
                "moveSizeDate" => {
                    parsed.move_size_date = r.read_bool(key)?;
                }
                "moveVerify" => {
                    parsed.move_verify = r.read_bool(key)?;
                }
                "deleteDirsWithFilter" => {
                    parsed.delete_dirs_with_filter = r.read_bool(key)?;
                }
                "nsaWipe" => {
                    parsed.nsa_wipe = r.read_bool(key)?;
                }
                "infoUpdateSpanMs" => {
                    let val = r.read_u64(key, 100, 5000)?;
                    parsed.info_update_span_ms = val as u32;
                }
                "historyCount" => {
                    let val = r.read_u64(key, 1, 100)?;
                    parsed.history_count = val as u32;
                }
                "errorLogEnabled" => {
                    parsed.error_log_enabled = r.read_bool(key)?;
                }
                "logAclErrors" => {
                    parsed.log_acl_errors = r.read_bool(key)?;
                }
                "logAdsErrors" => {
                    parsed.log_ads_errors = r.read_bool(key)?;
                }
                "shellSubMenu" => {
                    parsed.shell_sub_menu = r.read_bool(key)?;
                }
                "shellAutoClose" => {
                    parsed.shell_auto_close = r.read_bool(key)?;
                }
                "shellNoConfirmDel" => {
                    parsed.shell_no_confirm_del = r.read_bool(key)?;
                }
                "shellNoTopWin11" => {
                    parsed.shell_no_top_win11 = r.read_bool(key)?;
                }
                "shellCopyMode" => {
                    parsed.shell_copy_mode = r.read_string_no_nul(key)?;
                }
                "speedDisplayMode" => {
                    let val = r.read_u64(key, 0, 3)?;
                    parsed.speed_display_mode = val as u32;
                }
                "enhancedMedia" => parsed.enhanced_media = r.read_bool(key)?,
                "cloudPlaceholderPolicy" => parsed.cloud_placeholder_policy =
                    crate::core::types::CloudPlaceholderPolicy::parse(&r.read_string_no_nul(key)?),
                "largeFetch" => {
                    parsed.large_fetch = r.read_bool(key)?;
                }
                "shellEnabled" => {
                    parsed.shell_enabled = r.read_bool(key)?;
                }
                "shellRightClickCopy" => {
                    parsed.shell_right_click_copy = r.read_bool(key)?;
                }
                "shellRightClickDelete" => {
                    parsed.shell_right_click_delete = r.read_bool(key)?;
                }
                "shellRightClickPaste" => {
                    parsed.shell_right_click_paste = r.read_bool(key)?;
                }
                "shellDdCopy" => {
                    parsed.shell_dd_copy = r.read_bool(key)?;
                }
                "shellDdMove" => {
                    parsed.shell_dd_move = r.read_bool(key)?;
                }
                "shellDdSubMenu" => {
                    parsed.shell_dd_sub_menu = r.read_bool(key)?;
                }
                "shellHookDefaultDd" => {
                    parsed.shell_hook_default_dd = r.read_bool(key)?;
                }
                "shellDdConfirmEveryTime" => {
                    parsed.shell_dd_confirm_every_time = r.read_bool(key)?;
                }
                "shellNoConfirmOps" => {
                    parsed.shell_no_confirm_ops = r.read_bool(key)?;
                }
                "shellMoveNoOverwrite" => {
                    parsed.shell_move_no_overwrite = r.read_bool(key)?;
                }
                "shellRunInTasktray" => {
                    parsed.shell_run_in_tasktray = r.read_bool(key)?;
                }
                "balloonNotifyFinishMinimized" => {
                    parsed.balloon_notify_finish_minimized = r.read_bool(key)?;
                }
                // Legacy FastCopy diagnostic removed with its dialog control; accepted and ignored.
                "testCreationMode" => {
                    let _ = r.read_bool(key)?;
                }
                "speedSrcEnabled" => {
                    parsed.speed_src_enabled = r.read_bool(key)?;
                }
                "speedDestEnabled" => {
                    parsed.speed_dest_enabled = r.read_bool(key)?;
                }
                "speedBothEnabled" => {
                    parsed.speed_both_enabled = r.read_bool(key)?;
                }
                "transferPreset" => {
                    parsed.transfer_preset = r.read_string_no_nul(key)?;
                }
                "diskAwareQueue" => {
                    parsed.disk_aware_queue = r.read_bool(key)?;
                }
                "themeMode" => {
                    parsed.theme_mode = r.read_string_no_nul(key)?;
                }
                "windowGlass" => {
                    parsed.window_glass = r.read_bool(key)?;
                }
                "backgroundSource" => {
                    parsed.background_source = r.read_string_no_nul(key)?;
                }
                "backgroundImage" => {
                    parsed.background_image = r.read_string_no_nul(key)?;
                }
                "glassStrength" => {
                    let token = r.parse_number()?;
                    parsed.glass_strength = token
                        .parse::<f32>()
                        .map_err(|_| "settings: glassStrength must be a number".to_string())?
                        .clamp(0.0, 1.0);
                }
                "backdropMaterial" => {
                    parsed.backdrop_material = r.read_string_no_nul(key)?;
                }
                "glassBlur" => {
                    if let Ok(v) = r.parse_number()?.parse::<f32>() {
                        parsed.glass_blur = v.clamp(0.0, 1.0);
                    }
                }
                "glassTint" => {
                    if let Ok(v) = r.parse_number()?.parse::<f32>() {
                        parsed.glass_tint = v.clamp(0.0, 1.0);
                    }
                }
                "glassRefraction" => {
                    if let Ok(v) = r.parse_number()?.parse::<f32>() {
                        parsed.glass_refraction = v.clamp(0.0, 1.0);
                    }
                }
                "glassSaturation" => {
                    if let Ok(v) = r.parse_number()?.parse::<f32>() {
                        parsed.glass_saturation = v.clamp(0.0, 1.0);
                    }
                }
                "glassSurfaceOpacity" => {
                    if let Ok(v) = r.parse_number()?.parse::<f32>() {
                        parsed.glass_surface_opacity = v.clamp(0.0, 1.0);
                    }
                }
                "glassFreezeUnfocused" => {
                    parsed.glass_freeze_unfocused = r.read_bool(key)?;
                }
                "popupMaterial" => {
                    parsed.popup_material = r.read_string_no_nul(key)?;
                }
                "accentColor" => {
                    parsed.accent_color = r.read_string_no_nul(key)?;
                }
                "backgroundColor" => {
                    parsed.background_color = r.read_string_no_nul(key)?;
                }
                "colorThemePreset" => {
                    parsed.color_theme_preset = r.read_string_no_nul(key)?;
                }
                "seasonalDecorationsEnabled" => {
                    parsed.seasonal_decorations_enabled = r.read_bool(key)?;
                }
                "seasonalBackdropEnabled" => {
                    parsed.seasonal_backdrop_enabled = r.read_bool(key)?;
                }
                "titleAccessoryMode" => {
                    parsed.title_accessory_mode = r.read_string_no_nul(key)?;
                }
                "seasonalAnimateUnfocused" => {
                    parsed.seasonal_animate_unfocused = r.read_bool(key)?;
                }
                "preventSleepDuringTransfer" => {
                    parsed.prevent_sleep_during_transfer = r.read_bool(key)?;
                }
                "ecoThrottleOnBattery" => {
                    parsed.eco_throttle_on_battery = r.read_bool(key)?;
                }
                "autoRetryTransientCount" => {
                    parsed.auto_retry_transient_count = r.read_u64(key, 0, 10)? as u32;
                }
                "pinnedDestinations" => {
                    parsed.pinned_destinations = r.read_string_array(key)?;
                }
                "customCanvasColor" => {
                    parsed.custom_canvas_color = r.read_string_no_nul(key)?;
                }
                "customSurfaceColor" => {
                    parsed.custom_surface_color = r.read_string_no_nul(key)?;
                }
                "customSidebarColor" => {
                    parsed.custom_sidebar_color = r.read_string_no_nul(key)?;
                }
                "customAccentHex" => {
                    parsed.custom_accent_hex = r.read_string_no_nul(key)?;
                }
                "progressBarStyle" => {
                    parsed.progress_bar_style = r.read_string_no_nul(key)?;
                }
                "sparklineColorScheme" => {
                    parsed.sparkline_color_scheme = r.read_string_no_nul(key)?;
                }
                "cardCornerRadius" => {
                    parsed.card_corner_radius = r.read_u64(key, 0, 20)? as u32;
                }
                "buttonCornerRadius" => {
                    parsed.button_corner_radius = r.read_u64(key, 0, 20)? as u32;
                }
                "cardBorderWidth" => {
                    parsed.card_border_width = r.read_u64(key, 0, 2)? as u32;
                }
                "cardBorderGlow" => {
                    if let Ok(v) = r.parse_number()?.parse::<f32>() {
                        parsed.card_border_glow = v.clamp(0.0, 1.0);
                    }
                }
                "shadowDepth" => {
                    parsed.shadow_depth = r.read_string_no_nul(key)?;
                }
                "uiDensity" => {
                    parsed.ui_density = r.read_string_no_nul(key)?;
                }
                "sidebarWidthMode" => {
                    parsed.sidebar_width_mode = r.read_string_no_nul(key)?;
                }
                "sidebarIndicatorStyle" => {
                    parsed.sidebar_indicator_style = r.read_string_no_nul(key)?;
                }
                "progressBarHeight" => {
                    parsed.progress_bar_height = r.read_u64(key, 4, 16)? as u32;
                }
                "animationSpeed" => {
                    parsed.animation_speed = r.read_string_no_nul(key)?;
                }
                "headingFontWeight" => {
                    parsed.heading_font_weight = r.read_string_no_nul(key)?;
                }
                "listZebraStriping" => {
                    parsed.list_zebra_striping = r.read_bool(key)?;
                }
                "progressShimmer" => {
                    parsed.progress_shimmer = r.read_bool(key)?;
                }
                "wanTransportPref" => {
                    parsed.wan_transport_pref = r.read_string_no_nul(key)?;
                }
                "lanTransportMode" => {
                    parsed.lan_transport_mode = r.read_string_no_nul(key)?;
                }
                "lanUdpFallbackTcp" => {
                    parsed.lan_udp_fallback_tcp = r.read_bool(key)?;
                }
                "lanTcpPort" => {
                    parsed.lan_tcp_port = r.read_u64(key, 1024, 65535)? as u16;
                }
                "lanShareCodePort" => {
                    parsed.lan_share_code_port = r.read_u64(key, 1024, 65535)? as u16;
                }
                "hotspotCustomPassword" => {
                    parsed.hotspot_custom_password = r.read_string_no_nul(key)?;
                }
                "mobileShareAutoStart" => {
                    parsed.mobile_share_auto_start = r.read_bool(key)?;
                }
                "mobileShareQuickSave" => {
                    parsed.mobile_share_quick_save = r.read_bool(key)?;
                }
                "localsendPort" => {
                    parsed.localsend_port = r.read_u64(key, 1024, 65535)? as u16;
                }
                "googleDriveFolderName" => {
                    parsed.google_drive_folder_name = r.read_string_no_nul(key)?;
                }
                "googleAccountSyncName" => {
                    parsed.google_account_sync_name = r.read_bool(key)?;
                }
                "lanParallelStreams" => {
                    parsed.lan_parallel_streams = r.read_u64(key, 1, 128)? as u32;
                }
                "lanUdpMtuPayload" => {
                    parsed.lan_udp_mtu_payload = r.read_u64(key, 256, 65535)? as u32;
                }
                "lanUdpWindowSize" => {
                    parsed.lan_udp_window_size = r.read_u64(key, 1, 1024)? as u32;
                }
                "lanUdpSocketBufMb" => {
                    parsed.lan_udp_socket_buf_mb = r.read_u64(key, 1, 128)? as u32;
                }
                "lanUdpSackTimeoutMs" => {
                    parsed.lan_udp_sack_timeout_ms = r.read_u64(key, 1, 5000)? as u32;
                }
                "lanUdpMaxRetries" => {
                    parsed.lan_udp_max_retries = r.read_u64(key, 1, 1000)? as u32;
                }
                "lanUdpRateLimitMbps" => {
                    parsed.lan_udp_rate_limit_mbps = r.read_u64(key, 0, 100000)? as u32;
                }
                "lanMulticastEnable" => {
                    parsed.lan_multicast_enable = r.read_bool(key)?;
                }
                "lanBeaconIntervalSec" => {
                    parsed.lan_beacon_interval_sec = r.read_u64(key, 1, 3600)? as u32;
                }
                "lanFilterVirtualNic" => {
                    parsed.lan_filter_virtual_nic = r.read_bool(key)?;
                }
                "lanRequirePin" => {
                    parsed.lan_require_pin = r.read_bool(key)?;
                }
                "lanAutoAcceptTrusted" => {
                    parsed.lan_auto_accept_trusted = r.read_bool(key)?;
                }
                "lanReceiveConfirm" => {
                    parsed.lan_receive_confirm = r.read_string_no_nul(key)?;
                }
                "lanDedupeFiles" => parsed.lan_dedupe_files = r.read_bool(key)?,
                "lanPackFoldersZip" => parsed.lan_pack_folders_zip = r.read_bool(key)?,
                "lanExtractArchives" => parsed.lan_extract_archives = r.read_bool(key)?,
                "lanSha256Verify" => {
                    parsed.lan_sha256_verify = r.read_bool(key)?;
                }
                "lanResumeScpart" => {
                    parsed.lan_resume_scpart = r.read_bool(key)?;
                }
                "lanPreallocateFile" => {
                    parsed.lan_preallocate_file = r.read_bool(key)?;
                }
                "lanPreventSleep" => {
                    parsed.lan_prevent_sleep = r.read_bool(key)?;
                }
                "lanAutoFirewall" => {
                    parsed.lan_auto_firewall = r.read_bool(key)?;
                }
                "defaultDestinationDir" => {
                    parsed.default_destination_dir = r.read_string_no_nul(key)?;
                }
                "queueWhenBusy" => {
                    parsed.queue_when_busy = r.read_bool(key)?;
                }
                "useWindowsFileIcons" => {
                    parsed.use_windows_file_icons = r.read_bool(key)?;
                }
                "showTransferArrivalEffect" => {
                    parsed.show_transfer_arrival_effect = r.read_bool(key)?;
                }
                "autoExpandSpeedGraph" => {
                    parsed.auto_expand_speed_graph = r.read_bool(key)?;
                }
                "browserColumnOrder" => {
                    let s = r.read_string_no_nul(key)?;
                    let nums: Vec<u8> = s
                        .split(',')
                        .filter_map(|p| p.trim().parse::<u8>().ok())
                        .collect();
                    if nums.len() == 3
                        && nums.contains(&0)
                        && nums.contains(&1)
                        && nums.contains(&2)
                    {
                        parsed.browser_column_order = [nums[0], nums[1], nums[2]];
                    }
                }
                "lanRelayMode" => {
                    let s = r.read_string_no_nul(key)?;
                    parsed.lan_relay_mode = if s.eq_ignore_ascii_case("cloudflare") {
                        "cloudflare".to_owned()
                    } else {
                        "bore".to_owned()
                    };
                }
                "lanRelayServer" => {
                    parsed.lan_relay_server = r.read_string_no_nul(key)?;
                }
                "renderMode" => {
                    let s = r.read_string_no_nul(key)?;
                    parsed.render_mode = match s.trim().to_ascii_lowercase().as_str() {
                        "cpu" => "cpu".to_owned(),
                        "hybrid" => "hybrid".to_owned(),
                        _ => "gpu".to_owned(),
                    };
                }
                "lastSeenVersion" => {
                    parsed.last_seen_version = r.read_string_no_nul(key)?;
                }
                "shortcutNewTransfer" => {
                    parsed.shortcut_new_transfer = r.read_string_no_nul(key)?;
                }
                "shortcutOpenSettings" => {
                    parsed.shortcut_open_settings = r.read_string_no_nul(key)?;
                }
                "shortcutToggleConsole" => {
                    parsed.shortcut_toggle_console = r.read_string_no_nul(key)?;
                }
                "shortcutToggleGraph" => {
                    parsed.shortcut_toggle_graph = r.read_string_no_nul(key)?;
                }
                "shortcutEditPath" => {
                    parsed.shortcut_edit_path = r.read_string_no_nul(key)?;
                }
                "developerMode" => {
                    parsed.developer_mode = r.read_bool(key)?;
                }
                "remoteDefaultTimeoutSecs" => {
                    parsed.remote_default_timeout_secs = r.read_u64(key, 5, 600)? as u32;
                }
                "remoteRetryCount" => {
                    parsed.remote_retry_count = r.read_u64(key, 0, 10)? as u32;
                }
                "remoteKeepaliveEnabled" => {
                    parsed.remote_keepalive_enabled = r.read_bool(key)?;
                }
                "remoteKeepaliveSecs" => {
                    parsed.remote_keepalive_secs = r.read_u64(key, 5, 300)? as u32;
                }
                "remoteIpVersion" => {
                    parsed.remote_ip_version = r.read_u64(key, 0, 2)? as u8;
                }
                "remoteMinTlsVersion" => {
                    parsed.remote_min_tls_version = r.read_u64(key, 0, 3)? as u8;
                }
                "remoteMaxTlsVersion" => {
                    parsed.remote_max_tls_version = r.read_u64(key, 0, 1)? as u8;
                }
                "remoteReuseTlsSession" => {
                    parsed.remote_reuse_tls_session = r.read_bool(key)?;
                }
                "remoteHostKeyPolicy" => {
                    parsed.remote_host_key_policy = r.read_u64(key, 0, 2)? as u8;
                }
                "remoteUseUserKnownHosts" => {
                    parsed.remote_use_user_known_hosts = r.read_bool(key)?;
                }
                "remoteFtpPassive" => {
                    parsed.remote_ftp_passive = r.read_bool(key)?;
                }
                "remoteTransferMode" => {
                    parsed.remote_transfer_mode = r.read_u64(key, 0, 1)? as u8;
                }
                "remoteBufferSizeKb" => {
                    parsed.remote_buffer_size_kb = r.read_u64(key, 64, 4096)? as u32;
                }
                "remoteCacheDirectory" => {
                    parsed.remote_cache_directory = r.read_bool(key)?;
                }
                "remoteMaxConcurrent" => {
                    parsed.remote_max_concurrent = r.read_u64(key, 1, 16)? as u32;
                }
                "startWithWindows" => {
                    parsed.start_with_windows = r.read_bool(key)?;
                }
                "startMinimizedToTray" => {
                    parsed.start_minimized_to_tray = r.read_bool(key)?;
                }
                "openDestOnComplete" => {
                    parsed.open_dest_on_complete = r.read_bool(key)?;
                }
                "autoClearCompleted" => {
                    parsed.auto_clear_completed = r.read_bool(key)?;
                }
                "confirmExitDuringTransfer" => {
                    parsed.confirm_exit_during_transfer = r.read_bool(key)?;
                }
                "singleClickTrayToggle" => {
                    parsed.single_click_tray_toggle = r.read_bool(key)?;
                }
                "rememberLastTab" => {
                    parsed.remember_last_tab = r.read_bool(key)?;
                }
                "lastActiveTab" => {
                    parsed.last_active_tab = r.read_u64(key, 0, 5)? as u8;
                }
                "globalHotkeyEnabled" => {
                    parsed.global_hotkey_enabled = r.read_bool(key)?;
                }
                "globalHotkey" => {
                    parsed.global_hotkey = r.read_string_no_nul(key)?;
                }
                "clipboardQuickPastePrompt" => {
                    parsed.clipboard_quick_paste_prompt = r.read_bool(key)?;
                }
                _ => {
                    // Unknown keys are ignored (forward compatibility).
                    r.skip_value(0)?;
                }
            }
            Ok(())
        })?;

        // Migrate v1 settings that persisted the old auto-shipped developer exclusion lists
        // (which silently dropped `bin`, `obj`, `target`, `*.bak`, etc. on ordinary folder copies).
        // Any user-customized filter value is preserved untouched.
        if schema_version < 2 {
            const LEGACY_EXCLUDE_FILES: &str =
                "*.tmp;*.bak;~$*;Thumbs.db;desktop.ini;.DS_Store";
            const LEGACY_EXCLUDE_FOLDERS: &str =
                ".git;.svn;node_modules;target;obj;bin;$RECYCLE.BIN;System Volume Information";
            if parsed.filter_exclude_files == LEGACY_EXCLUDE_FILES {
                parsed.filter_exclude_files.clear();
            }
            if parsed.filter_exclude_folders == LEGACY_EXCLUDE_FOLDERS {
                parsed.filter_exclude_folders.clear();
            }
        }

        parsed.clamp();
        Ok(parsed)
    }

    /// Writes the settings to `path`, creating the parent directory when needed.
    ///
    /// Port of `Settings::SaveToFile`.
    pub fn save_to_file(&self, path: &str) -> SettingsResult<()> {
        if path.is_empty() {
            return Err("settings: empty storage path".to_owned());
        }

        let mut copy = self.clone();
        copy.clamp();
        let json = copy.to_json();

        let target_path = PathBuf::from(path);
        if let Some(parent) = target_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("settings: cannot create '{}': {e}", parent.display()))?;
            }
        }

        sweep_stale_temps(&target_path);
        let temp_path = make_unique_temp_path(&target_path);

        // Write content to unique temp file.
        let write_res = (|| -> std::io::Result<()> {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp_path)?;
            file.write_all(json.as_bytes())?;
            file.sync_all()?;
            Ok(())
        })();

        if let Err(e) = write_res {
            let _ = fs::remove_file(&temp_path);
            // The temp-file route can be denied (AV / Controlled Folder Access / ACL left by an
            // elevated run). Fall back to rewriting the existing settings file in place.
            if write_in_place(&target_path, &json).is_ok() {
                return Ok(());
            }
            // A settings file written by an elevated run, or one that lost its non-inherited
            // ACEs, can still refuse both routes. Re-create it from scratch so it inherits the
            // (healthy) directory ACL instead of failing the whole save.
            if re_create_settings_file(&target_path, &json).is_ok() {
                return Ok(());
            }
            return Err(format!(
                "settings: cannot write '{}': {e}{}",
                temp_path.display(),
                SAVE_HINT
            ));
        }

        // Atomically replace target path using Win32 MoveFileExW.
        let temp_wide: Vec<u16> = to_wide_null(&temp_path);
        let target_wide: Vec<u16> = to_wide_null(&target_path);

        let move_ok = unsafe {
            MoveFileExW(
                PCWSTR(temp_wide.as_ptr()),
                PCWSTR(target_wide.as_ptr()),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };

        if move_ok.is_err() {
            let err = std::io::Error::last_os_error();
            let _ = fs::remove_file(&temp_path);
            // Same recovery path as above: an unreadable/unwritable target must not lose settings.
            if re_create_settings_file(&target_path, &json).is_ok() {
                return Ok(());
            }
            return Err(format!(
                "settings: cannot replace '{path}': {err}{SAVE_HINT}"
            ));
        }

        Ok(())
    }

    /// Reads settings from `path`. A missing file is not an error: it yields defaults so the app
    /// always starts. A corrupt file returns an error (and the caller may back it up).
    ///
    /// Port of `Settings::LoadFromFile`.
    pub fn load_from_file(path: &str) -> SettingsResult<Self> {
        if path.is_empty() {
            return Err("settings: empty storage path".to_owned());
        }

        let p = Path::new(path);
        if !p.exists() {
            return Ok(Self::defaults());
        }

        let metadata =
            fs::metadata(p).map_err(|e| format!("settings: cannot measure '{path}': {e}"))?;

        if metadata.len() > MAX_SETTINGS_FILE_BYTES {
            return Err(format!("settings: file is too large: '{path}'"));
        }

        let mut file = File::open(p).map_err(|e| format!("settings: cannot read '{path}': {e}"))?;

        let mut bytes = Vec::with_capacity(metadata.len() as usize);
        file.read_to_end(&mut bytes)
            .map_err(|e| format!("settings: read failed for '{path}': {e}"))?;

        let text = std::str::from_utf8(&bytes)
            .map_err(|_| format!("settings: invalid UTF-8 text in '{path}'"))?;

        Self::from_json(text)
    }

    /// Exports these settings to an arbitrary user-chosen `.json` backup file atomically.
    pub fn export_to_file(&self, path: &str) -> SettingsResult<()> {
        if path.trim().is_empty() {
            return Err("settings: empty export path".to_owned());
        }
        self.save_to_file(path)
    }

    /// Imports settings from an existing `.json` backup file, strictly rejecting missing,
    /// oversized, or malformed files. If `preserve_license_key` is non-empty and the imported
    /// backup has an empty license key, the active license key is kept intact.
    pub fn import_from_file(path: &str, preserve_license_key: &str) -> SettingsResult<Self> {
        if path.trim().is_empty() {
            return Err("settings: empty import path".to_owned());
        }
        let p = Path::new(path);
        if !p.is_file() {
            return Err(format!("settings: import file not found: '{path}'"));
        }
        let mut imported = Self::load_from_file(path)?;
        if imported.license_key.trim().is_empty() && !preserve_license_key.trim().is_empty() {
            imported.license_key = preserve_license_key.to_owned();
        }
        imported.clamp();
        Ok(imported)
    }

    /// Per-user fallback location (`%LOCALAPPDATA%\SuperCopy\settings.json`) used when the
    /// roaming location is not writable (admin/non-admin profile or ACL mismatch).
    pub fn fallback_storage_path() -> String {
        let base = std::env::var("LOCALAPPDATA")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                std::env::var("USERPROFILE")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .map(|p| format!("{p}\\AppData\\Local"))
            })
            .or_else(|| std::env::temp_dir().to_str().map(|s| s.trim_end_matches('\\').to_owned()))
            .unwrap_or_default();
        if base.is_empty() {
            String::new()
        } else {
            format!("{base}\\SuperCopy\\settings.json")
        }
    }

    /// `%LOCALAPPDATA%\SuperCopy\settings.json` — the first fallback (always per-user, writable by
    /// a standard account even when `%APPDATA%\Roaming` is redirected or locked down).
    pub fn settings_path_next_to_exe() -> String {
        let Ok(exe) = std::env::current_exe() else {
            return String::new();
        };
        let Some(dir) = exe.parent() else {
            return String::new();
        };
        dir.join("SuperCopy.settings.json")
            .to_str()
            .map(|s| s.to_owned())
            .unwrap_or_default()
    }

    /// Every location a settings file may live in, in preference order.
    ///
    /// A standard (non-elevated) account can be blocked from `%APPDATA%\Roaming` — group policy
    /// folder redirection, a roaming profile on a read-only share, or a file left behind by an
    /// earlier elevated run. The last candidate sits next to the executable, which is the classic
    /// portable-app location and succeeds where the profile is unavailable.
    pub fn storage_candidates() -> Vec<String> {
        let mut candidates = Vec::with_capacity(4);
        if let Some(resolved) = resolved_storage_path() {
            candidates.push(resolved);
        }
        for path in [
            Self::default_storage_path(),
            Self::fallback_storage_path(),
            Self::settings_path_next_to_exe(),
        ] {
            if !path.is_empty() && !candidates.iter().any(|c| c.eq_ignore_ascii_case(&path)) {
                candidates.push(path);
            }
        }
        candidates
    }

    /// Saves to the first writable candidate location and remembers it for the session.
    pub fn save(&self) -> SettingsResult<()> {
        let candidates = Self::storage_candidates();
        if candidates.is_empty() {
            return Err(format!(
                "settings: no writable storage location{SAVE_HINT}"
            ));
        }

        let mut errors: Vec<String> = Vec::new();
        for path in &candidates {
            match self.save_to_file(path) {
                Ok(()) => {
                    remember_storage_path(path);
                    return Ok(());
                }
                Err(e) => errors.push(e),
            }
        }
        Err(errors.join("; "))
    }

    /// Loads the newest readable settings file among the candidate locations.
    pub fn load() -> SettingsResult<Self> {
        let candidates = Self::storage_candidates();
        let mtime = |p: &str| fs::metadata(p).and_then(|m| m.modified()).ok();

        let mut best: Option<(String, SystemTime)> = None;
        for path in &candidates {
            if let Some(t) = mtime(path) {
                if best.as_ref().map(|(_, bt)| t > *bt).unwrap_or(true) {
                    best = Some((path.clone(), t));
                }
            }
        }
        if let Some((path, _)) = best {
            if let Ok(loaded) = Self::load_from_file(&path) {
                remember_storage_path(&path);
                return Ok(loaded);
            }
        }
        // Nothing readable yet: report the primary location's state (missing file = defaults).
        let primary = Self::default_storage_path();
        if primary.is_empty() {
            return Ok(Self::defaults());
        }
        Self::load_from_file(&primary)
    }

    /// Moves an unparseable settings file aside (`settings.json` -> `settings.json.bad[.N]`).
    ///
    /// Port of `Settings::BackupCorruptFile`.
    pub fn backup_corrupt_file(path: &str) -> bool {
        if path.is_empty() {
            return false;
        }
        let src_path = Path::new(path);
        if !src_path.exists() {
            return false;
        }

        let mut backup_path = PathBuf::from(format!("{path}.bad"));
        for attempt in 1..100 {
            if !backup_path.exists() {
                break;
            }
            backup_path = PathBuf::from(format!("{path}.bad.{attempt}"));
        }

        let src_wide = to_wide_null(src_path);
        let dst_wide = to_wide_null(&backup_path);

        let res = unsafe {
            MoveFileExW(
                PCWSTR(src_wide.as_ptr()),
                PCWSTR(dst_wide.as_ptr()),
                MOVEFILE_WRITE_THROUGH,
            )
        };

        res.is_ok()
    }

    /// JSON name of a conflict policy (`overwrite`/`older_or_diff`/`skip`/`rename`/`ask`).
    pub fn conflict_policy_to_name(policy: ConflictPolicy) -> &'static str {
        match policy {
            ConflictPolicy::Skip => "skip",
            ConflictPolicy::Rename => "rename",
            ConflictPolicy::Ask => "ask",
            ConflictPolicy::OverwriteIfOlderOrDiff => "older_or_diff",
            ConflictPolicy::Overwrite => "overwrite",
        }
    }

    /// Parses a JSON conflict-policy name; unknown names yield `None` (the caller keeps the
    /// documented default, `overwrite`).
    pub fn conflict_policy_from_name(name: &str) -> Option<ConflictPolicy> {
        match name {
            "overwrite" => Some(ConflictPolicy::Overwrite),
            "older_or_diff" | "overwriteifolderordiff" => {
                Some(ConflictPolicy::OverwriteIfOlderOrDiff)
            }
            "skip" => Some(ConflictPolicy::Skip),
            "rename" => Some(ConflictPolicy::Rename),
            "ask" => Some(ConflictPolicy::Ask),
            _ => None,
        }
    }

    /// True for every enum value (kept for parity with `Settings::IsValidConflictPolicy`).
    pub fn is_valid_conflict_policy(policy: ConflictPolicy) -> bool {
        matches!(
            policy,
            ConflictPolicy::Overwrite
                | ConflictPolicy::OverwriteIfOlderOrDiff
                | ConflictPolicy::Skip
                | ConflictPolicy::Rename
                | ConflictPolicy::Ask
        )
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn to_wide_null(p: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    p.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// Path that this process actually loaded from / saved to, so later saves do not probe again.
static RESOLVED_STORAGE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

fn resolved_storage_path() -> Option<String> {
    RESOLVED_STORAGE
        .lock()
        .ok()
        .and_then(|guard| guard.clone())
}

fn remember_storage_path(path: &str) {
    if let Ok(mut guard) = RESOLVED_STORAGE.lock() {
        *guard = Some(path.to_owned());
    }
}

/// Forgets the remembered storage path (tests, and when the user changes the storage location).
pub fn reset_storage_path_cache() {
    if let Ok(mut guard) = RESOLVED_STORAGE.lock() {
        *guard = None;
    }
}

/// Rewrites `target` in place (no temp file). Used when the atomic temp+rename route is denied.
fn write_in_place(target: &Path, json: &str) -> std::io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(target)?;
    file.write_all(json.as_bytes())?;
    file.sync_all()
}

/// Deletes `target` and writes it again so the new file inherits the directory ACL.
///
/// This recovers from the two ACL situations that make `settings.json` unwritable in practice:
/// a file created by an **elevated** run (owner = Administrators, which a non-elevated process
/// reinterprets as deny-only), and a file whose ACEs were replaced by inherit-only entries (so no
/// ACE applies to the file itself). Both leave the file only repairable by its owner, so removing
/// it and relying on inheritance from `%APPDATA%\SuperCopy` is the dependable route.
fn re_create_settings_file(target: &Path, json: &str) -> std::io::Result<()> {
    if let Some(parent) = target.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = fs::create_dir_all(parent);
        }
    }
    // Best effort: the owner may still hold DELETE on an otherwise unreadable file.
    match fs::remove_file(target) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => {
            // Fall back to the Win32 delete, which honours DELETE_CHILD granted by the parent.
            let wide = to_wide_null(target);
            // SAFETY: `wide` is a NUL-terminated path that outlives the call.
            let _ = unsafe {
                windows::Win32::Storage::FileSystem::DeleteFileW(PCWSTR(wide.as_ptr()))
            };
        }
    }
    if target.exists() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "settings file could not be replaced",
        ));
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(target)?;
    file.write_all(json.as_bytes())?;
    file.sync_all()
}

fn make_unique_temp_path(target: &Path) -> PathBuf {    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let index = COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let file_name = format!(
        "{}.{}.{}.tmp",
        target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("settings.json"),
        pid,
        index
    );
    if let Some(parent) = target.parent() {
        parent.join(file_name)
    } else {
        PathBuf::from(file_name)
    }
}

fn sweep_stale_temps(target: &Path) {
    let Some(parent) = target.parent() else {
        return;
    };
    if !parent.exists() {
        return;
    }
    let Some(target_name) = target.file_name().and_then(|n| n.to_str()) else {
        return;
    };
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };

    let one_hour_ago = SystemTime::now() - Duration::from_secs(3600);
    let prefix = format!("{target_name}.");
    let legacy_temp = format!("{target_name}.tmp");

    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() {
            continue;
        }
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };

        let is_target_temp = (name_str.starts_with(&prefix) && name_str.ends_with(".tmp"))
            || name_str == legacy_temp;

        if is_target_temp {
            if let Ok(meta) = entry.metadata() {
                if let Ok(modified) = meta.modified() {
                    if modified < one_hour_ago {
                        let _ = fs::remove_file(entry.path());
                    }
                }
            }
        }
    }
}

fn escape_json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\x08' => out.push_str("\\b"),
            '\x0C' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                const HEX: &[u8; 16] = b"0123456789abcdef";
                let b = c as u8;
                out.push_str("\\u00");
                out.push(HEX[((b >> 4) & 0x0F) as usize] as char);
                out.push(HEX[(b & 0x0F) as usize] as char);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

// ---------------------------------------------------------------------------
// Strict, tolerant JSON parser port of Settings.cpp JsonReader
// ---------------------------------------------------------------------------

struct JsonReader<'a> {
    text: &'a [u8],
    pos: usize,
}

impl<'a> JsonReader<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            text: text.as_bytes(),
            pos: 0,
        }
    }

    fn parse_top_level_object<F>(&mut self, mut handler: F) -> SettingsResult<()>
    where
        F: FnMut(&str, &mut Self) -> SettingsResult<()>,
    {
        self.skip_whitespace();
        if !self.consume(b'{') {
            return Err("settings: expected a JSON object".to_owned());
        }
        self.skip_whitespace();
        if self.consume(b'}') {
            return self.finish();
        }

        loop {
            self.skip_whitespace();
            let key = self.parse_string()?;
            self.skip_whitespace();
            if !self.consume(b':') {
                return Err("settings: expected ':' after a key".to_owned());
            }
            self.skip_whitespace();
            handler(&key, self)?;
            self.skip_whitespace();
            if self.consume(b',') {
                continue;
            }
            if self.consume(b'}') {
                return self.finish();
            }
            return Err("settings: expected ',' or '}'".to_owned());
        }
    }

    fn finish(&mut self) -> SettingsResult<()> {
        self.skip_whitespace();
        if self.pos != self.text.len() {
            return Err("settings: trailing characters after the JSON object".to_owned());
        }
        Ok(())
    }

    fn skip_whitespace(&mut self) {
        while self.pos < self.text.len() {
            match self.text[self.pos] {
                b' ' | b'\t' | b'\n' | b'\r' => self.pos += 1,
                _ => break,
            }
        }
    }

    fn consume(&mut self, expected: u8) -> bool {
        if self.pos < self.text.len() && self.text[self.pos] == expected {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn consume_literal(&mut self, literal: &[u8]) -> bool {
        if self.pos + literal.len() <= self.text.len()
            && &self.text[self.pos..self.pos + literal.len()] == literal
        {
            self.pos += literal.len();
            true
        } else {
            false
        }
    }

    fn parse_hex4(&mut self) -> SettingsResult<u32> {
        if self.pos + 4 > self.text.len() {
            return Err("settings: truncated unicode escape".to_owned());
        }
        let mut value = 0u32;
        for _ in 0..4 {
            let digit = self.text[self.pos];
            self.pos += 1;
            let nibble = match digit {
                b'0'..=b'9' => (digit - b'0') as u32,
                b'a'..=b'f' => (digit - b'a' + 10) as u32,
                b'A'..=b'F' => (digit - b'A' + 10) as u32,
                _ => return Err("settings: invalid \\u escape".to_owned()),
            };
            value = (value << 4) | nibble;
        }
        Ok(value)
    }

    fn parse_string(&mut self) -> SettingsResult<String> {
        if !self.consume(b'"') {
            return Err("settings: expected a JSON string".to_owned());
        }
        let mut out = Vec::new();
        while self.pos < self.text.len() {
            let byte = self.text[self.pos];
            self.pos += 1;
            if byte == b'"' {
                return String::from_utf8(out)
                    .map_err(|_| "settings: string must be valid UTF-8".to_owned());
            }
            if byte < 0x20 {
                return Err("settings: control character in a JSON string".to_owned());
            }
            if byte != b'\\' {
                out.push(byte);
                continue;
            }
            if self.pos >= self.text.len() {
                return Err("settings: truncated escape sequence".to_owned());
            }
            let escape = self.text[self.pos];
            self.pos += 1;
            match escape {
                b'"' => out.push(b'"'),
                b'\\' => out.push(b'\\'),
                b'/' => out.push(b'/'),
                b'b' => out.push(0x08),
                b'f' => out.push(0x0C),
                b'n' => out.push(b'\n'),
                b'r' => out.push(b'\r'),
                b't' => out.push(b'\t'),
                b'u' => {
                    let mut code_point = self.parse_hex4()?;
                    if (0xD800..=0xDBFF).contains(&code_point) {
                        // High surrogate; look for low surrogate \uXXXX
                        if self.pos + 2 <= self.text.len()
                            && self.text[self.pos] == b'\\'
                            && self.text[self.pos + 1] == b'u'
                        {
                            self.pos += 2;
                            let low = self.parse_hex4()?;
                            if !(0xDC00..=0xDFFF).contains(&low) {
                                return Err("settings: invalid UTF-16 surrogate pair".to_owned());
                            }
                            code_point = 0x10000 + ((code_point - 0xD800) << 10) + (low - 0xDC00);
                        } else {
                            return Err("settings: incomplete UTF-16 surrogate pair".to_owned());
                        }
                    } else if (0xDC00..=0xDFFF).contains(&code_point) {
                        return Err("settings: lone UTF-16 low surrogate".to_owned());
                    }
                    if let Some(c) = char::from_u32(code_point) {
                        let mut buf = [0u8; 4];
                        out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
                    } else {
                        return Err("settings: invalid code point in \\u escape".to_owned());
                    }
                }
                _ => return Err("settings: invalid escape sequence".to_owned()),
            }
        }
        Err("settings: unterminated JSON string".to_owned())
    }

    fn parse_number(&mut self) -> SettingsResult<String> {
        let start = self.pos;
        if self.pos < self.text.len() && self.text[self.pos] == b'-' {
            self.pos += 1;
        }
        if self.pos >= self.text.len() || !self.text[self.pos].is_ascii_digit() {
            return Err("settings: invalid JSON number".to_owned());
        }
        if self.text[self.pos] == b'0' {
            self.pos += 1;
        } else {
            while self.pos < self.text.len() && self.text[self.pos].is_ascii_digit() {
                self.pos += 1;
            }
        }
        if self.pos < self.text.len() && self.text[self.pos] == b'.' {
            self.pos += 1;
            if self.pos >= self.text.len() || !self.text[self.pos].is_ascii_digit() {
                return Err("settings: invalid JSON number fraction".to_owned());
            }
            while self.pos < self.text.len() && self.text[self.pos].is_ascii_digit() {
                self.pos += 1;
            }
        }
        if self.pos < self.text.len()
            && (self.text[self.pos] == b'e' || self.text[self.pos] == b'E')
        {
            self.pos += 1;
            if self.pos < self.text.len()
                && (self.text[self.pos] == b'+' || self.text[self.pos] == b'-')
            {
                self.pos += 1;
            }
            if self.pos >= self.text.len() || !self.text[self.pos].is_ascii_digit() {
                return Err("settings: invalid JSON number exponent".to_owned());
            }
            while self.pos < self.text.len() && self.text[self.pos].is_ascii_digit() {
                self.pos += 1;
            }
        }
        let s = std::str::from_utf8(&self.text[start..self.pos])
            .map_err(|_| "settings: invalid UTF-8 in number".to_owned())?;
        Ok(s.to_owned())
    }

    fn skip_value(&mut self, depth: usize) -> SettingsResult<()> {
        if depth > 32 {
            return Err("settings: JSON nesting is too deep (max 32 levels)".to_owned());
        }
        self.skip_whitespace();
        if self.pos >= self.text.len() {
            return Err("settings: unexpected end of JSON".to_owned());
        }
        let current = self.text[self.pos];
        if current == b'"' {
            self.parse_string()?;
            return Ok(());
        }
        if current == b'{' || current == b'[' {
            let close_char = if current == b'{' { b'}' } else { b']' };
            self.pos += 1;
            self.skip_whitespace();
            if self.consume(close_char) {
                return Ok(());
            }
            loop {
                self.skip_whitespace();
                if current == b'{' {
                    self.parse_string()?;
                    self.skip_whitespace();
                    if !self.consume(b':') {
                        return Err("settings: expected ':' after a key".to_owned());
                    }
                }
                self.skip_value(depth + 1)?;
                self.skip_whitespace();
                if self.consume(b',') {
                    continue;
                }
                if self.consume(close_char) {
                    return Ok(());
                }
                return Err("settings: expected ',' or a closing bracket".to_owned());
            }
        }
        if current == b't' && self.consume_literal(b"true") {
            return Ok(());
        }
        if current == b'f' && self.consume_literal(b"false") {
            return Ok(());
        }
        if current == b'n' && self.consume_literal(b"null") {
            return Ok(());
        }
        self.parse_number()?;
        Ok(())
    }

    fn read_int(&mut self, key: &str, min_value: i32, max_value: i32) -> SettingsResult<i32> {
        let token = self.parse_number()?;
        if token.contains('.') || token.contains('e') || token.contains('E') {
            return Err(format!("settings: field '{key}' must be an integer"));
        }
        let parsed: i64 = token
            .parse()
            .map_err(|_| format!("settings: field '{key}' is not a valid integer"))?;
        if parsed < min_value as i64 || parsed > max_value as i64 {
            return Err(format!("settings: field '{key}' is out of range"));
        }
        Ok(parsed as i32)
    }

    fn read_u64(&mut self, key: &str, min_value: u64, max_value: u64) -> SettingsResult<u64> {
        let token = self.parse_number()?;
        if token.contains('.') || token.contains('e') || token.contains('E') {
            return Err(format!("settings: field '{key}' must be an integer"));
        }
        if token.starts_with('-') {
            return Err(format!(
                "settings: field '{key}' must be a non-negative integer"
            ));
        }
        let parsed: u64 = token
            .parse()
            .map_err(|_| format!("settings: field '{key}' is not a valid integer"))?;
        if parsed < min_value || parsed > max_value {
            return Err(format!("settings: field '{key}' is out of range"));
        }
        Ok(parsed)
    }

    fn read_bool(&mut self, key: &str) -> SettingsResult<bool> {
        if self.consume_literal(b"true") {
            return Ok(true);
        }
        if self.consume_literal(b"false") {
            return Ok(false);
        }
        Err(format!("settings: field '{key}' must be true or false"))
    }

    fn read_string_no_nul(&mut self, key: &str) -> SettingsResult<String> {
        let s = self.parse_string()?;
        if s.contains('\0') {
            return Err(format!(
                "settings: field '{key}' must not contain NUL characters"
            ));
        }
        Ok(s)
    }

    fn read_string_array(&mut self, key: &str) -> SettingsResult<Vec<String>> {
        self.skip_whitespace();
        if !self.consume(b'[') {
            return Err(format!("settings: field '{key}' must be a JSON array"));
        }
        let mut out = Vec::new();
        loop {
            self.skip_whitespace();
            if self.consume(b']') {
                break;
            }
            let item = self.read_string_no_nul(key)?;
            out.push(item);
            self.skip_whitespace();
            if self.consume(b',') {
                continue;
            }
            if self.consume(b']') {
                break;
            }
            return Err(format!(
                "settings: field '{key}' expected ',' or ']' in array"
            ));
        }
        Ok(out)
    }

    fn read_policy(&mut self, key: &str) -> SettingsResult<ConflictPolicy> {
        let name = self.parse_string()?;
        match Settings::conflict_policy_from_name(&name) {
            Some(p) => Ok(p),
            None => Err(format!(
                "settings: field '{key}' is not a known conflict policy"
            )),
        }
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_spec() {
        let s = Settings::defaults();
        assert_eq!(s.workers, 0);
        assert_eq!(s.buffer_bytes, 32 * 1024 * 1024);
        assert_eq!(s.small_file_bytes, 256 * 1024);
        assert!(s.disk_aware_queue);
        assert_eq!(s.default_conflict_policy, ConflictPolicy::Overwrite);
        assert!(!s.verify_by_default);
        assert!(!s.minimize_to_tray);
        assert!(!s.close_to_tray);
        assert!(s.show_notifications);
        assert_eq!(s.retry_count, 3);
        assert_eq!(s.retry_delay_ms, 500);
        assert_eq!(s.network_timeout_ms, 30_000);
        assert!(s.preserve_timestamps);
        assert!(s.preserve_attributes);
        assert!(!s.preserve_acl);
        assert!(!s.preserve_owner);
        assert_eq!(s.log_path, "");
        assert_eq!(s.log_verbosity, 0);
        assert!(!s.check_for_updates);
        assert_eq!(s.update_feed_url, "");
    }

    #[test]
    fn clamp_ranges() {
        let mut s = Settings::defaults();
        s.workers = 100;
        s.buffer_bytes = 10;
        s.small_file_bytes = 100_000_000;
        s.retry_count = -5;
        s.retry_delay_ms = 999_999;
        s.network_timeout_ms = 10;
        s.log_verbosity = 10;

        s.clamp();

        assert_eq!(s.workers, 32);
        assert_eq!(s.buffer_bytes, MIN_BUFFER_BYTES);
        assert_eq!(s.small_file_bytes, MAX_SMALL_FILE_BYTES);
        assert_eq!(s.retry_count, 0);
        assert_eq!(s.retry_delay_ms, 60_000);
        assert_eq!(s.network_timeout_ms, 1_000);
        assert_eq!(s.log_verbosity, 3);
    }

    #[test]
    fn share_code_port_defaults_and_never_collides_with_the_lan_port() {
        let d = Settings::defaults();
        assert_eq!(d.lan_share_code_port, 53319);
        assert_ne!(d.lan_share_code_port, d.lan_tcp_port);

        let mut s = Settings::defaults();
        s.lan_tcp_port = 53319;
        s.lan_share_code_port = 53319;
        s.clamp();
        assert_ne!(s.lan_share_code_port, s.lan_tcp_port);
        assert_eq!(s.lan_share_code_port, 53320);

        // Out-of-range values are clamped like every other port setting.
        let mut low = Settings::defaults();
        low.lan_share_code_port = 80;
        low.clamp();
        assert_eq!(low.lan_share_code_port, 1024);

        let mut high = Settings::defaults();
        high.lan_share_code_port = 65000;
        high.lan_tcp_port = 65000;
        high.clamp();
        assert_eq!(high.lan_share_code_port, 1024);
    }

    #[test]
    fn policy_mapping() {
        assert_eq!(
            Settings::conflict_policy_to_name(ConflictPolicy::Overwrite),
            "overwrite"
        );
        assert_eq!(
            Settings::conflict_policy_to_name(ConflictPolicy::Skip),
            "skip"
        );
        assert_eq!(
            Settings::conflict_policy_to_name(ConflictPolicy::Rename),
            "rename"
        );
        assert_eq!(
            Settings::conflict_policy_to_name(ConflictPolicy::Ask),
            "ask"
        );

        assert_eq!(
            Settings::conflict_policy_from_name("overwrite"),
            Some(ConflictPolicy::Overwrite)
        );
        assert_eq!(
            Settings::conflict_policy_from_name("skip"),
            Some(ConflictPolicy::Skip)
        );
        assert_eq!(
            Settings::conflict_policy_from_name("rename"),
            Some(ConflictPolicy::Rename)
        );
        assert_eq!(
            Settings::conflict_policy_from_name("ask"),
            Some(ConflictPolicy::Ask)
        );
        assert_eq!(Settings::conflict_policy_from_name("invalid"), None);

        assert!(Settings::is_valid_conflict_policy(
            ConflictPolicy::Overwrite
        ));
        assert!(Settings::is_valid_conflict_policy(ConflictPolicy::Skip));
        assert!(Settings::is_valid_conflict_policy(ConflictPolicy::Rename));
        assert!(Settings::is_valid_conflict_policy(ConflictPolicy::Ask));
    }

    #[test]
    fn json_round_trip_byte_stable() {
        let defaults = Settings::defaults();
        let json1 = defaults.to_json();
        assert!(json1.ends_with('\n'));

        let parsed = Settings::from_json(&json1).expect("defaults must parse cleanly");
        assert_eq!(parsed, defaults);

        let json2 = parsed.to_json();
        assert_eq!(
            json1, json2,
            "to_json must be byte-stable across round-trip"
        );
    }

    #[test]
    fn settings_page_parity_fields_round_trip_and_clamp() {
        let mut s = Settings::defaults();
        s.timestamp_tolerance_ms = 1500;
        s.dst_grace = true;
        s.decimal_speed_units = false;
        s.confirm_before_execute = true;
        s.ctrl_execute_confirm = false;
        s.default_mode = "Sync (Newer)".to_owned();
        s.file_log_enabled = false;
        let parsed = Settings::from_json(&s.to_json()).expect("new fields must parse");
        assert_eq!(parsed, s);

        let mut bad = Settings::defaults();
        bad.timestamp_tolerance_ms = u32::MAX;
        bad.default_mode = "bogus".to_owned();
        bad.clamp();
        assert_eq!(bad.timestamp_tolerance_ms, 3_600_000);
        assert_eq!(bad.default_mode, "Diff (Size/Date)");
    }

    #[test]
    fn unknown_keys_and_bom_tolerated() {
        let json = "\u{FEFF}{\n  \"unknownObject\": { \"nested\": [1, 2, 3] },\n  \"workers\": 4,\n  \"extraString\": \"hello\"\n}\n";
        let parsed = Settings::from_json(json).expect("unknown keys must be ignored");
        assert_eq!(parsed.workers, 4);
    }

    #[test]
    fn corrupt_json_rejected() {
        assert!(Settings::from_json("").is_err());
        assert!(Settings::from_json("not json").is_err());
        assert!(Settings::from_json("{\"workers\": \"not an int\"}").is_err());
        assert!(Settings::from_json("{\"workers\": 5} trailing").is_err());
        assert!(Settings::from_json("{\"defaultConflictPolicy\": \"nonexistent\"}").is_err());
        assert!(Settings::from_json("{\"logPath\": \"embedded\\u0000nul\"}").is_err());
    }

    #[test]
    fn file_save_load_and_corrupt_recovery() {
        let temp_dir =
            PathBuf::from("target").join(format!("test-tmp-settings-{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(&temp_dir).unwrap();
        let settings_file = temp_dir.join("settings.json");
        let path_str = settings_file.to_str().unwrap();

        // 1. Missing file -> defaults
        let loaded = Settings::load_from_file(path_str).expect("missing file yields defaults");
        assert_eq!(loaded, Settings::defaults());

        // 2. Save non-default
        let mut custom = Settings::defaults();
        custom.workers = 8;
        custom.buffer_bytes = 2 * 1024 * 1024;
        custom.default_conflict_policy = ConflictPolicy::Rename;
        custom.save_to_file(path_str).expect("save must succeed");

        // 3. Load saved
        let reloaded = Settings::load_from_file(path_str).expect("load must succeed");
        assert_eq!(reloaded, custom);

        // 4. Corrupt file
        fs::write(&settings_file, b"corrupted { json").unwrap();
        let load_err = Settings::load_from_file(path_str);
        assert!(load_err.is_err());

        // 5. Backup corrupt file
        let backed_up = Settings::backup_corrupt_file(path_str);
        assert!(backed_up);
        assert!(!settings_file.exists());
        let bad_file = temp_dir.join("settings.json.bad");
        assert!(bad_file.exists());

        // 6. Test second backup gets .bad.1
        fs::write(&settings_file, b"corrupted again").unwrap();
        let backed_up2 = Settings::backup_corrupt_file(path_str);
        assert!(backed_up2);
        let bad_file1 = temp_dir.join("settings.json.bad.1");
        assert!(bad_file1.exists());

        // Cleanup
        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn non_ascii_paths_raw_utf8_round_trip() {
        let temp_dir =
            PathBuf::from("target").join(format!("test-tmp-settings-utf8-{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(&temp_dir).unwrap();

        // 1. Japanese path
        let jp_path = "C:\\テスト\\スーパーコピー\\ログ.log";
        let mut s_jp = Settings::defaults();
        s_jp.log_path = jp_path.to_owned();

        let jp_file = temp_dir.join("settings_jp.json");
        let jp_file_str = jp_file.to_str().unwrap();
        s_jp.save_to_file(jp_file_str).expect("save jp settings");

        let file_bytes = fs::read(&jp_file).expect("read jp settings file");
        let file_str = String::from_utf8(file_bytes).expect("file must be valid UTF-8");

        // Assert the JSON contains the escaped path with raw UTF-8 multibyte characters
        let jp_escaped = jp_path.replace('\\', "\\\\");
        assert!(
            file_str.contains(&jp_escaped),
            "JSON file must contain the path with raw UTF-8 characters"
        );
        assert!(file_str.contains("テスト"));
        assert!(file_str.contains("スーパーコピー"));
        assert!(file_str.contains("ログ"));
        // Assert NO \u00 escape was produced for non-ASCII characters
        assert!(
            !file_str.contains("\\u00"),
            "no \\u00 escapes should be produced for non-ASCII bytes"
        );

        let loaded_jp = Settings::load_from_file(jp_file_str).expect("load jp settings");
        assert_eq!(loaded_jp.log_path, jp_path);

        // 2. Chinese path
        let zh_path = "C:\\測試\\超級複製\\記錄檔.log";
        let mut s_zh = Settings::defaults();
        s_zh.log_path = zh_path.to_owned();

        let zh_file = temp_dir.join("settings_zh.json");
        let zh_file_str = zh_file.to_str().unwrap();
        s_zh.save_to_file(zh_file_str).expect("save zh settings");

        let zh_bytes = fs::read(&zh_file).expect("read zh settings file");
        let zh_str = String::from_utf8(zh_bytes).expect("file must be valid UTF-8");

        // Assert the JSON contains the escaped path with raw UTF-8 multibyte characters
        let zh_escaped = zh_path.replace('\\', "\\\\");
        assert!(
            zh_str.contains(&zh_escaped),
            "JSON file must contain the path with raw UTF-8 characters"
        );
        assert!(zh_str.contains("測試"));
        assert!(zh_str.contains("超級複製"));
        assert!(zh_str.contains("記錄檔"));
        // Assert NO \u00 escape was produced for non-ASCII characters
        assert!(
            !zh_str.contains("\\u00"),
            "no \\u00 escapes should be produced for non-ASCII bytes"
        );

        let loaded_zh = Settings::load_from_file(zh_file_str).expect("load zh settings");
        assert_eq!(loaded_zh.log_path, zh_path);

        // Cleanup
        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn control_and_quote_escaping_round_trip() {
        let input = "a\tb\nc\rd\"e\\f";
        let escaped = escape_json_string(input);
        assert_eq!(escaped, "\"a\\tb\\nc\\rd\\\"e\\\\f\"");

        let mut s = Settings::defaults();
        s.log_path = input.to_owned();
        let json = s.to_json();
        assert!(json.contains("\"logPath\": \"a\\tb\\nc\\rd\\\"e\\\\f\""));

        let loaded = Settings::from_json(&json).expect("must parse cleanly");
        assert_eq!(loaded.log_path, input);
    }

    #[test]
    fn transfer_preset_apply_and_detect_round_trip() {
        for preset in [
            TransferPreset::Balanced,
            TransferPreset::NvmeTurbo,
            TransferPreset::HddQuiet,
            TransferPreset::NasNetwork,
        ] {
            let mut s = Settings::defaults();
            preset.apply_to_settings(&mut s);
            assert_eq!(s.transfer_preset, preset.key());
            assert_eq!(TransferPreset::detect(&s), preset);
        }

        let mut custom = Settings::defaults();
        TransferPreset::NvmeTurbo.apply_to_settings(&mut custom);
        custom.workers = 11;
        assert_eq!(TransferPreset::detect(&custom), TransferPreset::Custom);
    }

    #[test]
    fn older_or_diff_and_run_command_json_round_trip() {
        let mut s = Settings::defaults();
        s.default_conflict_policy = ConflictPolicy::OverwriteIfOlderOrDiff;
        s.on_completion = CompletionAction::RunCommand;
        s.transfer_preset = TransferPreset::HddQuiet.key().to_owned();
        s.disk_aware_queue = true;

        let json = s.to_json();
        let loaded = Settings::from_json(&json).expect("roundtrip must parse");
        assert_eq!(
            loaded.default_conflict_policy,
            ConflictPolicy::OverwriteIfOlderOrDiff
        );
        assert_eq!(loaded.on_completion, CompletionAction::RunCommand);
        assert_eq!(loaded.transfer_preset, "hdd");
        assert!(loaded.disk_aware_queue);
    }
}
