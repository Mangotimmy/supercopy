//! Direct2D 1.0 + DirectWrite renderer and view-model types ??port of `src/ui/Renderer.h` and
//! `src/ui/Renderer.cpp`.
//!
//! The renderer is deliberately thin and pure: it consumes a [`UiModel`] snapshot and a lazy
//! [`RowSource`], never the engine. Only the progress fill animates (150 ms, disabled by reduced
//! motion); all other interactive colors snap (design contract 2.7/3).
//!
//! Rendering uses Direct2D 1.0 and DirectWrite only: no D2D 1.1 effects, no blur, no images or
//! glyph fonts. Every color, size, spacing, radius, stroke and elevation comes from
//! [`crate::ui::theme`]; every rectangle comes from [`crate::ui::layout`].

#![allow(dead_code)]

use windows::core::{Interface, HRESULT, PCWSTR};
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Foundation::{
    GetLastError, BOOL, D2DERR_RECREATE_TARGET, E_FAIL, E_POINTER, HWND, POINT, RECT, S_FALSE, S_OK,
};
use windows::Win32::Graphics::Direct2D::Common::{D2D_POINT_2F, D2D_RECT_F, D2D_SIZE_U};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap, ID2D1Factory, ID2D1HwndRenderTarget, ID2D1RenderTarget,
    ID2D1SolidColorBrush, ID2D1StrokeStyle, D2D1_ANTIALIAS_MODE_ALIASED,
    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_CAP_STYLE_ROUND, D2D1_DASH_STYLE_CUSTOM,
    D2D1_DASH_STYLE_SOLID, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_LINE_JOIN_ROUND,
    D2D1_PRESENT_OPTIONS_IMMEDIATELY, D2D1_RENDER_TARGET_PROPERTIES, D2D1_ROUNDED_RECT,
    D2D1_STROKE_STYLE_PROPERTIES,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteFontCollection, IDWriteInlineObject,
    IDWriteTextFormat, IDWriteTypography, DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_FEATURE,
    DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_LINE_SPACING_METHOD_UNIFORM, DWRITE_MEASURING_MODE_NATURAL,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING,
    DWRITE_TEXT_METRICS, DWRITE_TEXT_RANGE, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER,
    DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP,
};
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;

use crate::ui::layout::{self, Layout, UiHit};
use crate::ui::theme::{self, ColorToken};

// ---------------------------------------------------------------------------------------------
// Public view-model enums (design contract 9.1)
// ---------------------------------------------------------------------------------------------

/// Theme selection (port of `ThemeMode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeMode {
    /// Follow Windows system light/dark theme preference.
    #[default]
    System,
    /// The shipped light palette.
    Light,
    /// Shipped dark palette.
    Dark,
}

/// Button visual kind (port of `ButtonKind`, contract 3.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ButtonKind {
    /// Filled accent button.
    #[default]
    Primary,
    /// Outlined secondary button.
    Secondary,
    /// Text-only tertiary button.
    Tertiary,
    /// Filled danger button.
    Danger,
}

/// Interactive state (port of `UiState`). `Focused` is reserved: the renderer draws the focus
/// ring in addition to the rest/hover/pressed/disabled visual (contract 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UiState {
    /// Resting.
    #[default]
    Rest,
    /// Hovered.
    Hover,
    /// Pressed.
    Pressed,
    /// Disabled.
    Disabled,
    /// Keyboard focused (reserved; focus is painted by the dedicated rings).
    Focused,
}

/// Glyph drawn inside a self-drawn caption button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CaptionGlyph {
    /// Hamburger (collapses/expands the sidebar).
    Menu,
    /// Three dots (`⋯`): the application menu.
    Overflow,
    /// One horizontal bar.
    Minimize,
    /// Hollow square.
    Maximize,
    /// Two offset hollow squares.
    Restore,
    /// Cross.
    Close,
}

/// One view-model row supplied lazily so the renderer only formats visible rows.
#[derive(Debug, Clone, PartialEq)]
pub struct RowView {
    /// Display name (usually the file name).
    pub name: String,
    /// State text ("Copying", "Done", ...).
    pub status: String,
    /// Coarse progress `0.0..=1.0`; negative means "no progress cell".
    pub progress: f32,
    /// Directory glyph flag.
    pub is_directory: bool,
    /// Selected row flag.
    pub selected: bool,
    /// Size text ("1.2 GB"); empty means the renderer draws an em dash.
    pub size_text: String,
    /// Progress text ("42%"); empty means the renderer formats `progress`.
    pub progress_text: String,
    /// Full path for tooltips/accessibility (optional).
    pub full_path: String,
}

impl Default for RowView {
    fn default() -> Self {
        Self {
            name: String::new(),
            status: String::new(),
            progress: -1.0,
            is_directory: false,
            selected: false,
            size_text: String::new(),
            progress_text: String::new(),
            full_path: String::new(),
        }
    }
}

/// Lazy row provider (port of `IRowSource`). The virtualized list asks only for visible rows.
pub trait RowSource {
    /// Fills `out` with the row at `index` (`0`-based absolute index).
    fn get_row(&self, index: usize, out: &mut RowView);
}

/// Everything the renderer needs to draw one frame (pure data, no engine access).
/// In-window Windows 11 Fluent `ContentDialog` modal overlays (no legacy Win32 title bar).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FluentModalKind {
    #[default]
    None,
    ShareCodeShow,
    DirectCodeShow,
    /// Fluent modal prompting for a 6-digit PIN + "Remember this PC" when clicking a discovered PC.
    DirectPinEnter,
    ShareCodeEnter,
    /// A share code was detected on the clipboard; ask before connecting.
    ShareCodeDetected,
    SpeedLimit,
    About,
    LanIncomingOffer,
    ConfirmTransfer,
    /// Modern Win11 ContentDialog for Exclude Files / Exclude Folders pattern lists.
    ListEditor,
    /// Modern Win11 ContentDialog for selecting an SMB share on a discovered host.
    SmbSharePicker,
    /// Modern Win11 ContentDialog for Job Management & Windows Task Scheduler.
    JobManager,
    /// Compact Win11 ContentDialog for Quick Mount (URL bar + 4 minimal fields + saved chips).
    QuickMount,
    /// Modern Win11 ContentDialog for Phone Web Remote (LAN QR + PIN + Copy/Stop/Close).
    PhoneWebRemote,
    /// Modern Win11 ContentDialog for Daily / Frequent & Recent Folder Paths (`Ctrl+R`).
    QuickFolders,
    /// Fluent ContentDialog for Android Quick Share QR Pairing (`quickshare.google/qrcode#key=...`).
    QuickShareQr,
    /// Fluent ContentDialog for Google Account OAuth 2.0 & Google Drive Bidirectional Transfer.
    GoogleAccount,
    /// Fluent ContentDialog for Windows Diagnostics & Troubleshooter (render, network/SMB, config, crash/hang logs).
    DiagnosticsTroubleshooter,
    /// Fluent ContentDialog displaying grouped keyboard shortcuts (`Ctrl+/`).
    ShortcutsHelp,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct P2pFallbackHintView {
    pub visible: bool,
    pub detail: String,
    pub expanded: bool,
    pub dismiss_session: bool,
    /// Up to 4 quick-switch actions: `(localized_label, action_code)`.
    pub actions: Vec<(String, u8)>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct SnackbarView {
    pub visible: bool,
    pub message: String,
    pub action_label: String,
    pub is_error: bool,
    pub progress01: f32,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct RecoveryBannerView {
    pub visible: bool,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ModalDiagnosticsView {
    pub running: bool,
    pub items: Vec<crate::platform::troubleshooter::DiagnosticCheckItem>,
    pub incident_logs: Vec<String>,
    pub selected_log: usize,
    pub log_preview: String,
    pub status_line: String,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ModalQuickShareQrView {
    pub url: String,
    pub qr: Option<crate::net_transfer::http_fallback::QrMatrix>,
    pub copied: bool,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ModalGoogleAccountView {
    pub signed_in: bool,
    pub client_configured: bool,
    pub signing_in: bool,
    pub loading_files: bool,
    pub email: String,
    pub name: String,
    pub folder_name: String,
    pub status: String,
    pub files: Vec<crate::net_transfer::google_drive::DriveFileEntry>,
    pub selected: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ModalQuickFoldersView {
    /// 0 = Daily / Frequent, 1 = Recent
    pub tab: u8,
    pub entries: Vec<crate::platform::recent_folders::FolderUsageEntry>,
    pub selected: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ModalPhoneRemoteView {
    pub url: String,
    pub ios_url: String,
    pub pin: String,
    pub qr: Option<crate::net_transfer::http_fallback::QrMatrix>,
    pub ios_qr: Option<crate::net_transfer::http_fallback::QrMatrix>,
    /// `0` = Web Drop QR, `1` = iPhone Share Sheet Shortcut setup QR.
    pub qr_tab: u8,
    pub copied: bool,
    pub clients: Vec<crate::net_transfer::web_remote::WebRemoteClientInfo>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ModalListEditorView {
    pub title: String,
    pub is_folder: bool,
    pub items: Vec<String>,
    pub selected: Option<usize>,
    pub input: String,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ModalSmbPickerView {
    pub host: String,
    pub shares: Vec<String>,
    pub selected: usize,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ModalJobManagerView {
    pub jobs: Vec<crate::platform::jobs::JobDefinition>,
    pub selected: Option<usize>,
    pub name: String,
    pub source: String,
    pub dest: String,
    pub mode_label: String,
    pub schedule: String,
    pub time_picker_open: bool,
    pub scheduled_tasks: Vec<String>,
    pub selected_task: Option<usize>,
    pub active_field: usize,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ModalQuickMountView {
    pub url: String,
    pub protocol_label: String,
    pub host: String,
    pub username: String,
    pub password_masked: String,
    pub show_password: bool,
    pub active_field: usize,
    pub saved_mounts: Vec<(String, String, String)>,
    pub error: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UiModel {
    /// Destination text.
    pub destination: String,
    /// Selection summary (legacy status strip).
    pub selection_text: String,
    /// Status line (legacy).
    pub status_text: String,
    /// Speed text.
    pub speed_text: String,
    /// ETA text.
    pub eta_text: String,
    /// State line.
    pub state_text: String,

    /// Number of items in the list.
    pub item_count: usize,
    /// Total bytes.
    pub total_bytes: u64,
    /// Overall progress `0.0..=1.0`.
    pub progress01: f32,
    /// Current file progress `0.0..=1.0`.
    pub file_progress01: f32,

    /// A run is active.
    pub running: bool,
    /// A run is paused.
    pub paused: bool,
    /// Legacy advanced panel open.
    pub advanced_open: bool,
    /// Legacy advanced panel enabled.
    pub advanced_enabled: bool,

    /// Number of list rows.
    pub row_count: usize,
    /// First visible row offset.
    pub scroll_offset: i32,

    /// Add Files/Add Folder enabled.
    pub can_add: bool,
    /// Remove enabled.
    pub can_remove: bool,
    /// Clear enabled.
    pub can_clear: bool,
    /// Browse enabled.
    pub can_browse: bool,
    /// Copy/Move enabled.
    pub can_start: bool,
    /// Pause enabled.
    pub can_pause: bool,
    /// Resume enabled.
    pub can_resume: bool,
    /// Cancel enabled.
    pub can_cancel: bool,

    /// Verify checkbox checked.
    pub has_verify: bool,
    /// Timestamps checkbox checked.
    pub has_timestamps: bool,
    /// Attributes checkbox checked.
    pub has_attributes: bool,
    /// ACL checkbox checked.
    pub has_acl: bool,
    /// Conflict policy index (`0` overwrite, `1` skip, `2` rename).
    pub policy_index: i32,
    /// Worker count (`0` = auto).
    pub workers: i32,

    // ---- Design-contract additions (02-design-system.md 9.2), all defaulted ----
    /// Source summary line 1.
    pub source_summary: String,
    /// Source summary line 2 (empty in compact layout).
    pub source_hint: String,
    /// Destination cue banner text.
    pub destination_hint: String,
    /// Command-row right-hand selection summary.
    pub selection_summary: String,
    /// Status detail line.
    pub progress_detail: String,
    /// Empty-state title.
    pub empty_title: String,
    /// Empty-state body.
    pub empty_body: String,
    /// Active theme.
    pub theme: ThemeMode,
    /// Reduced-motion setting.
    pub reduced_motion: bool,
    /// System high contrast active.
    pub high_contrast: bool,
    /// Hovered region.
    pub hovered: UiHit,
    /// Keyboard-focused region.
    pub focused: UiHit,
    /// Draw focus rings.
    pub focus_visible: bool,
    /// Destination text is valid.
    pub destination_valid: bool,
    /// Destination field accepts input (false while running).
    pub destination_enabled: bool,

    // ---- Additive interaction/outcome detail the renderer needs to paint states ----
    /// Pressed region.
    pub pressed: UiHit,
    /// Absolute hovered row (`-1` = none).
    pub hovered_row: i32,
    /// Absolute focused row (`-1` = none).
    pub focused_row: i32,
    /// Transfer mode index (`0` copy, `1` move).
    pub mode_index: i32,
    /// Active transfer mode display label (e.g. "Sync (Size/Date)").
    pub transfer_mode_label: String,
    /// Terminal Failed state (progress fill danger).
    pub failed: bool,
    /// Terminal Cancelled state (progress fill warning).
    pub cancelled: bool,
    /// DeleteAll mode active.
    pub is_delete: bool,
    /// VerifyOnly mode active.
    pub is_verify: bool,
    /// Sync mode active.
    pub is_sync: bool,
    /// Move mode active (MoveOverwrite or MoveNoOverwrite).
    pub is_move_mode: bool,
    /// Swap source and destination enabled.
    pub can_swap: bool,
    // Fluent shell model. Every field is filled from real engine/queue/settings state by
    // `MainWindow`; the renderer never invents a value it was not given.
    /// Startup loading layer is showing.
    pub is_loading: bool,
    /// Spinner rotation in radians.
    pub loading_angle: f32,
    /// `0` = Transfers, `1` = History.
    pub sidebar_tab: u8,
    /// Jobs page rows + selected row.
    pub jobs: Vec<JobRowModel>,
    pub jobs_selected: usize,
    /// Live text of the search box.
    pub search_query: String,
    pub search_edit_visible: bool,
    pub search_open: bool,
    pub search_selected: i32,
    pub search_hits: Vec<crate::ui::search::SearchHit>,
    /// The composer page (source list, destination, options) is open.
    pub composer_open: bool,
    /// There is at least one transfer entry to show in the active card.
    pub active_visible: bool,
    /// Whether the active card item is a directory.
    pub active_is_dir: bool,
    pub active_name: String,
    pub active_items_text: String,
    pub active_source_path: String,
    pub active_dest_path: String,
    /// Whole percent, 0..100.
    pub active_percent: i32,
    /// "11.9 GB of 18.6 GB"-style line, already formatted.
    pub active_detail_text: String,
    /// "About 2 minutes remaining"-style line, already formatted.
    pub active_eta_text: String,
    pub active_speed_text: String,
    pub active_remaining_text: String,
    pub active_current_label: String,
    pub active_file_text: String,
    pub active_failed_count: usize,
    pub active_status: crate::core::types::JobStatus,
    pub active_error_reason: String,
    pub active_error_hint: String,
    pub active_error_expanded: bool,
    /// Rolling transfer-speed history for the sparkline (bytes per second).
    pub speed_samples: Vec<f32>,
    /// Pending entries, in queue order.
    pub queue_rows: Vec<FluentQueueRow>,
    /// Real volumes for the sidebar.
    pub devices: Vec<FluentDevice>,
    pub mounts: Vec<crate::ui::mounts::FluentMount>,
    pub mount_scroll: usize,
    pub browser_title: String,
    pub browser_subtitle: String,
    pub browser_path: String,
    pub browser_entries: std::sync::Arc<Vec<crate::core::browser::BrowserEntry>>,
    pub browser_scroll: usize,
    pub browser_selected: i32,
    pub browser_selected_set: std::sync::Arc<std::collections::HashSet<usize>>,
    pub browser_sort_col: u8,
    pub browser_sort_asc: bool,
    pub browser_loading: bool,
    pub browser_error: String,
    pub browser_truncated: bool,
    pub browser_can_up: bool,
    pub browser_disabled_reason: Option<String>,
    pub drive_title: String,
    /// First line of the storage card ("215.6 GB 可用").
    pub drive_detail: String,
    /// Second line of the storage card ("共 1767.0 GB").
    pub drive_total: String,
    /// Used fraction of the selected drive, 0..1.
    pub drive_used01: f32,
    pub drive_visible: bool,
    /// Transfers finished during this session.
    pub history_rows: Vec<FluentHistoryRow>,
    pub active_count: u32,
    pub queued_count: u32,
    /// Empty string when no speed limit is configured.
    pub speed_limit_text: String,
    /// Selection summary shown in footer left when idle and items are selected.
    pub footer_selection_text: String,
    /// Dual-pane file browser state and pane view-models.
    pub browser_dual_pane: bool,
    pub browser_panes: [BrowserPaneModel; 2],
    pub browser_dest_text: String,
    pub browser_drag_active: bool,
    pub browser_drag_label: String,
    pub browser_drag_pos: D2D_POINT_2F,
    pub browser_drag_target_pane: Option<usize>,
    pub browser_drag_target_tab: Option<u8>,
    pub show_hidden_files: bool,
    pub empty_drop_hover: bool,
    pub browser_splitter_dragging: bool,
    /// The window is maximised, so the middle caption button offers Restore.
    pub window_maximized: bool,
    /// Application name and edition brand ("SuperCopy" or "SuperCopy Pro").
    pub app_title: String,
    /// Global bottom console log drawer state.
    pub console_open: bool,
    pub console_lines: std::sync::Arc<Vec<String>>,
    pub console_scroll: usize,
    /// Integrated Direct2D Remote Sites workspace state (`TAB_REMOTE_SITES = 4`).
    pub remote_sites: RemoteSitesViewModel,
    /// Integrated Direct2D LAN P2P Transfer workspace state (`TAB_LAN_TRANSFER = 5`).
    pub lan: LanTransferViewModel,
    /// Continuous 0.0..1.0 animation phase for active transfer flying-file & shimmer effects.
    pub transfer_anim_phase: f32,
    /// Active special-month seasonal theme (if selected and unlocked in the current month).
    pub seasonal_theme: Option<theme::SeasonalTheme>,
    /// Continuous animation phase (seconds) for seasonal ambient backdrop effects.
    pub seasonal_anim_phase: f32,
    pub seasonal_ambient: Vec<crate::ui::seasonal_decor::AmbientParticle>,
    pub seasonal_bursts: Vec<crate::ui::seasonal_decor::BurstParticle>,
    pub centerpiece_pose: crate::ui::seasonal_decor::CenterpieceRenderPose,
    pub empty_clipboard_count: usize,
    pub nav_pill_y: f32,
    pub page_anim_t: f32,
    pub cursor_x: f32,
    pub cursor_y: f32,
    pub cursor_inside: bool,
    pub onboarding_open: bool,
    pub onboarding_step: usize,
    pub onboarding_spotlight: D2D_RECT_F,
    pub onboarding_pulse_phase: f32,
    pub onboarding_hover: u8,
    pub onboarding_pressed: u8,
    pub live_girl_active: bool,
    pub live_puppet_source: Option<crate::ui::puppet::PuppetSource>,
    pub live_girl_phase: f32,
    pub live_girl_cursor: (f32, f32),
    pub live_girl_transfer_t: f32,
    pub live_girl_complete_t: f32,
    pub live_girl_reduced_motion: bool,
    pub live_girl_freeze: bool,
    pub sidebar_devices_scroll: usize,
    pub modal_kind: FluentModalKind,
    pub modal_anim_t: f32,
    pub modal_share_code: String,
    pub modal_direct_status: String,
    pub modal_direct_pin_peer: String,
    pub modal_direct_pin_remember: bool,
    pub modal_share_meta: String,
    pub modal_share_status: String,
    pub modal_share_copied: bool,
    pub modal_hotspot_password: String,
    pub modal_hotspot_pw_copied: bool,
    pub modal_hotspot_mobile_qr: Option<crate::net_transfer::http_fallback::QrMatrix>,
    /// `0` = Wi-Fi Join QR, `1` = Hotspot Mobile Drop / iOS Shortcut QR.
    pub modal_hotspot_qr_tab: u8,
    pub modal_share_qr: Option<crate::net_transfer::http_fallback::QrMatrix>,
    /// Browser URL encoded in the QR (empty when no browser-reachable URL exists).
    pub modal_share_url: String,
    /// `true` when that URL only works from the same LAN/VPN.
    pub modal_share_url_private: bool,
    pub modal_share_url_copied: bool,
    pub modal_share_skip_cache: bool,
    pub modal_share_clipboard_sync: bool,
    pub modal_share_visitors: Vec<crate::net_transfer::http_fallback::ShareVisitorInfo>,
    pub modal_input_text: String,
    pub modal_input_error: String,
    pub modal_speed_mb: u32,
    pub modal_focused_btn: usize,
    pub modal_about_specs: Vec<(String, String)>,
    pub modal_about_copied: bool,
    pub modal_confirm_prompt: String,
    pub active_graph_expanded: bool,
    pub use_windows_file_icons: bool,
    pub show_transfer_arrival_effect: bool,
    pub selected_history_row: i32,
    pub modal_offer_sender: String,
    pub modal_offer_ip: String,
    pub modal_offer_pin: String,
    pub modal_offer_files: Vec<(String, String)>,
    pub modal_offer_dir: String,
    pub modal_offer_count: usize,
    pub modal_offer_bytes: u64,
    /// First visible row index in the Fluent pending queue card.
    pub queue_scroll: usize,
    /// True while the broom + airflow clear animation is sweeping across the file list.
    pub clear_anim_active: bool,
    /// Normalized progress `0.0..=1.0` of the broom clear sweep.
    pub clear_anim_t: f32,
    /// Snapshot of recently removed rows sliding out to the right.
    pub removing_rows: Vec<RemovingRowAnim>,
    /// True while the broom + airflow clear animation is sweeping across the History card.
    pub history_clear_anim_active: bool,
    /// Normalized progress `0.0..=1.0` of the History broom clear sweep.
    pub history_clear_anim_t: f32,
    /// Bulk clear mode (`0`=all, `1`=done, `2`=failed) or `255` for single-item remove sweep.
    pub history_clear_mode: u8,
    /// Subtle green completion glow intensity `0.0..=1.0` after a transfer completes.
    pub completion_flash_t: f32,
    /// Snapshot of recently removed history rows sliding out to the right.
    pub history_removing_rows: Vec<RemovingRowAnim>,
    /// When true, renders the live Developer Mode HUD (API, render target, compute, DPI, frame ms).
    pub developer_mode: bool,
    /// App-drawn glass transparency (translucent sidebar/top bar + soft backdrop).
    pub window_glass: bool,
    /// Liquid-glass intensity 0..1 (blur, tint, rim light).
    pub glass_strength: f32,
    /// Fine-grained HyperGlass parameters (blur, tint, refraction, saturation, surface opacity).
    pub glass_params: crate::ui::background::GlassParams,
    /// Active backdrop material ("solid" | "mica" | "mica_alt" | "acrylic" | "liquid_glass").
    pub backdrop_material: String,
    /// Optional user-dragged top-left DIP position for the Developer Mode HUD.
    pub hud_pos: Option<(f32, f32)>,
    /// True when the indented `└ New Transfer` sub-item is expanded under Transfers.
    pub sidebar_transfers_sub_visible: bool,
    /// Non-empty peer name when the indented `└ <Peer>` sub-item is expanded under LAN Transfer.
    pub sidebar_lan_sub_label: String,
    /// True when the dedicated connected-peer Drop File Area sub-page is active on the LAN tab.
    pub lan_peer_drop_page_open: bool,
    /// Pure Direct2D SwapChain1 Settings view snapshot (active when `sidebar_tab == 2`).
    pub settings_view: crate::ui::settings_view::SettingsViewSnapshot,
    pub modal_list_editor: ModalListEditorView,
    pub modal_smb_picker: ModalSmbPickerView,
    pub modal_job_manager: ModalJobManagerView,
    pub modal_quick_mount: ModalQuickMountView,
    pub modal_phone_remote: ModalPhoneRemoteView,
    pub modal_quick_folders: ModalQuickFoldersView,
    pub modal_qs_qr: ModalQuickShareQrView,
    pub modal_google_account: ModalGoogleAccountView,
    pub modal_diagnostics: ModalDiagnosticsView,
    pub p2p_hint: P2pFallbackHintView,
    pub snackbar: SnackbarView,
    pub recovery_banner: RecoveryBannerView,
    pub theme_popover_open: bool,
    pub visible_seasonal_themes: Vec<theme::SeasonalTheme>,
    pub seasonal_easter_egg_unlocked: bool,
    pub title_accessory_theme: Option<theme::SeasonalTheme>,
    pub title_hat_wiggle_t: f32,
    pub title_hat_bounce_t: f32,
    pub seasonal_decorations_enabled: bool,
    pub seasonal_backdrop_enabled: bool,
    pub mini_mode: bool,
    pub history_filter: u8,
    pub recent_dest_chips: Vec<String>,
    pub home_stats_today: u32,
    pub home_stats_bytes_text: String,
    pub home_stats_peak_text: String,
    pub browser_inspector_open: bool,
    pub browser_inspector_title: String,
    pub browser_inspector_meta: String,
    pub browser_inspector_preview: String,
    pub browser_inspector_hash: String,
    pub runway_text: String,
    pub runway_used01: f32,
    pub runway_transfer01: f32,
    pub runway_insufficient: bool,
    pub bottleneck_label: String,
}

/// Visual snapshot of a removed file row animating out to the right.
#[derive(Debug, Clone, PartialEq)]
pub struct RemovingRowAnim {
    pub name: String,
    pub size_text: String,
    pub is_directory: bool,
    pub visual_row: i32,
    pub t: f32,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct RemoteSiteRowModel {
    pub title: String,
    pub subtitle: String,
    pub protocol_badge: String,
    pub selected: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RemoteSitesViewModel {
    pub rows: Vec<RemoteSiteRowModel>,
    pub selected_index: i32,
    pub active_tab: u8,
    pub protocol: String,
    pub protocol_label: String,
    pub passive: bool,
    pub accept_untrusted: bool,
    pub anonymous: bool,
    pub unc_custom_auth: bool,
    pub show_password: bool,
    pub keepalive_enabled: bool,
    pub ip_version_label: String,
    pub min_tls_label: String,
    pub max_tls_label: String,
    pub reuse_tls_session: bool,
    pub host_key_label: String,
    pub use_user_known_hosts: bool,
    pub charset_label: String,
    pub cache_directory: bool,
    pub transfer_mode_label: String,
    pub buffer_size_label: String,
    pub status_text: String,
    pub status_recovery: crate::core::remote::error::RecoveryHint,
    pub testing: bool,
    pub pro_active: bool,
    pub smb_scanning: bool,
    pub smb_hosts: Vec<(String, String, u16)>,
    /// Current text values of the 8 Site Manager inputs `[name, host, port, user, pass, path, timeout, keepalive]`.
    pub field_texts: [String; 8],
    /// Index (`0..8`) of the Site Manager input whose native `EDIT` HWND is actively focused, if any.
    pub focused_field: Option<u8>,
    /// Live mount-path suggestions `(path, badge_label)` shown under `site_field_path`.
    pub path_suggestions: Vec<(String, String)>,
    pub path_suggest_selected: usize,
    pub path_suggest_open: bool,
    /// Optional autocorrect feedback line (`"Auto-corrected UNC path: ..."`).
    pub autocorrect_notice: Option<String>,
}

impl Default for RemoteSitesViewModel {
    fn default() -> Self {
        Self {
            rows: Vec::new(),
            selected_index: -1,
            active_tab: 0,
            protocol: "ftp".to_string(),
            protocol_label: String::new(),
            passive: true,
            accept_untrusted: false,
            anonymous: false,
            unc_custom_auth: false,
            show_password: false,
            keepalive_enabled: false,
            ip_version_label: String::new(),
            min_tls_label: String::new(),
            max_tls_label: String::new(),
            reuse_tls_session: true,
            host_key_label: String::new(),
            use_user_known_hosts: true,
            charset_label: String::new(),
            cache_directory: true,
            transfer_mode_label: String::new(),
            buffer_size_label: String::new(),
            status_text: String::new(),
            status_recovery: crate::core::remote::error::RecoveryHint::None,
            testing: false,
            pro_active: false,
            smb_scanning: false,
            smb_hosts: Vec::new(),
            field_texts: Default::default(),
            focused_field: None,
            path_suggestions: Vec::new(),
            path_suggest_selected: 0,
            path_suggest_open: false,
            autocorrect_notice: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum P2pPhase {
    #[default]
    Idle,
    WaitingForCode,
    Transferring,
    Completed,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LanFileState {
    #[default]
    Waiting,
    Transferring,
    Done,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct LanFileRow {
    pub name: String,
    pub size_text: String,
    pub progress01: f32,
    pub state: LanFileState,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct LanSummaryView {
    pub success: bool,
    pub files_text: String,
    pub bytes_text: String,
    pub duration_text: String,
    pub speed_text: String,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct LanTargetProgress {
    pub label: String,
    pub progress01: f32,
    pub files_done: u32,
    pub files_total: u32,
    pub failed: bool,
    pub bytes_done: u64,
    pub total_bytes: u64,
    pub bytes_per_sec: f64,
    pub eta_seconds: u64,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct LanPeerRowModel {
    pub hostname: String,
    pub ip: String,
    pub port: u16,
    pub trusted: bool,
    pub selected: bool,
    /// Checked for a multi-device send.
    pub checked: bool,
    /// Short protocol capsule label (`"Quick Share"`, `"LocalSend"`, `"SuperCopy"`).
    pub protocol_badge: String,
    /// `0` = SuperCopy LAN, `1` = Android Quick Share, `2` = LocalSend v2.
    pub protocol_kind: u8,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct LanOfferViewModel {
    pub active: bool,
    pub sender_hostname: String,
    pub sender_ip: String,
    pub file_count: usize,
    pub total_bytes_text: String,
    pub pin: String,
}

/// Active mode tab inside the right-hand card of the LAN Transfer page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LanRightTab {
    #[default]
    Send,
    Receive,
}

/// One row of the Jobs page (name, what it copies, schedule state).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JobRowModel {
    pub name: String,
    pub detail: String,
    pub schedule: String,
    pub running: bool,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct LanTransferViewModel {
    pub direct_label: String,
    pub direct_badge: String,
    pub direct_session: bool,
    pub refresh_phase: f32,
    pub refresh_feedback: String,
    pub wan_session: bool,
    pub direct_available: bool,
    pub hotspot_session: bool,
    pub mobile_share_active: bool,
    pub mobile_quick_save: bool,
    pub official_quick_share_running: bool,
    pub google_signed_in: bool,
    pub mobile_banner_text: String,
    pub mobile_banner_alpha: f32,
    pub local_ips_text: String,
    pub active_port: u16,
    pub firewall_ok: bool,
    pub firewall_status_text: String,
    pub peers: Vec<LanPeerRowModel>,
    pub selected_peer: i32,
    pub queued_files: Vec<(String, String, bool)>,
    pub queued_summary: String,
    pub receive_dir: String,
    pub incoming_offer: LanOfferViewModel,
    pub transfer_active: bool,
    pub transfer_title: String,
    pub transfer_progress01: f32,
    pub transfer_speed_text: String,
    pub transfer_eta_text: String,
    pub transfer_status_text: String,
    pub sha256_verified: bool,
    pub has_resume_scpart: bool,
    pub transport_mode: String,
    pub transport_mode_label: String,
    /// Actual negotiated transport mode while connected (`Some("duplex" | "udp" | "tcp")`), or `None` when idle.
    pub active_transport_mode: Option<String>,
    /// True when the active LAN or WAN session confirmed full-duplex bidirectional send-back.
    pub duplex_negotiated: bool,
    /// Active segmented tab on the right panel (`Send` vs `Receive`).
    pub active_right_tab: LanRightTab,
    /// True while OS files are being dragged over the LAN dropzone.
    pub drag_over: bool,
    /// A persistent share-code receive session is running ("enter code" becomes "stop").
    pub share_recv_active: bool,
    /// A persistent share-code send session is running ("share code" becomes "stop sharing").
    pub share_send_active: bool,
    /// P2P page phase (Idle / WaitingForCode / Transferring / Completed / Error).
    pub phase: P2pPhase,
    /// Per-file rows shown while transferring and in the completion card.
    pub file_rows: Vec<LanFileRow>,
    pub activity: (String, String, Vec<LanFileRow>),
    /// One compact row per destination during a concurrent multi-device send.
    pub target_rows: Vec<LanTargetProgress>,
    /// Completion summary (files, bytes, duration, average speed).
    pub completed_summary: Option<LanSummaryView>,
    /// Live PC→PC panel shown after the peer connects/accepts.
    pub p2p_live: bool,
    pub p2p_local_name: String,
    pub p2p_peer_name: String,
    pub p2p_payload_is_dir: bool,
    pub p2p_current_item: String,
    pub p2p_incoming: bool,
    /// Live preview of files the connected peer has staged in its queue: `(name, size_text, is_dir)`.
    pub peer_staged_files: Vec<(String, String, bool)>,
    /// Files received during the active P2P session: `(name, size_text, is_dir)`.
    pub recent_received_files: Vec<(String, String, bool)>,

}

/// View-model snapshot for one pane of the File Browser (Single-Pane uses pane `0`).
#[derive(Debug, Clone, PartialEq)]
pub struct BrowserPaneModel {
    pub title: String,
    pub subtitle: String,
    pub drive_label: String,
    pub path: String,
    pub crumbs: Vec<(String, String)>,
    pub entries: std::sync::Arc<Vec<crate::core::browser::BrowserEntry>>,
    pub total_entry_count: usize,
    pub scroll: usize,
    pub selected: i32,
    pub selected_set: std::sync::Arc<std::collections::HashSet<usize>>,
    pub sort_col: u8,
    pub sort_asc: bool,
    pub loading: bool,
    pub error: String,
    pub truncated: bool,
    pub can_go_up: bool,
    pub disabled_reason: Option<String>,
    pub path_editing: bool,
    pub filter_open: bool,
    pub filter_query: String,
    pub is_active: bool,
}

impl Default for BrowserPaneModel {
    fn default() -> Self {
        Self {
            title: String::new(),
            subtitle: String::new(),
            drive_label: String::new(),
            path: String::new(),
            crumbs: Vec::new(),
            entries: std::sync::Arc::new(Vec::new()),
            total_entry_count: 0,
            scroll: 0,
            selected: -1,
            selected_set: std::sync::Arc::new(std::collections::HashSet::new()),
            sort_col: 0,
            sort_asc: true,
            loading: false,
            error: String::new(),
            truncated: false,
            can_go_up: false,
            disabled_reason: None,
            path_editing: false,
            filter_open: false,
            filter_query: String::new(),
            is_active: false,
        }
    }
}

/// One queued entry in the Fluent queue section.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FluentQueueRow {
    /// Entry name (leaf file or folder name).
    pub name: String,
    /// "248 files · C:\Users\…"-style context line.
    pub detail: String,
    /// Formatted size.
    pub size_text: String,
    /// Localized state word.
    pub status: String,
    /// True when checksum verification succeeded for this entry.
    pub verified: bool,
    /// True when this entry is a directory.
    pub is_dir: bool,
    /// Full local source path (used to extract real Explorer `.exe`/`.lnk` icons).
    pub source_path: String,
}

/// One volume in the Fluent sidebar.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FluentDevice {
    pub title: String,
    pub subtitle: String,
    pub selected: bool,
    pub used01: f32,
    pub capacity_text: String,
    pub has_capacity: bool,
    pub is_removable: bool,
}

/// One finished transfer on the History page.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FluentHistoryRow {
    pub name: String,
    pub detail: String,
    pub size_text: String,
    pub status: String,
    pub verified: bool,
    pub target_path: String,
}

/// Truncates a filename in the middle while preserving its file extension (e.g. `IMG_5664...e.HEIC`).
pub fn middle_truncate_preserving_ext(name: &str, max_chars: usize) -> String {
    let chars: Vec<char> = name.chars().collect();
    if chars.len() <= max_chars || max_chars == 0 {
        return name.to_owned();
    }
    if max_chars <= 4 {
        return chars[..max_chars].iter().collect();
    }
    let ext_char_count = name
        .rfind('.')
        .filter(|&dot| {
            dot > 0
                && dot + 1 < name.len()
                && !name[dot..].contains(['/', '\\'])
                && name[dot..].chars().count() <= 8
        })
        .map(|dot| name[dot..].chars().count());

    let (head_len, tail_len) = match ext_char_count {
        Some(ext_chars) if max_chars >= ext_chars + 5 => {
            let tail = ext_chars + 1;
            let head = max_chars - 3 - tail;
            (head, tail)
        }
        _ => {
            let avail = max_chars - 3;
            let head = avail.div_ceil(2);
            (head, avail - head)
        }
    };

    let head: String = chars[..head_len].iter().collect();
    let tail: String = chars[chars.len() - tail_len..].iter().collect();
    format!("{head}...{tail}")
}

impl Default for UiModel {
    /// Matches the C++ default member initializers of `struct UiModel`: only the advanced panel,
    /// timestamps/attributes checkboxes, destination validity and editability default to `true`.
    fn default() -> Self {
        Self {
            destination: String::new(),
            selection_text: String::new(),
            glass_strength: 0.55,
            glass_params: crate::ui::background::glass_params(0.55),
            backdrop_material: "liquid_glass".to_owned(),
            status_text: String::new(),
            speed_text: String::new(),
            eta_text: String::new(),
            state_text: String::new(),
            item_count: 0,
            total_bytes: 0,
            progress01: 0.0,
            file_progress01: 0.0,
            running: false,
            paused: false,
            advanced_open: false,
            advanced_enabled: true,
            row_count: 0,
            scroll_offset: 0,
            can_add: false,
            can_remove: false,
            can_clear: false,
            can_browse: false,
            can_start: false,
            can_pause: false,
            can_resume: false,
            can_cancel: false,
            has_verify: false,
            has_timestamps: true,
            has_attributes: true,
            has_acl: false,
            policy_index: 0,
            workers: 0,
            source_summary: String::new(),
            source_hint: String::new(),
            destination_hint: String::new(),
            selection_summary: String::new(),
            progress_detail: String::new(),
            empty_title: String::new(),
            empty_body: String::new(),
            theme: ThemeMode::Light,
            reduced_motion: false,
            high_contrast: false,
            hovered: UiHit::None,
            focused: UiHit::None,
            focus_visible: false,
            destination_valid: true,
            destination_enabled: true,
            pressed: UiHit::None,
            hovered_row: -1,
            focused_row: -1,
            mode_index: 0,
            transfer_mode_label: String::new(),
            failed: false,
            cancelled: false,
            is_delete: false,
            is_verify: false,
            is_sync: false,
            is_move_mode: false,
            can_swap: false,
            is_loading: false,
            loading_angle: 0.0,
            sidebar_tab: 0,
            jobs: Vec::new(),
            jobs_selected: 0,
            search_query: String::new(),
            search_edit_visible: false,
            search_open: false,
            search_selected: 0,
            search_hits: Vec::new(),
            composer_open: false,
            active_visible: false,
            active_is_dir: false,
            active_name: String::new(),
            active_items_text: String::new(),
            active_source_path: String::new(),
            active_dest_path: String::new(),
            active_percent: 0,
            active_detail_text: String::new(),
            active_eta_text: String::new(),
            active_speed_text: String::new(),
            active_remaining_text: String::new(),
            active_current_label: String::new(),
            active_file_text: String::new(),
            active_failed_count: 0,
            active_status: crate::core::types::JobStatus::Queued,
            active_error_reason: String::new(),
            active_error_hint: String::new(),
            active_error_expanded: false,
            speed_samples: Vec::new(),
            queue_rows: Vec::new(),
            devices: Vec::new(),
            mounts: Vec::new(),
            mount_scroll: 0,
            browser_title: String::new(),
            browser_subtitle: String::new(),
            browser_path: String::new(),
            browser_entries: std::sync::Arc::new(Vec::new()),
            browser_scroll: 0,
            browser_selected: -1,
            browser_selected_set: std::sync::Arc::new(std::collections::HashSet::new()),
            browser_sort_col: 0,
            browser_sort_asc: true,
            browser_loading: false,
            browser_error: String::new(),
            browser_truncated: false,
            browser_can_up: false,
            browser_disabled_reason: None,
            drive_title: String::new(),
            drive_detail: String::new(),
            drive_total: String::new(),
            drive_used01: 0.0,
            drive_visible: false,
            history_rows: Vec::new(),
            active_count: 0,
            queued_count: 0,
            speed_limit_text: String::new(),
            footer_selection_text: String::new(),
            browser_dual_pane: false,
            browser_panes: [BrowserPaneModel::default(), BrowserPaneModel::default()],
            browser_dest_text: String::new(),
            browser_drag_active: false,
            browser_drag_label: String::new(),
            browser_drag_pos: D2D_POINT_2F { x: 0.0, y: 0.0 },
            browser_drag_target_pane: None,
            browser_drag_target_tab: None,
            show_hidden_files: false,
            empty_drop_hover: false,
            browser_splitter_dragging: false,
            window_maximized: false,
            app_title: String::new(),
            console_open: false,
            console_lines: std::sync::Arc::new(Vec::new()),
            console_scroll: 0,
            remote_sites: RemoteSitesViewModel::default(),
            lan: LanTransferViewModel::default(),
            transfer_anim_phase: 0.0,
            seasonal_theme: None,
            seasonal_anim_phase: 0.0,
            seasonal_ambient: Vec::new(),
            seasonal_bursts: Vec::new(),
            centerpiece_pose: crate::ui::seasonal_decor::CenterpieceRenderPose::default(),
            empty_clipboard_count: 0,
            nav_pill_y: -1.0,
            page_anim_t: 1.0,
            cursor_x: -1000.0,
            cursor_y: -1000.0,
            cursor_inside: false,
            onboarding_open: false,
            onboarding_step: 0,
            onboarding_spotlight: theme::EMPTY_RECT,
            onboarding_pulse_phase: 0.0,
            onboarding_hover: 0,
            onboarding_pressed: 0,
            live_girl_active: false,
            live_puppet_source: None,
            live_girl_phase: 0.0,
            live_girl_cursor: (0.0, 0.0),
            live_girl_transfer_t: 0.0,
            live_girl_complete_t: 0.0,
            live_girl_reduced_motion: false,
            live_girl_freeze: false,
            sidebar_devices_scroll: 0,
            modal_kind: FluentModalKind::None,
            modal_anim_t: 1.0,
            modal_share_code: String::new(),
            modal_direct_status: String::new(),
            modal_direct_pin_peer: String::new(),
            modal_direct_pin_remember: true,
            modal_share_meta: String::new(),
            modal_share_status: String::new(),
            modal_share_copied: false,
            modal_hotspot_password: String::new(),
            modal_hotspot_pw_copied: false,
            modal_hotspot_mobile_qr: None,
            modal_hotspot_qr_tab: 0,
            modal_share_qr: None,
            modal_share_url: String::new(),
            modal_share_url_private: false,
            modal_share_url_copied: false,
            modal_share_skip_cache: false,
            modal_share_clipboard_sync: false,
            modal_share_visitors: Vec::new(),
            modal_input_text: String::new(),
            modal_input_error: String::new(),
            modal_speed_mb: 0,
            modal_focused_btn: 0,
            modal_about_specs: Vec::new(),
            modal_about_copied: false,
            modal_confirm_prompt: String::new(),
            modal_list_editor: ModalListEditorView::default(),
            modal_smb_picker: ModalSmbPickerView::default(),
            modal_job_manager: ModalJobManagerView::default(),
            modal_quick_mount: ModalQuickMountView::default(),
            modal_phone_remote: ModalPhoneRemoteView::default(),
            modal_quick_folders: ModalQuickFoldersView::default(),
            modal_qs_qr: ModalQuickShareQrView::default(),
            modal_google_account: ModalGoogleAccountView::default(),
            modal_diagnostics: ModalDiagnosticsView::default(),
            p2p_hint: P2pFallbackHintView::default(),
            snackbar: SnackbarView::default(),
            recovery_banner: RecoveryBannerView::default(),
            theme_popover_open: false,
            visible_seasonal_themes: Vec::new(),
            seasonal_easter_egg_unlocked: false,
            title_accessory_theme: None,
            title_hat_wiggle_t: 0.0,
            title_hat_bounce_t: 0.0,
            seasonal_decorations_enabled: true,
            seasonal_backdrop_enabled: true,
            mini_mode: false,
            history_filter: 0,
            recent_dest_chips: Vec::new(),
            home_stats_today: 0,
            home_stats_bytes_text: String::new(),
            home_stats_peak_text: String::new(),
            browser_inspector_open: false,
            browser_inspector_title: String::new(),
            browser_inspector_meta: String::new(),
            browser_inspector_preview: String::new(),
            browser_inspector_hash: String::new(),
            runway_text: String::new(),
            runway_used01: 0.0,
            runway_transfer01: 0.0,
            runway_insufficient: false,
            bottleneck_label: String::new(),
            active_graph_expanded: false,
            use_windows_file_icons: true,
            show_transfer_arrival_effect: true,
            selected_history_row: -1,
            modal_offer_sender: String::new(),
            modal_offer_ip: String::new(),
            modal_offer_pin: String::new(),
            modal_offer_files: Vec::new(),
            modal_offer_dir: String::new(),
            modal_offer_count: 0,
            modal_offer_bytes: 0,
            queue_scroll: 0,
            clear_anim_active: false,
            clear_anim_t: 0.0,
            removing_rows: Vec::new(),
            history_clear_anim_active: false,
            history_clear_anim_t: 0.0,
            history_clear_mode: 0,
            completion_flash_t: 0.0,
            history_removing_rows: Vec::new(),
            developer_mode: false,
            window_glass: false,
            hud_pos: None,
            sidebar_transfers_sub_visible: false,
            sidebar_lan_sub_label: String::new(),
            lan_peer_drop_page_open: false,
            settings_view: crate::ui::settings_view::SettingsViewSnapshot::default(),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Text roles, brushes and small shared helpers
// ---------------------------------------------------------------------------------------------

/// Text roles of the renderer cache (port of `Renderer::FontRole`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FontRole {
    Display = 0,
    Title,
    Body,
    BodyWrap,
    BodyStrong,
    Caption,
    CaptionStrong,
    Micro,
    Hero,
    Percent,
    PageTitle,
    Subtitle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FitMode {
    /// Keep the requested role, stepping down the type scale until the label fits the box.
    Shrink,
    /// Wrap at word boundaries (body text/hints); the caller must reserve the height.
    Wrap,
}

/// Horizontal text alignment of the renderer cache (port of `Renderer::TextAlign`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextAlign {
    Leading = 0,
    Center,
    Trailing,
}

const FONT_ROLE_COUNT: usize = 12;
const TEXT_ALIGN_COUNT: usize = 3;
const PALETTE_COUNT: usize = 3;

/// Below this content-column width the footer's "{} active · {} queued" text cannot be shown
/// without truncating mid-word, so the footer drops it instead of drawing "0 個…".
const K_FOOTER_COUNTS_MIN_CONTENT_DIP: f32 = 900.0;

/// One palette worth of cached solid brushes (device dependent).
struct BrushSet {
    brushes: [Option<ID2D1SolidColorBrush>; theme::COLOR_TOKEN_COUNT],
}

impl BrushSet {
    fn empty() -> Self {
        Self {
            brushes: std::array::from_fn(|_| None),
        }
    }

    fn get(&self, token: ColorToken) -> Option<&ID2D1SolidColorBrush> {
        self.brushes[theme::token_index(token)].as_ref()
    }
}

/// Single-line text uses `DWRITE_WORD_WRAPPING_NO_WRAP`; the empty-state body is the only wrapper.
const TEXT_STYLES: [theme::TextStyle; FONT_ROLE_COUNT] = [
    theme::TEXT_DISPLAY,
    theme::TEXT_TITLE,
    theme::TEXT_BODY,
    theme::TEXT_BODY,
    theme::TEXT_BODY_STRONG,
    theme::TEXT_CAPTION,
    theme::TEXT_CAPTION_STRONG,
    theme::TEXT_MICRO,
    theme::TEXT_HERO,
    theme::TEXT_PERCENT,
    theme::TEXT_PAGE_TITLE,
    theme::TEXT_SUBTITLE,
];

const TEXT_ALIGNMENTS: [DWRITE_TEXT_ALIGNMENT; TEXT_ALIGN_COUNT] = [
    DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_TRAILING,
];

/// Every cached text role in cache order (contract 2.2). `Title` and `Micro` have no main-window
/// caller yet; they are the settings-page title and footnote roles and are cached for parity with
/// the C++ renderer, which creates all eight formats in `EnsureTextFormats`.
const FONT_ROLES: [FontRole; FONT_ROLE_COUNT] = [
    FontRole::Display,
    FontRole::Title,
    FontRole::Body,
    FontRole::BodyWrap,
    FontRole::BodyStrong,
    FontRole::Caption,
    FontRole::CaptionStrong,
    FontRole::Micro,
    FontRole::Hero,
    FontRole::Percent,
    FontRole::PageTitle,
    FontRole::Subtitle,
];

/// UTF-16 copy for DirectWrite/Direct2D text calls.
fn to_wide(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

/// NUL-terminated UTF-16 for `PCWSTR` parameters.
fn to_pcwstr(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// `wchar_t buffer; swprintf_s(buffer, L"%d%%", lround(clamp01(fraction) * 100))`.
fn percent_text(fraction: f32) -> String {
    let percent = (theme::clamp01(fraction) * 100.0).round() as i32;
    format!("{percent}%")
}

/// Port of the C++ `DetailText` helper: the explicit detail line wins, otherwise the legacy
/// status/speed/ETA strings are joined with the middle-dot separator.
fn detail_text(model: &UiModel) -> String {
    if !model.progress_detail.is_empty() {
        return model.progress_detail.clone();
    }
    let mut detail = String::new();
    for part in [&model.status_text, &model.speed_text, &model.eta_text] {
        if part.is_empty() {
            continue;
        }
        if !detail.is_empty() {
            detail.push_str(" \u{00B7} ");
        }
        detail.push_str(part);
    }
    detail
}

/// Segment index of a Transfer-mode hit region, or `-1`.
fn mode_index_from_hit(hit: UiHit) -> i32 {
    match hit {
        UiHit::RailModeCopy => 0,
        UiHit::RailModeMove => 1,
        _ => -1,
    }
}

/// Segment index of an "If exists" policy hit region, or `-1`.
fn policy_index_from_hit(hit: UiHit) -> i32 {
    match hit {
        UiHit::RailPolicyOverwrite => 0,
        UiHit::RailPolicySkip => 1,
        UiHit::RailPolicyRename => 2,
        _ => -1,
    }
}

/// Exact button colors from contract 3.3.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ButtonVisual {
    fill: ColorToken,
    border: ColorToken,
    text: ColorToken,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LanBtnVariant {
    Primary,
    Secondary,
    GhostDanger,
    Danger,
}

#[derive(Debug, Clone, Copy)]
struct LanPalette {
    card_bg: theme::Color,
    card_sunken: theme::Color,
    border: theme::Color,
    border_subtle: theme::Color,
    text_primary: theme::Color,
    text_secondary: theme::Color,
    text_muted: theme::Color,
    primary_bg: theme::Color,
    primary_hover: theme::Color,
    primary_pressed: theme::Color,
    primary_text: theme::Color,
    secondary_bg: theme::Color,
    secondary_border: theme::Color,
    secondary_hover: theme::Color,
    secondary_hover_border: theme::Color,
    secondary_text: theme::Color,
    ghost_text: theme::Color,
    ghost_hover_bg: theme::Color,
    ghost_hover_text: theme::Color,
    danger_bg: theme::Color,
    danger_hover: theme::Color,
    danger_text: theme::Color,
    accent: theme::Color,
    pulse_color: theme::Color,
    tab_strip_bg: theme::Color,
    tab_active_bg: theme::Color,
    tab_active_border: theme::Color,
    drop_hover_bg: theme::Color,
}

fn visual_for(kind: ButtonKind, state: UiState) -> ButtonVisual {
    match kind {
        ButtonKind::Primary => match state {
            UiState::Hover => ButtonVisual {
                fill: ColorToken::AccentHover,
                border: ColorToken::AccentHover,
                text: ColorToken::TextOnAccent,
            },
            UiState::Pressed => ButtonVisual {
                fill: ColorToken::AccentPressed,
                border: ColorToken::AccentPressed,
                text: ColorToken::TextOnAccent,
            },
            UiState::Disabled => ButtonVisual {
                fill: ColorToken::SurfaceSunken,
                border: ColorToken::BorderSubtle,
                text: ColorToken::TextDisabled,
            },
            _ => ButtonVisual {
                fill: ColorToken::Accent,
                border: ColorToken::Accent,
                text: ColorToken::TextOnAccent,
            },
        },
        ButtonKind::Secondary => match state {
            UiState::Hover | UiState::Pressed => ButtonVisual {
                fill: ColorToken::SurfaceSunken,
                border: ColorToken::BorderControl,
                text: ColorToken::TextPrimary,
            },
            UiState::Disabled => ButtonVisual {
                fill: ColorToken::SurfaceSunken,
                border: ColorToken::BorderSubtle,
                text: ColorToken::TextDisabled,
            },
            _ => ButtonVisual {
                fill: ColorToken::Surface,
                border: ColorToken::BorderControl,
                text: ColorToken::TextPrimary,
            },
        },
        ButtonKind::Tertiary => match state {
            UiState::Hover | UiState::Pressed => ButtonVisual {
                fill: ColorToken::AccentSubtle,
                border: ColorToken::Transparent,
                text: ColorToken::TextPrimary,
            },
            UiState::Disabled => ButtonVisual {
                fill: ColorToken::Transparent,
                border: ColorToken::Transparent,
                text: ColorToken::TextDisabled,
            },
            _ => ButtonVisual {
                fill: ColorToken::Transparent,
                border: ColorToken::Transparent,
                text: ColorToken::TextSecondary,
            },
        },
        ButtonKind::Danger => match state {
            UiState::Hover => ButtonVisual {
                fill: ColorToken::DangerHover,
                border: ColorToken::DangerHover,
                text: ColorToken::TextOnAccent,
            },
            UiState::Pressed => ButtonVisual {
                fill: ColorToken::DangerPressed,
                border: ColorToken::DangerPressed,
                text: ColorToken::TextOnAccent,
            },
            UiState::Disabled => ButtonVisual {
                fill: ColorToken::SurfaceSunken,
                border: ColorToken::BorderSubtle,
                text: ColorToken::TextDisabled,
            },
            _ => ButtonVisual {
                fill: ColorToken::Danger,
                border: ColorToken::Danger,
                text: ColorToken::TextOnAccent,
            },
        },
    }
}

/// Column x-ranges shared by the header and the rows so the two can never drift apart.
#[derive(Debug, Clone, Copy, Default)]
struct Columns {
    name: D2D_RECT_F,
    size: D2D_RECT_F,
    state: D2D_RECT_F,
    progress: D2D_RECT_F,
}

/// Port of `ResolveColumns`: the layout's header cells win; otherwise derive the contract 3.8
/// geometry from the frame so a legacy layout still renders.
fn resolve_columns(layout: &Layout, frame: &D2D_RECT_F) -> Columns {
    let mut columns = Columns::default();
    if !theme::is_empty(layout.list_header_name)
        && !theme::is_empty(layout.list_header_size)
        && !theme::is_empty(layout.list_header_state)
        && !theme::is_empty(layout.list_header_progress)
    {
        columns.name = layout.list_header_name;
        columns.size = layout.list_header_size;
        columns.state = layout.list_header_state;
        columns.progress = layout.list_header_progress;
        return columns;
    }

    // Derived from the frame exactly as contract 3.8/4.2 specifies.
    let wide = theme::width(*frame) >= theme::K_LIST_COMPACT_BREAKPOINT;
    let pad = theme::K_CONTENT_INSET;
    let gap = if wide {
        theme::K_COLUMN_GAP_WIDE
    } else {
        theme::K_COLUMN_GAP_COMPACT
    };
    let size_width = if wide {
        theme::K_COLUMN_WIDTH_SIZE_WIDE
    } else {
        theme::K_COLUMN_WIDTH_SIZE_COMPACT
    };
    let state_width = if wide {
        theme::K_COLUMN_WIDTH_STATE_WIDE
    } else {
        theme::K_COLUMN_WIDTH_STATE_COMPACT
    };
    let progress_width = if wide {
        theme::K_COLUMN_WIDTH_PROGRESS_WIDE
    } else {
        theme::K_COLUMN_WIDTH_PROGRESS_COMPACT
    };

    let mut right = frame.right - pad;
    columns.progress = theme::rect(right - progress_width, frame.top, right, frame.bottom);
    right -= progress_width + gap;
    columns.state = theme::rect(right - state_width, frame.top, right, frame.bottom);
    right -= state_width + gap;
    columns.size = theme::rect(right - size_width, frame.top, right, frame.bottom);
    right -= size_width + gap;
    columns.name = theme::rect(frame.left + pad, frame.top, right, frame.bottom);
    columns
}

/// RAII clip guard: a drawing path that returns early must not leak a clip into the next frame
/// (UI-15). Mirrors `AxisClip` in the C++ renderer.
struct AxisClip<'a> {
    target: &'a ID2D1RenderTarget,
    active: bool,
}

impl<'a> AxisClip<'a> {
    fn new(target: &'a ID2D1RenderTarget, rect: D2D_RECT_F) -> Self {
        let active = !theme::is_empty(rect);
        if active {
            // SAFETY: the render target is alive and the rect is a DIP rectangle.
            unsafe {
                let _ = target.PushAxisAlignedClip(&rect, D2D1_ANTIALIAS_MODE_ALIASED);
            }
        }
        Self { target, active }
    }
}

impl Drop for AxisClip<'_> {
    fn drop(&mut self) {
        if self.active {
            // SAFETY: PopAxisAlignedClip balances the push in `new`.
            unsafe { self.target.PopAxisAlignedClip() };
        }
    }
}

/// RAII transform guard mirroring `TransformScope` in the C++ renderer.
struct TransformScope<'a> {
    target: &'a ID2D1RenderTarget,
    /// The transform that was active before this scope started.
    previous: Matrix3x2,
}

impl<'a> TransformScope<'a> {
    fn new(target: &'a ID2D1RenderTarget, transform: Matrix3x2) -> Self {
        // Nested scopes must compose with, not replace, the transform that is already active: the
        // options rail's scroll scope used to reset the composer sheet's translation, drawing the
        // whole rail at window coordinates instead of inside the sheet.
        let mut previous = Matrix3x2::identity();
        // SAFETY: the render target is alive; both matrices are plain 3x2 values.
        unsafe {
            target.GetTransform(&mut previous);
            let _ = target.SetTransform(&(previous * transform));
        }
        Self { target, previous }
    }
}

impl Drop for TransformScope<'_> {
    fn drop(&mut self) {
        // SAFETY: restores the transform that was active before this scope.
        unsafe {
            let _ = self.target.SetTransform(&self.previous);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Renderer
// ---------------------------------------------------------------------------------------------

/// Direct2D renderer (port of `class Renderer`).
///
/// Device-independent objects (factories, text formats, trimming signs) survive `WM_SIZE`;
/// device-dependent objects (render target, brushes) are released by
/// [`Renderer::release_device_resources`] when the target is lost (contract UI-14).
pub struct Renderer {
    factory: Option<ID2D1Factory>,
    write_factory: Option<IDWriteFactory>,
    /// Tier 2 / Tier 3 Direct2D 1.1/1.3 + DXGI 1.2 backend (GPU / Hybrid modes).
    d2d_backend: Option<crate::ui::d2d_backend::D2dBackend>,
    /// Tier 1 Direct2D 1.0 fallback HWND render target (unpatched Win7 SP1 / legacy GPUs).
    render_target: Option<ID2D1HwndRenderTarget>,
    /// Pure CPU software DC render target used in `ComputeMode::Cpu` (zero DXGI swapchain).
    dc_target: Option<windows::Win32::Graphics::Direct2D::ID2D1DCRenderTarget>,
    cpu_mem_dc: windows::Win32::Graphics::Gdi::HDC,
    cpu_bitmap: windows::Win32::Graphics::Gdi::HBITMAP,
    cpu_old_bmp: windows::Win32::Graphics::Gdi::HGDIOBJ,
    cpu_bmp_w: u32,
    cpu_bmp_h: u32,
    /// Active render target viewed as its base interface (common drawing pipeline across Tiers 1-3 & CPU).
    target: Option<ID2D1RenderTarget>,
    round_stroke: Option<ID2D1StrokeStyle>,
    dashed_stroke: Option<ID2D1StrokeStyle>,
    tabular_figures: Option<IDWriteTypography>,
    ellipsis_body: Option<IDWriteInlineObject>,
    ellipsis_caption: Option<IDWriteInlineObject>,

    font_family: String,
    custom_font_size: u32,
    formats: [[Option<IDWriteTextFormat>; TEXT_ALIGN_COUNT]; FONT_ROLE_COUNT],

    // Three cached brush palettes: light, dark (reserved) and high contrast. They are device
    // dependent and rebuilt with the render target (contract 2.1/9).
    brushes: [BrushSet; PALETTE_COUNT],
    reveal_brush: Option<windows::Win32::Graphics::Direct2D::ID2D1RadialGradientBrush>,
    dynamic_brush: Option<ID2D1SolidColorBrush>,
    /// Persistent zero-allocation GPU effects, gradients, and high-DPI offscreen layers.
    gpu_cache: std::cell::RefCell<crate::ui::d2d_backend::GpuResourceCache>,
    /// Bounded DirectWrite `IDWriteTextLayout` cache (~512 entries).
    text_layouts: std::cell::RefCell<crate::ui::d2d_backend::TextLayoutCache>,
    palette_colors: [theme::Palette; PALETTE_COUNT],
    brushes_ready: bool,
    active_palette: usize,
    high_contrast: bool,
    render_mode: crate::platform::gpu_compute::ComputeMode,
    tier23_disabled: bool,
    active_tier: crate::ui::d2d_backend::D2dTier,
    adapter_name: String,
    is_software_or_remote: bool,
    actual_rt_backend: &'static str,
    rt_recreate_count: u32,
    last_frame_ms: f32,

    dpi: u32,
    pixel_width: u32,
    pixel_height: u32,
    no_client_area: bool,
    injected_failure: HRESULT,
    last_error: HRESULT,
    /// Layout the composer page's legacy form/list/rail are drawn with (sheet-local coordinates,
    /// translated to [`Layout::composer_sheet`] while drawing). `None` when the composer is closed.
    composer_layout: Option<Layout>,
    shell_icons: std::cell::RefCell<crate::ui::shell_icons::ShellIconCache>,
    /// Optional custom background image path (Appearance setting; empty = none).
    background_image_path: String,
    backdrop_material: String,
    sys_surface_opacity: std::cell::Cell<f32>,
    card_radius_override: f32,
    button_radius_override: f32,
    card_border_width_px: f32,
    card_border_glow: f32,
    list_zebra_striping: bool,
    progress_shimmer: bool,
    progress_bar_height: f32,
    sidebar_indicator_style: String,
    sparkline_color_scheme: String,
    progress_bar_style: String,
    /// Lazily decoded background bitmap (dropped/re-created with the render target).
    background_bitmap: std::cell::RefCell<Option<ID2D1Bitmap>>,
    /// Cached 4-frame Live2D-style SuperCopy Girl bitmaps: `[idle, blink, transfer, complete]`.
    live_puppet: std::cell::RefCell<crate::ui::puppet::PuppetBitmapSet>,
    live_cubism: std::cell::RefCell<crate::ui::live2d_cubism::CubismRuntime>,
    /// Set after a decode failure so a bad path is not retried every frame.
    background_failed: std::cell::Cell<bool>,
    /// Cached Liquid Glass card material (settings page).
    liquid_glass: crate::ui::liquid_glass::LiquidGlass,
    /// Lazy WIC-decoded Nano Banana seasonal art cache (6 holiday themes × 7 slots).
    seasonal_cache: std::cell::RefCell<crate::ui::seasonal_decor::SeasonalDecorCache>,
}

impl Renderer {
    /// Creates an uninitialized renderer (96 DPI, no device resources).
    pub fn new() -> Self {
        Self {
            factory: None,
            write_factory: None,
            d2d_backend: None,
            render_target: None,
            dc_target: None,
            cpu_mem_dc: windows::Win32::Graphics::Gdi::HDC::default(),
            cpu_bitmap: windows::Win32::Graphics::Gdi::HBITMAP::default(),
            cpu_old_bmp: windows::Win32::Graphics::Gdi::HGDIOBJ::default(),
            cpu_bmp_w: 0,
            cpu_bmp_h: 0,
            target: None,
            round_stroke: None,
            dashed_stroke: None,
            tabular_figures: None,
            ellipsis_body: None,
            ellipsis_caption: None,
            font_family: String::new(),
            custom_font_size: 0,
            formats: std::array::from_fn(|_| std::array::from_fn(|_| None)),
            brushes: [BrushSet::empty(), BrushSet::empty(), BrushSet::empty()],
            reveal_brush: None,
            dynamic_brush: None,
            gpu_cache: std::cell::RefCell::new(crate::ui::d2d_backend::GpuResourceCache::default()),
            text_layouts: std::cell::RefCell::new(crate::ui::d2d_backend::TextLayoutCache::new()),
            palette_colors: [
                theme::make_light_palette(),
                theme::make_dark_palette(),
                theme::make_light_palette(),
            ],
            brushes_ready: false,
            active_palette: 0,
            high_contrast: false,
            render_mode: crate::platform::gpu_compute::ComputeMode::Gpu,
            tier23_disabled: false,
            active_tier: crate::ui::d2d_backend::D2dTier::Tier1D2d10Fallback,
            adapter_name: "Pending Probe".to_owned(),
            is_software_or_remote: false,
            actual_rt_backend: "Tier 1: D2D 1.0 Fallback",
            rt_recreate_count: 0,
            last_frame_ms: 0.0,
            dpi: 96,
            pixel_width: 0,
            pixel_height: 0,
            no_client_area: false,
            injected_failure: S_OK,
            last_error: S_OK,
            composer_layout: None,
            shell_icons: std::cell::RefCell::new(crate::ui::shell_icons::ShellIconCache::new()),
            background_image_path: String::new(),
            backdrop_material: "liquid_glass".to_owned(),
            sys_surface_opacity: std::cell::Cell::new(0.50),
            card_radius_override: 8.0,
            button_radius_override: 6.0,
            card_border_width_px: 1.0,
            card_border_glow: 0.0,
            list_zebra_striping: false,
            progress_shimmer: true,
            progress_bar_height: 8.0,
            sidebar_indicator_style: "pill".to_owned(),
            sparkline_color_scheme: "accent".to_owned(),
            progress_bar_style: "gradient".to_owned(),
            background_bitmap: std::cell::RefCell::new(None),
            live_puppet: std::cell::RefCell::new(crate::ui::puppet::PuppetBitmapSet::default()),
            live_cubism: std::cell::RefCell::new(crate::ui::live2d_cubism::CubismRuntime::default()),
            background_failed: std::cell::Cell::new(false),
            liquid_glass: crate::ui::liquid_glass::LiquidGlass::default(),
            seasonal_cache: std::cell::RefCell::new(
                crate::ui::seasonal_decor::SeasonalDecorCache::new(),
            ),
        }
    }

    /// Records a pixel-space dirty rectangle for double-buffer `Present1` on Tier 2+.
    /// Passing `None` forces a full-frame present on the next frame.
    pub fn set_dirty_rect(&mut self, rect: Option<RECT>) {
        if let Some(backend) = self.d2d_backend.as_mut() {
            backend.set_dirty_rect(rect);
        }
    }

    /// Returns the currently active Direct2D tier.
    pub fn active_tier(&self) -> crate::ui::d2d_backend::D2dTier {
        self.active_tier
    }

    /// Sets the sheet-local layout used to draw the composer page.
    ///
    /// The legacy form/list/options code is drawn unchanged, only translated into the sheet, so the
    /// composer reuses the tested controls instead of a second implementation.
    pub fn set_composer_layout(&mut self, layout: Option<Layout>) {
        self.composer_layout = layout;
    }

    /// Switches the Direct2D rendering backend (`Gpu`, `Hybrid`, `Cpu`) live, releasing the
    /// render target so the next frame recreates it with the requested hardware/software mode.
    pub fn set_render_mode(&mut self, mode: crate::platform::gpu_compute::ComputeMode) {
        if self.render_mode != mode {
            self.render_mode = mode;
            self.tier23_disabled = false;
            self.release_device_resources();
        }
    }

    /// Returns the currently configured render mode.
    pub fn render_mode(&self) -> crate::platform::gpu_compute::ComputeMode {
        self.render_mode
    }

    /// Device-independent initialization: D2D factory, DirectWrite factory and text formats.
    ///
    /// Port of `Renderer::Initialize`.
    pub fn initialize(&mut self) -> bool {
        if self.factory.is_none() {
            // SAFETY: D2D1CreateFactory has no preconditions; the result is a valid factory.
            match unsafe {
                D2D1CreateFactory::<ID2D1Factory>(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
            } {
                Ok(factory) => self.factory = Some(factory),
                Err(error) => {
                    self.last_error = error.code();
                    return false;
                }
            }
        }

        if self.write_factory.is_none() {
            // SAFETY: DWriteCreateFactory has no preconditions; the result is a valid factory.
            match unsafe { DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED) } {
                Ok(factory) => self.write_factory = Some(factory),
                Err(error) => {
                    self.last_error = error.code();
                    return false;
                }
            }
        }

        // Round caps/joins for the code-drawn check and stepper glyphs (contract 3.5/3.7).
        if self.round_stroke.is_none() {
            let Some(factory) = self.factory.as_ref() else {
                self.last_error = E_FAIL;
                return false;
            };
            let properties = D2D1_STROKE_STYLE_PROPERTIES {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                dashCap: D2D1_CAP_STYLE_ROUND,
                lineJoin: D2D1_LINE_JOIN_ROUND,
                miterLimit: 10.0,
                dashStyle: D2D1_DASH_STYLE_SOLID,
                dashOffset: 0.0,
            };
            // SAFETY: the factory is alive and the properties are fully initialized.
            match unsafe { factory.CreateStrokeStyle(&properties, None) } {
                Ok(style) => self.round_stroke = Some(style),
                Err(error) => {
                    self.last_error = error.code();
                    return false;
                }
            }
        }

        if self.dashed_stroke.is_none() {
            if let Some(factory) = self.factory.as_ref() {
                let properties = D2D1_STROKE_STYLE_PROPERTIES {
                    startCap: D2D1_CAP_STYLE_ROUND,
                    endCap: D2D1_CAP_STYLE_ROUND,
                    dashCap: D2D1_CAP_STYLE_ROUND,
                    lineJoin: D2D1_LINE_JOIN_ROUND,
                    miterLimit: 10.0,
                    dashStyle: D2D1_DASH_STYLE_CUSTOM,
                    dashOffset: 0.0,
                };
                let dashes = [5.0f32, 3.5f32];
                // SAFETY: the factory is alive and `dashes` is a valid slice.
                self.dashed_stroke = unsafe { factory.CreateStrokeStyle(&properties, Some(&dashes)).ok() };
            }
        }

        self.ensure_text_formats()
    }

    /// Draws one frame. Returns `S_OK` on success, `D2DERR_RECREATE_TARGET` when the caller must
    /// discard device resources and repaint, or another failure HRESULT.
    ///
    /// Port of `Renderer::Draw`.
    pub fn draw(
        &mut self,
        hwnd: HWND,
        layout: &Layout,
        model: &UiModel,
        rows: &dyn RowSource,
    ) -> HRESULT {
        self.draw_with_hdc(hwnd, windows::Win32::Graphics::Gdi::HDC::default(), layout, model, rows)
    }

    /// Draws the frame; in `ComputeMode::Cpu`, blits the CPU software backbuffer directly into
    /// `paint_dc` (from `BeginPaint`) so there is zero `BeginPaint`/`GetDC` conflict.
    pub fn draw_with_hdc(
        &mut self,
        hwnd: HWND,
        paint_dc: windows::Win32::Graphics::Gdi::HDC,
        layout: &Layout,
        model: &UiModel,
        rows: &dyn RowSource,
    ) -> HRESULT {
        if self.factory.is_none() || self.write_factory.is_none() {
            self.last_error = E_FAIL;
            return self.last_error;
        }
        if self.injected_failure.is_err() {
            // Test-only path: lets the self-test prove that a renderer failure is reported and
            // that --selftest exits non-zero. Inert unless explicitly enabled.
            self.last_error = self.injected_failure;
            return self.last_error;
        }
        if !self.ensure_render_target(hwnd) {
            return if self.no_client_area {
                S_FALSE
            } else if self.last_error.is_err() {
                self.last_error
            } else {
                E_FAIL
            };
        }
        if !self.ensure_brushes() {
            return if self.last_error.is_err() {
                self.last_error
            } else {
                E_FAIL
            };
        }

        let palette_index = if model.high_contrast {
            2
        } else if model.theme == ThemeMode::Dark {
            1
        } else {
            0
        };
        let palette_changed = self.active_palette != palette_index;
        self.active_palette = palette_index;
        self.high_contrast = model.high_contrast;
        if palette_changed {
            self.rebuild_gpu_cache();
        }
        let uses_composition_alpha = self
            .d2d_backend
            .as_ref()
            .map(|b| b.uses_composition_alpha)
            .unwrap_or(false);
        let is_system_backdrop = matches!(
            model.backdrop_material.as_str(),
            "mica" | "mica_alt" | "acrylic"
        );
        let canvas = if uses_composition_alpha && is_system_backdrop && self.system_backdrop_active() {
            // Premultiplied transparent clear ONLY in Mica / Mica Alt / Acrylic so desktop
            // translucency blends through; Solid and Liquid Glass stay 100% opaque.
            windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }
        } else {
            theme::to_d2d1(
                self.palette_colors[palette_index].colors[theme::token_index(ColorToken::Canvas)],
            )
        };

        // Synchronize DXGI SwapChain1 backbuffer size with the live HWND client area before
        // BeginDraw so window drag-resize or maximize/restore can never present a stretched frame.
        if let Some(backend) = self.d2d_backend.as_mut() {
            let mut client = RECT::default();
            if unsafe { GetClientRect(hwnd, &mut client) }.is_ok() {
                let w = (client.right - client.left).max(0) as u32;
                let h = (client.bottom - client.top).max(0) as u32;
                if w == 0 || h == 0 {
                    return S_FALSE;
                }
                if backend.width != w || backend.height != h {
                    self.pixel_width = w;
                    self.pixel_height = h;
                    if let Err(hr) = backend.resize(w, h, self.dpi) {
                        self.release_device_resources();
                        if !crate::ui::d2d_backend::is_device_lost_hr(hr) {
                            self.last_error = hr;
                        }
                        return D2DERR_RECREATE_TARGET;
                    }
                    let mut cache = self.gpu_cache.borrow_mut();
                    cache.topbar_layer = None;
                    cache.sidebar_layer = None;
                    cache.chart_grid_layer = None;
                    cache.console_blur_layer = None;
                }
            }
        }

        // For pure CPU software mode, ensure the offscreen GDI backbuffer matches client size
        // and bind the software DC render target before BeginDraw (zero DXGI swapchain).
        let is_cpu_dc = self.dc_target.is_some();
        if is_cpu_dc {
            let mut client = RECT::default();
            if unsafe { GetClientRect(hwnd, &mut client) }.is_ok() {
                let w = (client.right - client.left).max(0) as u32;
                let h = (client.bottom - client.top).max(0) as u32;
                if w == 0 || h == 0 {
                    return S_FALSE;
                }
                self.pixel_width = w;
                self.pixel_height = h;
                if !self.ensure_cpu_backbuffer(hwnd, w, h) {
                    self.last_error = E_FAIL;
                    return E_FAIL;
                }
                if let Some(dc_rt) = self.dc_target.as_ref() {
                    let bind_rc = RECT {
                        left: 0,
                        top: 0,
                        right: w as i32,
                        bottom: h as i32,
                    };
                    if let Err(err) = unsafe { dc_rt.BindDC(self.cpu_mem_dc, &bind_rc) } {
                        self.last_error = err.code();
                        return err.code();
                    }
                }
            }
        }

        let dirty_clip = if model.live_girl_active {
            None
        } else {
            self.d2d_backend
                .as_ref()
                .and_then(|b| b.active_dirty_clip_dip(self.dpi))
        };

        // Pre-pass BEFORE `target.BeginDraw()`: decode the active Live2D puppet/Cubism model on the
        // parent render target (shared Direct2D resource domain) and render the offscreen puppet +
        // frosted blur pass cleanly outside the main swapchain `BeginDraw()` scope.
        if !model.is_loading && model.live_girl_active {
            if let Some(target) = self.target.as_ref() {
                let source = model
                    .live_puppet_source
                    .as_ref()
                    .cloned()
                    .unwrap_or(crate::ui::puppet::PuppetSource::BuiltIn(
                        crate::ui::puppet::PuppetId::Original,
                    ));
                let (loaded_ok, char_changed) = self.ensure_live_puppet_loaded(target, &source);
                if loaded_ok
                    && model.backdrop_material == "liquid_glass"
                    && model.window_glass
                {
                    let cpu_only = crate::platform::gpu_compute::compute_mode()
                        == crate::platform::gpu_compute::ComputeMode::Cpu;
                    self.liquid_glass.prepare_live_puppet_frame(
                        target,
                        layout.client,
                        self.dpi,
                        model.glass_params,
                        char_changed,
                        model.live_girl_freeze,
                        cpu_only,
                        |off_rt, rc| self.draw_loaded_puppet(off_rt, rc, model, false),
                    );
                }
            }
        }

        // The whole batch is scoped so the mutable borrow after EndDraw is free, and every path
        // still ends with EndDraw (the C++ try/catch guarantee, UI-15).
        let frame_t0 = std::time::Instant::now();
        let end_result = {
            let Some(target) = self.target.as_ref() else {
                self.last_error = E_FAIL;
                return E_FAIL;
            };
            // SAFETY: the render target is alive; BeginDraw/EndDraw are balanced below.
            unsafe {
                target.BeginDraw();
                // A leaked clip/transform from an abandoned frame must never persist.
                let _ = target.SetTransform(&Matrix3x2::identity());
            }
            let _dirty_clip_guard = dirty_clip.map(|rc| AxisClip::new(target, rc));
            unsafe {
                let _ = target.Clear(Some(&canvas as *const _));
            }

            if model.is_loading {
                self.draw_fluent_startup_loading(layout, model);
            } else {
                self.draw_fluent_main_window(layout, model, rows);
            }
            if model.developer_mode {
                self.draw_developer_hud(layout, model);
            }

            drop(_dirty_clip_guard);
            // SAFETY: balances the BeginDraw above; EndDraw is called exactly once.
            unsafe { target.EndDraw(None, None) }
        };

        let present_result: Result<(), HRESULT> = match end_result {
            Ok(()) => {
                if let Some(backend) = self.d2d_backend.as_mut() {
                    backend.present()
                } else {
                    if is_cpu_dc && !self.cpu_mem_dc.is_invalid() {
                        unsafe {
                            if !paint_dc.is_invalid() {
                                let _ = windows::Win32::Graphics::Gdi::BitBlt(
                                    paint_dc,
                                    0,
                                    0,
                                    self.pixel_width as i32,
                                    self.pixel_height as i32,
                                    self.cpu_mem_dc,
                                    0,
                                    0,
                                    windows::Win32::Graphics::Gdi::SRCCOPY,
                                );
                            } else {
                                let win_dc = windows::Win32::Graphics::Gdi::GetDC(hwnd);
                                if !win_dc.is_invalid() {
                                    let _ = windows::Win32::Graphics::Gdi::BitBlt(
                                        win_dc,
                                        0,
                                        0,
                                        self.pixel_width as i32,
                                        self.pixel_height as i32,
                                        self.cpu_mem_dc,
                                        0,
                                        0,
                                        windows::Win32::Graphics::Gdi::SRCCOPY,
                                    );
                                    let _ = windows::Win32::Graphics::Gdi::ReleaseDC(hwnd, win_dc);
                                }
                            }
                        }
                    }
                    Ok(())
                }
            }
            Err(error) => Err(error.code()),
        };
        self.last_frame_ms = frame_t0.elapsed().as_secs_f32() * 1000.0;

        match present_result {
            Ok(()) => {
                // A fully successful frame clears a previously recorded transient error (UI-6).
                self.last_error = S_OK;
                S_OK
            }
            Err(hr) => {
                if crate::ui::d2d_backend::is_device_lost_hr(hr) {
                    // Recoverable device loss (D2DERR_RECREATE_TARGET / DXGI_ERROR_DEVICE_REMOVED):
                    // drop all GPU resources and let the next paint cleanly recreate them (UI-6).
                    self.release_device_resources();
                    D2DERR_RECREATE_TARGET
                } else if self.d2d_backend.is_some() {
                    // Safety net: never leave the window blank if Tier 2/3 hits an unexpected
                    // EndDraw/Present1 error — log it and fall back cleanly to Tier 1 D2D 1.0.
                    crate::platform::console::log_error(
                        "D2D",
                        &format!(
                            "Tier 2/3 draw/present failed (0x{:08X}); falling back to Tier 1 D2D 1.0",
                            hr.0 as u32
                        ),
                    );
                    self.tier23_disabled = true;
                    let _ = crate::ui::d2d_backend::apply_win11_system_backdrop(hwnd, false);
                    self.release_device_resources();
                    D2DERR_RECREATE_TARGET
                } else {
                    self.last_error = hr;
                    hr
                }
            }
        }
    }

    /// Notifies the renderer of a client-size change (pixels).
    pub fn on_size(&mut self, pixel_width: u32, pixel_height: u32) {
        self.pixel_width = pixel_width;
        self.pixel_height = pixel_height;
        self.gpu_cache.borrow_mut().invalidate_offscreen_layers();
        if pixel_width == 0 || pixel_height == 0 {
            self.release_device_resources();
            return;
        }
        if let Some(backend) = self.d2d_backend.as_mut() {
            if let Err(hr) = backend.resize(pixel_width, pixel_height, self.dpi) {
                self.release_device_resources();
                if !crate::ui::d2d_backend::is_device_lost_hr(hr) {
                    self.last_error = hr;
                }
            }
            return;
        }
        let Some(hwnd_target) = self.render_target.clone() else {
            return;
        };
        // SAFETY: the hwnd render target is alive and the size is in pixels.
        match unsafe {
            hwnd_target.Resize(&D2D_SIZE_U {
                width: pixel_width,
                height: pixel_height,
            })
        } {
            Ok(()) => {
                if let Some(target) = self.target.as_ref() {
                    // SAFETY: the render target is alive; the DPI is positive.
                    unsafe { target.SetDpi(self.dpi as f32, self.dpi as f32) };
                }
            }
            Err(error) => {
                // Recoverable device loss: drop the target and let the next paint re-create it.
                let hr = error.code();
                self.release_device_resources();
                if !crate::ui::d2d_backend::is_device_lost_hr(hr) {
                    self.last_error = hr;
                }
            }
        }
    }

    /// Notifies the renderer of a DPI change and re-creates the target's DPI.
    pub fn on_dpi_changed(&mut self, dpi: u32, hwnd: HWND) {
        self.dpi = if dpi == 0 { 96 } else { dpi };
        self.gpu_cache.borrow_mut().invalidate_offscreen_layers();
        self.text_layouts.borrow_mut().clear();
        if let Some(target) = self.target.as_ref() {
            // SAFETY: the render target is alive; SetDpi accepts any positive DPI.
            unsafe { target.SetDpi(self.dpi as f32, self.dpi as f32) };
        }
        let mut client = RECT::default();
        if !hwnd.is_invalid() {
            // SAFETY: hwnd is a real window; the RECT out-parameter is initialized.
            if unsafe { GetClientRect(hwnd, &mut client) }.is_ok() {
                let width = (client.right - client.left).max(0) as u32;
                let height = (client.bottom - client.top).max(0) as u32;
                self.on_size(width, height);
            }
        }
    }

    fn destroy_cpu_backbuffer(&mut self) {
        unsafe {
            if !self.cpu_mem_dc.is_invalid() {
                if !self.cpu_old_bmp.is_invalid() {
                    windows::Win32::Graphics::Gdi::SelectObject(self.cpu_mem_dc, self.cpu_old_bmp);
                    self.cpu_old_bmp = windows::Win32::Graphics::Gdi::HGDIOBJ::default();
                }
                if !self.cpu_bitmap.is_invalid() {
                    let _ = windows::Win32::Graphics::Gdi::DeleteObject(
                        windows::Win32::Graphics::Gdi::HGDIOBJ(self.cpu_bitmap.0),
                    );
                    self.cpu_bitmap = windows::Win32::Graphics::Gdi::HBITMAP::default();
                }
                let _ = windows::Win32::Graphics::Gdi::DeleteDC(self.cpu_mem_dc);
                self.cpu_mem_dc = windows::Win32::Graphics::Gdi::HDC::default();
            }
        }
        self.cpu_bmp_w = 0;
        self.cpu_bmp_h = 0;
    }

    fn ensure_cpu_backbuffer(&mut self, hwnd: HWND, width: u32, height: u32) -> bool {
        if !self.cpu_mem_dc.is_invalid()
            && !self.cpu_bitmap.is_invalid()
            && self.cpu_bmp_w == width
            && self.cpu_bmp_h == height
        {
            return true;
        }
        self.destroy_cpu_backbuffer();
        unsafe {
            let win_dc = windows::Win32::Graphics::Gdi::GetDC(hwnd);
            if win_dc.is_invalid() {
                return false;
            }
            let mem_dc = windows::Win32::Graphics::Gdi::CreateCompatibleDC(win_dc);
            let bmi = windows::Win32::Graphics::Gdi::BITMAPINFO {
                bmiHeader: windows::Win32::Graphics::Gdi::BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<windows::Win32::Graphics::Gdi::BITMAPINFOHEADER>()
                        as u32,
                    biWidth: width as i32,
                    biHeight: -(height as i32), // top-down 32bpp BGRA DIB required by ID2D1DCRenderTarget::BindDC
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: windows::Win32::Graphics::Gdi::BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            let bmp = windows::Win32::Graphics::Gdi::CreateDIBSection(
                mem_dc,
                &bmi,
                windows::Win32::Graphics::Gdi::DIB_RGB_COLORS,
                &mut bits,
                None,
                0,
            )
            .unwrap_or_default();
            let _ = windows::Win32::Graphics::Gdi::ReleaseDC(hwnd, win_dc);
            if mem_dc.is_invalid() || bmp.is_invalid() {
                if !bmp.is_invalid() {
                    let _ = windows::Win32::Graphics::Gdi::DeleteObject(
                        windows::Win32::Graphics::Gdi::HGDIOBJ(bmp.0),
                    );
                }
                if !mem_dc.is_invalid() {
                    let _ = windows::Win32::Graphics::Gdi::DeleteDC(mem_dc);
                }
                return false;
            }
            let old = windows::Win32::Graphics::Gdi::SelectObject(
                mem_dc,
                windows::Win32::Graphics::Gdi::HGDIOBJ(bmp.0),
            );
            self.cpu_mem_dc = mem_dc;
            self.cpu_bitmap = bmp;
            self.cpu_old_bmp = old;
            self.cpu_bmp_w = width;
            self.cpu_bmp_h = height;
        }
        true
    }

    /// Drops device-dependent objects (render target + cached brushes + GPU effects + icon & text
    /// caches) cleanly on device loss, keeping device-independent factories intact (UI-14).
    pub fn release_device_resources(&mut self) {
        self.shell_icons.borrow_mut().clear();
        self.gpu_cache.borrow_mut().clear();
        self.text_layouts.borrow_mut().clear();
        // The background bitmap belongs to the old device: drop it so it is re-decoded lazily.
        *self.background_bitmap.borrow_mut() = None;
        self.live_puppet.borrow_mut().clear();
        self.live_cubism.borrow_mut().clear_device_resources();
        self.seasonal_cache.borrow_mut().release_resources();
        self.background_failed.set(false);
        self.liquid_glass.invalidate();
        self.d2d_backend = None;
        self.render_target = None;
        self.dc_target = None;
        self.target = None;
        self.destroy_cpu_backbuffer();
        self.clear_brushes();
    }

    /// Draws the native Windows Shell file/folder icon into `rect` when `enabled` is true.
    /// Works across Tier 3 (`ID2D1SpriteBatch`), Tier 2, Tier 1, and CPU Software mode.
    fn draw_shell_icon_if_enabled(
        &self,
        rect: D2D_RECT_F,
        name: &str,
        full_path: Option<&str>,
        is_dir: bool,
        large: bool,
        enabled: bool,
    ) -> bool {
        if !enabled {
            return false;
        }
        let Some(target) = self.target.as_ref() else {
            return false;
        };
        let bmp = self
            .shell_icons
            .borrow_mut()
            .get_or_load_path(target, name, full_path, is_dir, large);
        if let Some(bmp) = bmp {
            if let Some(backend) = self.d2d_backend.as_ref() {
                if backend.queue_icon_sprite(&bmp, rect) {
                    return true;
                }
            }
            unsafe {
                target.DrawBitmap(
                    &bmp,
                    Some(&rect),
                    1.0,
                    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                    None,
                );
            }
            return true;
        }
        false
    }

    /// Test-only failure injection used by the headless self-test (UI-4/UI-5).
    pub fn set_injected_failure(&mut self, hr: HRESULT) {
        self.injected_failure = hr;
    }

    /// Clears the injected failure.
    pub fn clear_injected_failure(&mut self) {
        self.injected_failure = S_OK;
    }

    /// Converts a client pixel coordinate to DIPs using the renderer's one effective DPI.
    pub fn pixel_to_dip(&self, pixel: POINT) -> D2D_POINT_2F {
        let scale = self.dpi as f32 / 96.0;
        let divisor = if scale > 0.0 { scale } else { 1.0 };
        D2D_POINT_2F {
            x: pixel.x as f32 / divisor,
            y: pixel.y as f32 / divisor,
        }
    }

    /// The one effective DPI shared by the renderer, layout and native EDIT.
    pub fn dpi(&self) -> u32 {
        self.dpi
    }

    /// Last known client size in pixels (`0,0` before the first frame).
    pub fn pixel_size(&self) -> (u32, u32) {
        (self.pixel_width, self.pixel_height)
    }

    /// Natural width of `text` in the body (14/400) or caption (12/400) style, in DIPs.
    /// Returns false when the text formats are not initialized yet.
    pub fn measure_text_width(&self, text: &str, caption: bool, width_dip: &mut f32) -> bool {
        *width_dip = 0.0;
        if self.write_factory.is_none() || text.is_empty() {
            return false;
        }
        let role = if caption {
            FontRole::Caption
        } else {
            FontRole::Body
        };
        let Some(format) = self.format(role, TextAlign::Leading) else {
            return false;
        };
        let Some(factory) = self.write_factory.as_ref() else {
            return false;
        };
        let wide = to_wide(text);
        // SAFETY: the factory and text format are alive; the layout is a new object.
        let Ok(layout) = (unsafe { factory.CreateTextLayout(&wide, format, 100000.0, 1000.0) })
        else {
            return false;
        };
        if let Some(typography) = self.tabular_figures.as_ref() {
            let range = DWRITE_TEXT_RANGE {
                startPosition: 0,
                length: wide.len() as u32,
            };
            // SAFETY: the layout and typography objects are alive; the range is in bounds.
            let _ = unsafe { layout.SetTypography(typography, range) };
        }
        let mut metrics = DWRITE_TEXT_METRICS::default();
        // SAFETY: the layout is alive; metrics is an out-parameter.
        if unsafe { layout.GetMetrics(&mut metrics) }.is_err() {
            return false;
        }
        *width_dip = metrics.widthIncludingTrailingWhitespace;
        true
    }

    /// Most recent draw result.
    pub fn last_error(&self) -> HRESULT {
        self.last_error
    }

    /// True when the last draw failed.
    pub fn has_error(&self) -> bool {
        self.last_error.is_err()
    }

    /// Clears the sticky error state.
    pub fn clear_error(&mut self) {
        self.last_error = S_OK;
    }

    /// Sets (or clears) the custom window background image and drops the cached bitmap.
    pub fn set_background_image(&mut self, path: &str) {
        let path = path.trim();
        if self.background_image_path == path {
            return;
        }
        self.background_image_path = path.to_string();
        *self.background_bitmap.borrow_mut() = None;
        self.live_puppet.borrow_mut().clear();
        self.live_cubism.borrow_mut().clear_device_resources();
        self.seasonal_cache.borrow_mut().release_resources();
        self.background_failed.set(false);
        self.liquid_glass.invalidate();
    }

    /// Switches live between Windows 11 DirectComposition Mica / Mica Alt / Acrylic,
    /// Liquid Glass, and Solid backdrop materials.
    pub fn uses_composition_alpha(&self) -> bool {
        self.d2d_backend
            .as_ref()
            .map(|b| b.uses_composition_alpha)
            .unwrap_or(false)
    }

    pub fn system_backdrop_active(&self) -> bool {
        self.d2d_backend.as_ref().is_some_and(|backend| backend.system_backdrop_active)
    }

    pub fn set_backdrop_material(&mut self, hwnd: HWND, material: &str) {
        let mat = material.trim();
        self.backdrop_material = mat.to_owned();
        if let Some(backend) = self.d2d_backend.as_mut() {
            if !hwnd.is_invalid() {
                let _ = backend.set_backdrop_material(hwnd, mat, self.dpi);
                if let Ok(target) = backend.dc.cast::<ID2D1RenderTarget>() {
                    self.target = Some(target);
                }
            }
        }
        self.liquid_glass.invalidate();
    }

    /// Applies all 20 custom style/theme/color settings (color theme preset, custom Canvas /
    /// Surface / Sidebar / Accent hex overrides, radii, borders, glow, zebra, shimmer, etc.).
    /// Always marks `brushes_ready = false` so saved themes apply on frame 1 of app reopen.
    pub fn apply_style_config(&mut self, s: &crate::platform::Settings) {
        self.card_radius_override = (s.card_corner_radius as f32).clamp(0.0, 20.0);
        self.button_radius_override = (s.button_corner_radius as f32).clamp(0.0, 20.0);
        self.card_border_width_px = match s.card_border_width {
            0 => 0.0,
            2 => 1.5,
            _ => 1.0,
        };
        self.card_border_glow = s.card_border_glow.clamp(0.0, 1.0);
        self.list_zebra_striping = s.list_zebra_striping;
        self.progress_shimmer = s.progress_shimmer;
        self.progress_bar_height = (s.progress_bar_height as f32).clamp(4.0, 16.0);
        self.sidebar_indicator_style = s.sidebar_indicator_style.clone();
        self.sparkline_color_scheme = s.sparkline_color_scheme.clone();
        self.progress_bar_style = s.progress_bar_style.clone();

        // Start from Fluent defaults, then layer Theme Preset, then custom Hex overrides.
        let effective_accent = if !s.custom_accent_hex.trim().is_empty() {
            s.custom_accent_hex.as_str()
        } else {
            s.accent_color.as_str()
        };
        self.set_accent_color(effective_accent);

        // Built-in theme preset colors (shared with settings_view.rs) + WCAG 2.1 AA contrast derivation.
        let effective_preset = theme::effective_color_theme_preset(
            &s.color_theme_preset,
            theme::current_local_month(),
        );
        let is_seasonal_preset = theme::SeasonalTheme::from_preset(effective_preset).is_some();
        for (pal_idx, is_dark) in [(0usize, false), (1usize, true)] {
            let pal = &mut self.palette_colors[pal_idx];
            let preset = theme::preset_theme_colors(effective_preset, is_dark);
            let is_builtin_non_default = matches!(
                effective_preset,
                "nord"
                    | "dracula"
                    | "catppuccin"
                    | "tokyo_night"
                    | "rose_pine"
                    | "forest"
                    | "ocean"
                    | "midnight_oled"
                    | "solarized"
            );
            let custom_canvas = theme::parse_hex_rgb(&s.custom_canvas_color);
            let custom_surface = theme::parse_hex_rgb(&s.custom_surface_color);
            let custom_sidebar = theme::parse_hex_rgb(&s.custom_sidebar_color);
            let custom_accent = theme::parse_hex_rgb(&s.custom_accent_hex);

            // Apply dark presets to the dark palette; seasonal presets & custom overrides apply to both palettes.
            if (is_dark && is_builtin_non_default) || is_seasonal_preset {
                pal.colors[theme::token_index(ColorToken::Canvas)] = theme::Color::new(preset.canvas, 1.0);
                pal.colors[theme::token_index(ColorToken::Surface)] = theme::Color::new(preset.surface, 1.0);
                pal.colors[theme::token_index(ColorToken::SurfaceRaised)] = theme::Color::new(preset.surface_raised, 1.0);
                pal.colors[theme::token_index(ColorToken::SurfaceHover)] =
                    theme::Color::new(theme::derive_hover_surface(preset.surface), 1.0);
                pal.colors[theme::token_index(ColorToken::SidebarBackground)] = theme::Color::new(preset.sidebar, 1.0);
                pal.colors[theme::token_index(ColorToken::SurfaceSunken)] =
                    theme::Color::new(theme::derive_input_surface(preset.surface, preset.canvas), 1.0);
                pal.colors[theme::token_index(ColorToken::BorderControl)] = theme::Color::new(preset.border, 1.0);
                pal.colors[theme::token_index(ColorToken::BorderSubtle)] = theme::Color::new(preset.border, 1.0);
                if effective_accent.eq_ignore_ascii_case("system") || effective_accent.is_empty() {
                    let (ah, ap, asub, on_acc) =
                        theme::derive_accent_variants(preset.accent, preset.surface);
                    pal.colors[theme::token_index(ColorToken::Accent)] = theme::Color::new(preset.accent, 1.0);
                    pal.colors[theme::token_index(ColorToken::AccentHover)] = theme::Color::new(ah, 1.0);
                    pal.colors[theme::token_index(ColorToken::AccentPressed)] = theme::Color::new(ap, 1.0);
                    pal.colors[theme::token_index(ColorToken::AccentSubtle)] = theme::Color::new(asub, 1.0);
                    pal.colors[theme::token_index(ColorToken::TextOnAccent)] = theme::Color::new(on_acc, 1.0);
                }
            }
            if let Some(rgb) = custom_canvas {
                pal.colors[theme::token_index(ColorToken::Canvas)] = theme::Color::new(rgb, 1.0);
            }
            if let Some(rgb) = custom_surface {
                pal.colors[theme::token_index(ColorToken::Surface)] = theme::Color::new(rgb, 1.0);
                pal.colors[theme::token_index(ColorToken::SurfaceRaised)] =
                    theme::Color::new(theme::derive_raised_surface(rgb), 1.0);
                pal.colors[theme::token_index(ColorToken::SurfaceHover)] =
                    theme::Color::new(theme::derive_hover_surface(rgb), 1.0);
            }
            // Isolate custom_sidebar_color STRICTLY to SidebarBackground — never pollute inputs/dropdowns/footer!
            if let Some(rgb) = custom_sidebar {
                pal.colors[theme::token_index(ColorToken::SidebarBackground)] = theme::Color::new(rgb, 1.0);
            }
            // Whenever any custom color is set, derive crisp input fills and WCAG 2.1 AA (>= 4.5:1)
            // text + border tokens per surface so extreme user palettes remain clear and accessible.
            let any_custom = custom_canvas.is_some()
                || custom_surface.is_some()
                || custom_sidebar.is_some()
                || custom_accent.is_some();
            if any_custom {
                let cv_rgb = pal.colors[theme::token_index(ColorToken::Canvas)].rgb;
                let sf_rgb = pal.colors[theme::token_index(ColorToken::Surface)].rgb;
                let sb_rgb = pal.colors[theme::token_index(ColorToken::SidebarBackground)].rgb;
                let acc_rgb = pal.colors[theme::token_index(ColorToken::Accent)].rgb;

                let input_rgb = theme::derive_input_surface(sf_rgb, cv_rgb);
                pal.colors[theme::token_index(ColorToken::SurfaceSunken)] = theme::Color::new(input_rgb, 1.0);
                let (bd_ctrl, bd_sub) = theme::best_border_on(sf_rgb);
                pal.colors[theme::token_index(ColorToken::BorderControl)] = theme::Color::new(bd_ctrl, 1.0);
                pal.colors[theme::token_index(ColorToken::BorderSubtle)] = theme::Color::new(bd_sub, 1.0);

                let (cv_pri, cv_sec) = theme::best_text_pair_on(cv_rgb);
                let (sf_pri, sf_sec) = theme::best_text_pair_on(sf_rgb);
                let (sb_pri, sb_sec) = theme::best_text_pair_on(sb_rgb);
                pal.colors[theme::token_index(ColorToken::CanvasTextPrimary)] = theme::Color::new(cv_pri, 1.0);
                pal.colors[theme::token_index(ColorToken::CanvasTextSecondary)] = theme::Color::new(cv_sec, 1.0);
                pal.colors[theme::token_index(ColorToken::CardTextPrimary)] = theme::Color::new(sf_pri, 1.0);
                pal.colors[theme::token_index(ColorToken::CardTextSecondary)] = theme::Color::new(sf_sec, 1.0);
                pal.colors[theme::token_index(ColorToken::SidebarTextPrimary)] = theme::Color::new(sb_pri, 1.0);
                pal.colors[theme::token_index(ColorToken::SidebarTextSecondary)] = theme::Color::new(sb_sec, 1.0);
                // Keep general TextPrimary/TextSecondary WCAG AA readable against the primary card surface
                pal.colors[theme::token_index(ColorToken::TextPrimary)] = theme::Color::new(sf_pri, 1.0);
                pal.colors[theme::token_index(ColorToken::TextSecondary)] = theme::Color::new(sf_sec, 1.0);

                let (ah, ap, asub, on_acc) = theme::derive_accent_variants(acc_rgb, sf_rgb);
                pal.colors[theme::token_index(ColorToken::AccentHover)] = theme::Color::new(ah, 1.0);
                pal.colors[theme::token_index(ColorToken::AccentPressed)] = theme::Color::new(ap, 1.0);
                pal.colors[theme::token_index(ColorToken::AccentSubtle)] = theme::Color::new(asub, 1.0);
                pal.colors[theme::token_index(ColorToken::TextOnAccent)] = theme::Color::new(on_acc, 1.0);
            } else {
                let cv_rgb = pal.colors[theme::token_index(ColorToken::Canvas)].rgb;
                let sf_rgb = pal.colors[theme::token_index(ColorToken::Surface)].rgb;
                let sb_rgb = pal.colors[theme::token_index(ColorToken::SidebarBackground)].rgb;
                let (cv_pri, cv_sec) = theme::best_text_pair_on(cv_rgb);
                let (sf_pri, sf_sec) = theme::best_text_pair_on(sf_rgb);
                let (sb_pri, sb_sec) = theme::best_text_pair_on(sb_rgb);
                pal.colors[theme::token_index(ColorToken::CanvasTextPrimary)] = theme::Color::new(cv_pri, 1.0);
                pal.colors[theme::token_index(ColorToken::CanvasTextSecondary)] = theme::Color::new(cv_sec, 1.0);
                pal.colors[theme::token_index(ColorToken::CardTextPrimary)] = theme::Color::new(sf_pri, 1.0);
                pal.colors[theme::token_index(ColorToken::CardTextSecondary)] = theme::Color::new(sf_sec, 1.0);
                pal.colors[theme::token_index(ColorToken::SidebarTextPrimary)] = theme::Color::new(sb_pri, 1.0);
                pal.colors[theme::token_index(ColorToken::SidebarTextSecondary)] = theme::Color::new(sb_sec, 1.0);
            }
        }
        self.brushes_ready = false;
        self.gpu_cache.borrow_mut().invalidate_offscreen_layers();
    }

    /// Returns the currently resolved theme color for `token` (used by `WM_CTLCOLOREDIT` so native
    /// `EDIT` HWNDs match custom themes & Acrylic surfaces to the exact RGB pixel).
    pub fn resolved_color(&self, token: ColorToken) -> theme::Color {
        self.palette_colors[self.active_palette].colors[theme::token_index(token)]
    }

    /// Returns the resolved theme color for an explicit `dark` polarity (safe even before the first
    /// `WM_PAINT` sets `self.active_palette`, preventing white EDIT flashes at startup).
    pub fn resolved_color_for(&self, dark: bool, token: ColorToken) -> theme::Color {
        self.palette_colors[usize::from(dark)].colors[theme::token_index(token)]
    }

    /// Overrides the UI accent color palette entries (`"system"` restores the default Fluent palette).
    pub fn set_accent_color(&mut self, hex_or_system: &str) {
        let mut light = theme::make_light_palette();
        let mut dark = theme::make_dark_palette();
        let trimmed = hex_or_system.trim();
        let parsed = trimmed
            .strip_prefix('#')
            .filter(|h| h.len() == 6)
            .and_then(|h| u32::from_str_radix(h, 16).ok());
        if let Some(rgb) = parsed {
            let mix = |base: u32, target: u32, t: f32| -> u32 {
                let r = (((base >> 16) & 0xFF) as f32 * (1.0 - t)
                    + ((target >> 16) & 0xFF) as f32 * t)
                    .round() as u32;
                let g = (((base >> 8) & 0xFF) as f32 * (1.0 - t)
                    + ((target >> 8) & 0xFF) as f32 * t)
                    .round() as u32;
                let b = ((base & 0xFF) as f32 * (1.0 - t) + (target & 0xFF) as f32 * t).round()
                    as u32;
                (r.min(255) << 16) | (g.min(255) << 8) | b.min(255)
            };
            let apply_pal = |pal: &mut theme::Palette, is_dark: bool| {
                let base = if is_dark { mix(rgb, 0xFFFFFF, 0.12) } else { rgb };
                let hover = if is_dark {
                    mix(base, 0xFFFFFF, 0.14)
                } else {
                    mix(base, 0x000000, 0.10)
                };
                let pressed = if is_dark {
                    mix(base, 0x000000, 0.14)
                } else {
                    mix(base, 0x000000, 0.22)
                };
                let subtle = if is_dark {
                    mix(base, 0x18181B, 0.78)
                } else {
                    mix(base, 0xFFFFFF, 0.85)
                };
                pal.colors[theme::token_index(ColorToken::Accent)] = theme::Color::new(base, 1.0);
                pal.colors[theme::token_index(ColorToken::AccentHover)] =
                    theme::Color::new(hover, 1.0);
                pal.colors[theme::token_index(ColorToken::AccentPressed)] =
                    theme::Color::new(pressed, 1.0);
                pal.colors[theme::token_index(ColorToken::AccentSubtle)] =
                    theme::Color::new(subtle, 1.0);
            };
            apply_pal(&mut light, false);
            apply_pal(&mut dark, true);
        }
        self.palette_colors[0] = light;
        self.palette_colors[1] = dark;
        // Force brush rebuild on the next paint even if `set_accent_color` ran before the
        // Direct2D render target was created at startup.
        self.brushes_ready = false;
        self.gpu_cache.borrow_mut().invalidate_offscreen_layers();
        if let Some(target) = self.target.as_ref() {
            let tokens = [
                ColorToken::Accent,
                ColorToken::AccentHover,
                ColorToken::AccentPressed,
                ColorToken::AccentSubtle,
            ];
            for pal_idx in 0..2 {
                for tok in tokens {
                    let ti = theme::token_index(tok);
                    let color = theme::to_d2d1(self.palette_colors[pal_idx].colors[ti]);
                    if let Ok(br) = unsafe { target.CreateSolidColorBrush(&color, None) } {
                        self.brushes[pal_idx].brushes[ti] = Some(br);
                    }
                }
            }
        }
    }

    /// Lazily decodes the background image for the current render target (once per device/path).
    fn ensure_background_bitmap(&self) {
        if self.background_image_path.is_empty() || self.background_failed.get() {
            return;
        }
        if self.background_bitmap.borrow().is_some() {
            return;
        }
        let Some(target) = self.target.as_ref() else {
            return;
        };
        match crate::ui::background::load_bitmap(target, &self.background_image_path) {
            Ok(bitmap) => *self.background_bitmap.borrow_mut() = Some(bitmap),
            Err(err) => {
                self.background_failed.set(true);
                crate::platform::console::log_event(
                    "UI",
                    &format!("background image unavailable: {err}"),
                );
            }
        }
    }

    /// Draws the custom background image or the glass gradient. Returns `false` when neither is
    /// configured, so the caller keeps the plain opaque canvas.
    fn draw_window_backdrop(&self, client: D2D_RECT_F, glass: bool) -> bool {
        let width = theme::width(client);
        let height = theme::height(client);
        self.ensure_background_bitmap();
        let bitmap = self.background_bitmap.borrow().clone();
        if let (Some(bitmap), Some(target)) = (bitmap.as_ref(), self.target.as_ref()) {
            let size = unsafe { bitmap.GetSize() };
            {
                let (x, y, w, h) = crate::ui::background::cover_rect(
                    size.width,
                    size.height,
                    width,
                    height,
                );
                let dest = theme::rect(
                    client.left + x,
                    client.top + y,
                    client.left + x + w,
                    client.top + y + h,
                );
                unsafe {
                    let _ = target.DrawBitmap(
                        bitmap,
                        Some(&dest),
                        0.92,
                        D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                        None,
                    );
                }
                // Themed scrim keeps every label readable over a photo.
                let canvas_rgb = self.palette_colors[self.active_palette].colors
                    [theme::token_index(ColorToken::Canvas)]
                .rgb;
                let alpha = if glass { 0.52 } else { 0.82 };
                if let Some(brush) = self.overlay_brush(canvas_rgb, alpha) {
                    unsafe { target.FillRectangle(&client, &brush) };
                }
                return true;
            }
        }
        if glass {
            self.fill_rect(client, ColorToken::Canvas);
            let accent_rgb = self.palette_colors[self.active_palette].colors
                [theme::token_index(ColorToken::Accent)]
            .rgb;
            let accent2_rgb = self.palette_colors[self.active_palette].colors
                [theme::token_index(ColorToken::AccentSubtle)]
            .rgb;
            let radius = width.max(height) * 0.8;
            self.fill_radial_bloom(
                client.right - 90.0,
                client.top + 60.0,
                radius,
                accent_rgb,
                0.18,
            );
            self.fill_radial_bloom(
                client.left + 40.0,
                client.bottom - 60.0,
                radius,
                accent2_rgb,
                0.20,
            );
            return true;
        }
        false
    }

    /// Ensures the active Live2D puppet (built-in `.scpak`, editable `rig.json` dir, or Cubism
    /// `.model3.json`) is loaded on the parent `target`. Returns `(loaded_ok, character_changed)`.
    fn ensure_live_puppet_loaded(
        &self,
        target: &ID2D1RenderTarget,
        source: &crate::ui::puppet::PuppetSource,
    ) -> (bool, bool) {
        match source {
            crate::ui::puppet::PuppetSource::BuiltIn(id) => {
                let mut set = self.live_puppet.borrow_mut();
                let changed = set.loaded_id != Some(*id) || set.loaded_dir.is_some();
                let ok = set.ensure_loaded(target, *id);
                (ok, changed)
            }
            crate::ui::puppet::PuppetSource::CustomRigDir(dir) => {
                let mut set = self.live_puppet.borrow_mut();
                let changed = set.loaded_dir.as_deref() != Some(dir.as_path());
                let ok = set.ensure_loaded_from_dir(target, dir);
                (ok, changed)
            }
            crate::ui::puppet::PuppetSource::CubismModel3(path) => {
                let mut rt = self.live_cubism.borrow_mut();
                let changed = rt.loaded_path.as_deref() != Some(path.as_path());
                let ok = rt.ensure_loaded(path);
                (ok, changed)
            }
        }
    }

    /// Renders the already-loaded Live2D character onto `target` covering `client`.
    /// Never touches `self.liquid_glass`.
    fn draw_loaded_puppet(
        &self,
        target: &ID2D1RenderTarget,
        client: D2D_RECT_F,
        model: &UiModel,
        apply_scrim: bool,
    ) -> bool {
        let inp = crate::ui::puppet::PuppetFrameInput {
            phase_sec: model.live_girl_phase,
            cursor_x: model.live_girl_cursor.0,
            cursor_y: model.live_girl_cursor.1,
            transfer_t: model.live_girl_transfer_t,
            complete_t: model.live_girl_complete_t,
            reduced_motion: model.live_girl_reduced_motion,
        };
        let is_cubism = matches!(
            model.live_puppet_source,
            Some(crate::ui::puppet::PuppetSource::CubismModel3(_))
        );
        let drawn = if is_cubism {
            self.live_cubism.borrow_mut().draw_on_target(target, client, inp)
        } else {
            let set = self.live_puppet.borrow();
            crate::ui::puppet::draw_puppet_on_target(target, client, &set, inp)
        };
        if !drawn {
            return false;
        }
        if apply_scrim {
            let canvas_rgb = self.palette_colors[self.active_palette].colors
                [theme::token_index(ColorToken::Canvas)]
            .rgb;
            let tint_alpha = if model.backdrop_material == "liquid_glass" {
                (0.20 + model.glass_params.tint_alpha * 0.36).clamp(0.16, 0.64)
            } else {
                0.48
            };
            if let Some(brush) = self.overlay_brush(canvas_rgb, tint_alpha) {
                unsafe { target.FillRectangle(&client, &brush) };
            }
        }
        true
    }

    fn draw_live_girl_backdrop(&self, client: D2D_RECT_F, model: &UiModel) -> bool {
        let Some(target) = self.target.as_ref() else {
            return false;
        };
        let source = model
            .live_puppet_source
            .as_ref()
            .cloned()
            .unwrap_or(crate::ui::puppet::PuppetSource::BuiltIn(
                crate::ui::puppet::PuppetId::Original,
            ));
        let (ok, _) = self.ensure_live_puppet_loaded(target, &source);
        if !ok {
            return false;
        }
        self.draw_loaded_puppet(target, client, model, true)
    }

    pub fn set_custom_font(&mut self, font_family: &str, size_dip: u32) {
        self.font_family = if font_family.is_empty() {
            String::new()
        } else {
            font_family.to_string()
        };
        self.custom_font_size = size_dip;
        for row in &mut self.formats {
            for slot in row {
                *slot = None;
            }
        }
        // Clear cached DirectWrite text layouts & trimming signs so every label across the entire
        // UI (sidebar, titlebar, settings cards, headers, dropdowns) updates immediately.
        self.text_layouts.borrow_mut().clear();
        self.ellipsis_body = None;
        self.ellipsis_caption = None;
        if self.write_factory.is_some() {
            let _ = self.ensure_text_formats();
        }
    }

    // ---- Device-independent initialization --------------------------------------------------

    /// Creates one DirectWrite text format (port of `Renderer::CreateTextFormat`).
    fn create_text_format(
        &self,
        style: theme::TextStyle,
        wrap: bool,
        align: DWRITE_TEXT_ALIGNMENT,
    ) -> Result<IDWriteTextFormat, windows::core::Error> {
        let Some(factory) = self.write_factory.as_ref() else {
            return Err(windows::core::Error::from(E_POINTER));
        };
        let lang = crate::ui::i18n::current_language();
        let resolved_fam = theme::resolve_dwrite_font_family(&self.font_family, lang);
        let family = to_pcwstr(&resolved_fam);
        let locale = to_pcwstr(theme::bcp47_locale_for_language(lang));
        let mut size = style.size;
        if self.custom_font_size > 0 {
            let ratio = self.custom_font_size as f32 / theme::TEXT_BODY.size;
            size = (style.size * ratio).clamp(8.0, 48.0);
        }
        // SAFETY: the factory is alive; the family/locale strings outlive the call.
        let format = unsafe {
            factory.CreateTextFormat(
                PCWSTR::from_raw(family.as_ptr()),
                None::<&IDWriteFontCollection>,
                style.weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                PCWSTR::from_raw(locale.as_ptr()),
            )
        }?;
        // SAFETY: the new text format is alive; the alignment/wrapping values are valid.
        unsafe {
            format.SetTextAlignment(align)?;
            format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            format.SetWordWrapping(if wrap {
                DWRITE_WORD_WRAPPING_WRAP
            } else {
                DWRITE_WORD_WRAPPING_NO_WRAP
            })?;
        }
        Ok(format)
    }

    /// Port of `Renderer::EnsureTextFormats`: selects the family once, then publishes the whole
    /// cache only when every format was created (UI-7).
    fn ensure_text_formats(&mut self) -> bool {
        if self.formats[FontRole::Body as usize][TextAlign::Leading as usize].is_some() {
            return true;
        }
        if self.write_factory.is_none() {
            self.last_error = E_FAIL;
            return false;
        }

        // Family selection is a one-time check (contract 2.2): Segoe UI Variable Text when the
        // system collection has it, Segoe UI otherwise. No IDWriteFontFallback (Win8.1+).
        if self.font_family.is_empty() {
            self.font_family = theme::FONT_FAMILY_FALLBACK.to_string();
            let has_variable = {
                let mut collection: Option<IDWriteFontCollection> = None;
                let mut found = false;
                if let Some(factory) = self.write_factory.as_ref() {
                    // SAFETY: the factory is alive; the out-parameter is an Option<interface>.
                    if unsafe { factory.GetSystemFontCollection(&mut collection, BOOL(0)) }.is_ok()
                    {
                        if let Some(collection) = collection.as_ref() {
                            let family = to_pcwstr(theme::FONT_FAMILY_VARIABLE);
                            let mut index = 0u32;
                            let mut exists = BOOL(0);
                            // SAFETY: the collection is alive; pointers are valid out-params.
                            if unsafe {
                                collection.FindFamilyName(
                                    PCWSTR::from_raw(family.as_ptr()),
                                    &mut index,
                                    &mut exists,
                                )
                            }
                            .is_ok()
                                && exists.as_bool()
                            {
                                found = true;
                            }
                        }
                    }
                }
                found
            };
            if has_variable {
                self.font_family = theme::FONT_FAMILY_VARIABLE.to_string();
            }
        }

        // Create every format into locals and publish only when all succeeded, so a partial
        // failure can never leave a usable-looking cache (UI-7).
        let mut created: [[Option<IDWriteTextFormat>; TEXT_ALIGN_COUNT]; FONT_ROLE_COUNT] =
            std::array::from_fn(|_| std::array::from_fn(|_| None));
        for role in FONT_ROLES {
            let role_index = role as usize;
            let wrap = role == FontRole::BodyWrap;
            for align in 0..TEXT_ALIGN_COUNT {
                match self.create_text_format(TEXT_STYLES[role_index], wrap, TEXT_ALIGNMENTS[align])
                {
                    Ok(format) => created[role_index][align] = Some(format),
                    Err(error) => {
                        self.last_error = error.code();
                        return false;
                    }
                }
            }
        }
        self.formats = created;

        // Tabular figures for numeric text (contract 2.2). If the feature is unavailable the
        // renderer keeps proportional digits rather than switching fonts.
        if self.tabular_figures.is_none() {
            let typography = match self.write_factory.as_ref() {
                // SAFETY: the factory is alive; the typography object is newly created.
                Some(factory) => unsafe { factory.CreateTypography() }.ok(),
                None => None,
            };
            if let Some(typography) = typography {
                let feature = DWRITE_FONT_FEATURE {
                    nameTag: DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES,
                    parameter: 1,
                };
                // SAFETY: the typography object is alive; the feature tag is a valid OpenType tag.
                if unsafe { typography.AddFontFeature(feature) }.is_ok() {
                    self.tabular_figures = Some(typography);
                }
            }
        }

        if self.ellipsis_body.is_none() {
            let created = {
                let body = self.format(FontRole::Body, TextAlign::Leading);
                match (self.write_factory.as_ref(), body) {
                    // SAFETY: the factory and text format are alive.
                    (Some(factory), Some(body)) => {
                        unsafe { factory.CreateEllipsisTrimmingSign(body) }.ok()
                    }
                    _ => None,
                }
            };
            self.ellipsis_body = created;
        }
        if self.ellipsis_caption.is_none() {
            let created = {
                let caption = self.format(FontRole::Caption, TextAlign::Leading);
                match (self.write_factory.as_ref(), caption) {
                    // SAFETY: the factory and text format are alive.
                    (Some(factory), Some(caption)) => {
                        unsafe { factory.CreateEllipsisTrimmingSign(caption) }.ok()
                    }
                    _ => None,
                }
            };
            self.ellipsis_caption = created;
        }
        true
    }

    // ---- Device-dependent resources ---------------------------------------------------------

    /// Port of `Renderer::EnsureRenderTarget`. Returns false with `no_client_area` set when the
    /// client is zero-sized (a deliberate skip, not a failure).
    fn ensure_render_target(&mut self, hwnd: HWND) -> bool {
        // Recomputed on every path so a stale "no client area" flag can never mask a real failure
        // or turn a real failure into a skipped frame (N3).
        self.no_client_area = false;
        if !self.ensure_text_formats() {
            if self.last_error.is_ok() {
                self.last_error = E_FAIL;
            }
            return false;
        }
        if self.d2d_backend.is_some() || self.render_target.is_some() || self.dc_target.is_some() {
            return true;
        }

        let Some(factory) = self.factory.clone() else {
            self.last_error = E_FAIL;
            return false;
        };
        let mut client = RECT::default();
        // SAFETY: hwnd is a real window (or null, which GetClientRect rejects); the RECT
        // out-parameter is initialized.
        if unsafe { GetClientRect(hwnd, &mut client) }.is_err() {
            // SAFETY: GetLastError has no preconditions.
            self.last_error = HRESULT::from_win32(unsafe { GetLastError() }.0);
            return false;
        }
        let width = (client.right - client.left).max(0) as u32;
        let height = (client.bottom - client.top).max(0) as u32;
        self.pixel_width = width;
        self.pixel_height = height;
        if width == 0 || height == 0 {
            // Deliberate skip: minimized/zero-size client area is not a renderer failure.
            self.no_client_area = true;
            return false;
        }

        // Pure CPU Software pipeline: ID2D1DCRenderTarget (SOFTWARE) + GDI offscreen bitmap + BitBlt.
        // Zero DXGI swapchain, zero GPU hardware device, zero D3D11 loaded.
        if self.render_mode == crate::platform::gpu_compute::ComputeMode::Cpu {
            let mut props = D2D1_RENDER_TARGET_PROPERTIES::default();
            props.r#type = windows::Win32::Graphics::Direct2D::D2D1_RENDER_TARGET_TYPE_SOFTWARE;
            props.pixelFormat = windows::Win32::Graphics::Direct2D::Common::D2D1_PIXEL_FORMAT {
                format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
                // Premultiplied alpha ensures Clear(opaque_canvas) writes alpha=0xFF into the
                // 32bpp top-down BGRA DIB so DWM composites the blitted window 100% opaque.
                alphaMode: windows::Win32::Graphics::Direct2D::Common::D2D1_ALPHA_MODE_PREMULTIPLIED,
            };
            props.dpiX = self.dpi as f32;
            props.dpiY = self.dpi as f32;
            match unsafe { factory.CreateDCRenderTarget(&props) } {
                Ok(dc_rt) => match dc_rt.cast::<ID2D1RenderTarget>() {
                    Ok(target) => {
                        unsafe { target.SetDpi(self.dpi as f32, self.dpi as f32) };
                        let _ = self.ensure_cpu_backbuffer(hwnd, width, height);
                        self.active_tier = crate::ui::d2d_backend::D2dTier::CpuSoftware;
                        self.adapter_name = "CPU Software (GDI)".to_owned();
                        self.is_software_or_remote = true;
                        self.actual_rt_backend = self.active_tier.label();
                        self.rt_recreate_count = self.rt_recreate_count.saturating_add(1);
                        self.d2d_backend = None;
                        self.render_target = None;
                        self.dc_target = Some(dc_rt);
                        self.target = Some(target);
                        self.brushes_ready = false;
                        self.reveal_brush = None;
                        self.dynamic_brush = None;
                        crate::platform::console::log_info(
                            "D2D",
                            &format!(
                                "Selected {} | adapter={} | is_software_or_remote=true | {}x{} px",
                                self.active_tier.label(),
                                self.adapter_name,
                                width,
                                height
                            ),
                        );
                        crate::ui::d2d_backend::publish_telemetry(
                            crate::ui::d2d_backend::D2dTelemetrySnapshot {
                                tier: self.active_tier,
                                render_mode: self.render_mode,
                                adapter_name: self.adapter_name.clone(),
                                is_software_or_remote: true,
                                uses_mica_backdrop: false,
                                recreate_count: self.rt_recreate_count,
                            },
                        );
                        return true;
                    }
                    Err(error) => {
                        self.last_error = error.code();
                        return false;
                    }
                },
                Err(error) => {
                    self.last_error = error.code();
                    return false;
                }
            }
        }

        // Smart Auto-Upgrade (GPU / Hybrid modes): try Tier 3 (D2D 1.3) -> Tier 2 (D2D 1.1),
        // then cleanly fall back to Tier 1 (D2D 1.0 ID2D1HwndRenderTarget) on unpatched Win7 SP1
        // or legacy GPUs.
        let fallback_reason: Option<String>;
        let tier23_attempt = if self.tier23_disabled {
            Err("Tier 2/3 disabled after runtime draw/present error".to_owned())
        } else {
            crate::ui::d2d_backend::D2dBackend::try_create(&factory, hwnd, width, height, self.dpi)
        };
        match tier23_attempt {
            Ok(mut backend) => {
                if !self.backdrop_material.is_empty() && !hwnd.is_invalid() {
                    let _ = backend.set_backdrop_material(hwnd, &self.backdrop_material, self.dpi);
                }
                match backend.dc.cast::<ID2D1RenderTarget>() {
                Ok(target) => {
                    self.active_tier = backend.tier;
                    self.adapter_name = backend.adapter.description.clone();
                    self.is_software_or_remote = backend.adapter.is_software_or_remote;
                    self.actual_rt_backend = backend.tier.label();
                    let uses_mica = backend.uses_composition_alpha;
                    self.rt_recreate_count = self.rt_recreate_count.saturating_add(1);
                    self.d2d_backend = Some(backend);
                    self.render_target = None;
                    self.dc_target = None;
                    self.target = Some(target);
                    self.brushes_ready = false;
                    self.reveal_brush = None;
                    self.dynamic_brush = None;
                    crate::platform::console::log_info(
                        "D2D",
                        &format!(
                            "Selected {} | adapter={} | is_software_or_remote={} | mica={} | mode={} | {}x{} px",
                            self.active_tier.label(),
                            self.adapter_name,
                            self.is_software_or_remote,
                            uses_mica,
                            self.render_mode.as_str().to_uppercase(),
                            width,
                            height
                        ),
                    );
                    crate::ui::d2d_backend::publish_telemetry(
                        crate::ui::d2d_backend::D2dTelemetrySnapshot {
                            tier: self.active_tier,
                            render_mode: self.render_mode,
                            adapter_name: self.adapter_name.clone(),
                            is_software_or_remote: self.is_software_or_remote,
                            uses_mica_backdrop: uses_mica,
                            recreate_count: self.rt_recreate_count,
                        },
                    );
                    return true;
                }
                Err(e) => {
                    fallback_reason = Some(format!("ID2D1DeviceContext->ID2D1RenderTarget cast failed: {e}"));
                }
            }
            }
            Err(reason) => {
                fallback_reason = Some(reason);
            }
        }

        // Tier 1 Automatic Fallback: Direct2D 1.0 ID2D1HwndRenderTarget.
        let (rt_type, present_opts) = match self.render_mode {
            crate::platform::gpu_compute::ComputeMode::Gpu => (
                windows::Win32::Graphics::Direct2D::D2D1_RENDER_TARGET_TYPE_HARDWARE,
                windows::Win32::Graphics::Direct2D::D2D1_PRESENT_OPTIONS_NONE,
            ),
            crate::platform::gpu_compute::ComputeMode::Hybrid => (
                windows::Win32::Graphics::Direct2D::D2D1_RENDER_TARGET_TYPE_DEFAULT,
                windows::Win32::Graphics::Direct2D::D2D1_PRESENT_OPTIONS_NONE,
            ),
            crate::platform::gpu_compute::ComputeMode::Cpu => (
                windows::Win32::Graphics::Direct2D::D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                D2D1_PRESENT_OPTIONS_IMMEDIATELY,
            ),
        };
        let mut properties = D2D1_RENDER_TARGET_PROPERTIES::default();
        properties.r#type = rt_type;
        let hwnd_properties = D2D1_HWND_RENDER_TARGET_PROPERTIES {
            hwnd,
            pixelSize: D2D_SIZE_U { width, height },
            presentOptions: present_opts,
        };
        let mut fell_back_to_default_rt = false;
        // SAFETY: the factory is alive; both property structures are fully initialized.
        let created = unsafe { factory.CreateHwndRenderTarget(&properties, &hwnd_properties) }
            .or_else(|_| {
                fell_back_to_default_rt = true;
                let fallback_props = D2D1_RENDER_TARGET_PROPERTIES::default();
                unsafe { factory.CreateHwndRenderTarget(&fallback_props, &hwnd_properties) }
            });
        match created {
            Ok(render_target) => match render_target.cast::<ID2D1RenderTarget>() {
                Ok(target) => {
                    // SAFETY: the render target is alive; the DPI is positive.
                    unsafe { target.SetDpi(self.dpi as f32, self.dpi as f32) };
                    let is_remote = unsafe {
                        windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(
                            windows::Win32::UI::WindowsAndMessaging::SM_REMOTESESSION,
                        ) != 0
                    };
                    self.active_tier = crate::ui::d2d_backend::D2dTier::Tier1D2d10Fallback;
                    self.adapter_name = if fell_back_to_default_rt {
                        "D2D 1.0 Default/WARP".to_owned()
                    } else {
                        "D2D 1.0 Hardware".to_owned()
                    };
                    self.is_software_or_remote = fell_back_to_default_rt || is_remote;
                    self.actual_rt_backend = self.active_tier.label();
                    self.rt_recreate_count = self.rt_recreate_count.saturating_add(1);
                    self.d2d_backend = None;
                    self.dc_target = None;
                    self.render_target = Some(render_target);
                    self.target = Some(target);
                    self.brushes_ready = false;
                    self.reveal_brush = None;
                    self.dynamic_brush = None;
                    crate::platform::console::log_info(
                        "D2D",
                        &format!(
                            "Selected {} | adapter={} | is_software_or_remote={} | fallback_reason={} | {}x{} px",
                            self.active_tier.label(),
                            self.adapter_name,
                            self.is_software_or_remote,
                            fallback_reason.as_deref().unwrap_or("none"),
                            width,
                            height
                        ),
                    );
                    crate::ui::d2d_backend::publish_telemetry(
                        crate::ui::d2d_backend::D2dTelemetrySnapshot {
                            tier: self.active_tier,
                            render_mode: self.render_mode,
                            adapter_name: self.adapter_name.clone(),
                            is_software_or_remote: self.is_software_or_remote,
                            uses_mica_backdrop: false,
                            recreate_count: self.rt_recreate_count,
                        },
                    );
                    true
                }
                Err(error) => {
                    self.render_target = None;
                    self.target = None;
                    self.last_error = error.code();
                    false
                }
            },
            Err(error) => {
                self.render_target = None;
                self.target = None;
                self.last_error = error.code();
                false
            }
        }
    }

    fn clear_brushes(&mut self) {
        for set in self.brushes.iter_mut() {
            *set = BrushSet::empty();
        }
        self.brushes_ready = false;
        self.reveal_brush = None;
        self.dynamic_brush = None;
        self.active_palette = 0;
    }

    /// Port of `Renderer::EnsureBrushes`: builds all three palettes once per device.
    fn ensure_brushes(&mut self) -> bool {
        if self.brushes_ready {
            return true;
        }
        let Some(target) = self.target.clone() else {
            self.last_error = E_FAIL;
            return false;
        };

        // Keep customized `self.palette_colors[0]` (Light) and `[1]` (Dark) intact so
        // `set_accent_color()` and `apply_style_config()` survive brush rebuilds; only refresh
        // slot 2 from the live Windows High Contrast system palette.
        self.palette_colors[2] = theme::high_contrast_palette();
        for index in 0..PALETTE_COUNT {
            let palette = self.palette_colors[index];
            let mut set = BrushSet::empty();
            for token in 0..theme::COLOR_TOKEN_COUNT {
                let color = theme::to_d2d1(palette.colors[token]);
                // SAFETY: the render target is alive; the color is a plain value.
                match unsafe { target.CreateSolidColorBrush(&color, None) } {
                    Ok(brush) => set.brushes[token] = Some(brush),
                    Err(error) => {
                        self.last_error = error.code();
                        self.clear_brushes();
                        return false;
                    }
                }
            }
            self.brushes[index] = set;
        }
        {
            use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D1_GRADIENT_STOP};
            let accent = self.palette_colors[self.active_palette.min(PALETTE_COUNT - 1)].colors
                [ColorToken::Accent as usize];
            let r = ((accent.rgb >> 16) & 0xFF) as f32 / 255.0;
            let g = ((accent.rgb >> 8) & 0xFF) as f32 / 255.0;
            let b = (accent.rgb & 0xFF) as f32 / 255.0;
            let stops = [
                D2D1_GRADIENT_STOP {
                    position: 0.0,
                    color: D2D1_COLOR_F { r, g, b, a: 1.0 },
                },
                D2D1_GRADIENT_STOP {
                    position: 1.0,
                    color: D2D1_COLOR_F { r, g, b, a: 0.0 },
                },
            ];
            let props = windows::Win32::Graphics::Direct2D::D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
                center: D2D_POINT_2F { x: 0.0, y: 0.0 },
                gradientOriginOffset: D2D_POINT_2F { x: 0.0, y: 0.0 },
                radiusX: 96.0,
                radiusY: 96.0,
            };
            self.reveal_brush = unsafe {
                target
                    .CreateGradientStopCollection(
                        &stops,
                        windows::Win32::Graphics::Direct2D::D2D1_GAMMA_2_2,
                        windows::Win32::Graphics::Direct2D::D2D1_EXTEND_MODE_CLAMP,
                    )
                    .ok()
                    .and_then(|sc| target.CreateRadialGradientBrush(&props, None, &sc).ok())
            };
        }
        if self.dynamic_brush.is_none() {
            let init_color = theme::to_d2d1(theme::rgb(0x000000, 1.0));
            self.dynamic_brush = unsafe { target.CreateSolidColorBrush(&init_color, None).ok() };
        }
        self.rebuild_gpu_cache();
        self.brushes_ready = true;
        true
    }

    /// Rebuilds the persistent zero-allocation GPU effects & gradient brushes cache once per
    /// device / theme / DPI change (never inside `on_paint`).
    fn rebuild_gpu_cache(&self) {
        let Some(target) = self.target.as_ref() else {
            return;
        };
        let dc = self.d2d_backend.as_ref().map(|b| &b.dc);
        let pal_idx = self.active_palette.min(PALETTE_COUNT - 1);
        let allow_heavy_effects = !self.is_software_or_remote
            && self.active_tier.supports_d2d11_effects();
        self.gpu_cache.borrow_mut().rebuild(
            target,
            dc,
            &self.palette_colors[pal_idx],
            pal_idx,
            self.dpi,
            allow_heavy_effects,
        );
    }

    // ---- Caches -----------------------------------------------------------------------------

    fn format(&self, role: FontRole, align: TextAlign) -> Option<&IDWriteTextFormat> {
        self.formats[role as usize][align as usize].as_ref()
    }

    fn trimming_sign(&self, role: FontRole) -> Option<&IDWriteInlineObject> {
        match role {
            FontRole::Caption | FontRole::CaptionStrong | FontRole::Micro => {
                self.ellipsis_caption.as_ref()
            }
            _ => self.ellipsis_body.as_ref(),
        }
    }

    fn brush(&self, token: ColorToken) -> Option<&ID2D1SolidColorBrush> {
        self.brushes[self.active_palette].get(token)
    }

    // ---- Regions (design contract 3.2/3.4/3.8/3.9/3.10) --------------------------------------

    /// Port of `Renderer::DrawCommandRow` (contract 3.2).
    fn draw_command_row(&self, layout: &Layout, model: &UiModel) {
        let row = if !theme::is_empty(layout.command_row) {
            layout.command_row
        } else {
            layout.toolbar
        };
        if !theme::is_empty(row) {
            self.fill_rect(
                theme::rect(
                    row.left,
                    row.bottom - theme::STROKE_DIVIDER,
                    row.right,
                    row.bottom,
                ),
                ColorToken::BorderSubtle,
            );
        }

        self.draw_button(
            layout.add_files,
            crate::ui::i18n::t("ui.add_files"),
            ButtonKind::Secondary,
            self.state_for(UiHit::AddFiles, model.can_add, model),
            self.is_focused(UiHit::AddFiles, model),
            model.can_add,
            false,
        );
        self.draw_button(
            layout.add_folder,
            crate::ui::i18n::t("ui.add_folder"),
            ButtonKind::Secondary,
            self.state_for(UiHit::AddFolder, model.can_add, model),
            self.is_focused(UiHit::AddFolder, model),
            model.can_add,
            false,
        );
        self.draw_button(
            layout.remove_button,
            crate::ui::i18n::t("ui.remove"),
            ButtonKind::Tertiary,
            self.state_for(UiHit::Remove, model.can_remove, model),
            self.is_focused(UiHit::Remove, model),
            model.can_remove,
            false,
        );
        self.draw_button(
            layout.clear_button,
            crate::ui::i18n::t("ui.clear"),
            ButtonKind::Tertiary,
            self.state_for(UiHit::Clear, model.can_clear, model),
            self.is_focused(UiHit::Clear, model),
            model.can_clear,
            false,
        );

        let summary = if model.selection_summary.is_empty() {
            &model.selection_text
        } else {
            &model.selection_summary
        };
        let (summary_left, summary_right, summary_top, show_summary);
        if !theme::is_empty(layout.command_row)
            && theme::width(layout.command_row) >= theme::K_COMMAND_ROW_SUMMARY_MIN_WIDTH
        {
            summary_left = layout.clear_button.right + theme::SPACE_4;
            summary_right = layout.command_row.right;
            summary_top = layout.command_row.top
                + (theme::height(layout.command_row) - theme::TEXT_CAPTION.line_height) * 0.5;
            show_summary = summary_left < summary_right;
        } else if !theme::is_empty(layout.toolbar) {
            summary_left = layout.clear_button.right + theme::SPACE_4;
            summary_right = layout.toolbar.right - theme::SPACE_4;
            summary_top = layout.toolbar.top
                + (theme::height(layout.toolbar) - theme::TEXT_CAPTION.line_height) * 0.5;
            show_summary = summary_left < summary_right;
        } else {
            show_summary = false;
            summary_left = 0.0;
            summary_right = 0.0;
            summary_top = 0.0;
        }
        if show_summary {
            self.draw_string(
                summary,
                FontRole::Caption,
                TextAlign::Trailing,
                theme::rect(
                    summary_left,
                    summary_top,
                    summary_right,
                    summary_top + theme::TEXT_CAPTION.line_height,
                ),
                ColorToken::TextSecondary,
                true,
                true,
            );
        }
    }

    /// Port of `Renderer::DrawForm` (contract 3.4).
    fn draw_form(&self, layout: &Layout, model: &UiModel) {
        if !theme::is_empty(layout.source_label) {
            self.draw_string(
                crate::ui::i18n::t("ui.source"),
                FontRole::BodyStrong,
                TextAlign::Leading,
                layout.source_label,
                ColorToken::TextPrimary,
                true,
                false,
            );
        }
        if !theme::is_empty(layout.source_field) {
            let focused = self.is_focused(UiHit::SourceField, model);
            let is_hover = self.state_for(UiHit::SourceField, true, model) == UiState::Hover;
            let bg_color = if is_hover { ColorToken::SurfaceHover } else { ColorToken::Surface };
            self.fill_round_rect(layout.source_field, theme::RADIUS_MD, bg_color);
            // Read-only source field: focus is a 2-DIP accent ring (contract 3.4).
            self.stroke_round_rect(
                layout.source_field,
                theme::RADIUS_MD,
                if focused || is_hover {
                    ColorToken::Accent
                } else {
                    ColorToken::BorderControl
                },
                if focused {
                    theme::STROKE_FOCUS
                } else {
                    theme::STROKE_CONTROL
                },
            );
            let pad = theme::K_FIELD_PADDING;
            let content = theme::inset(layout.source_field, theme::STROKE_CONTROL);
            if model.row_count == 0
                && theme::height(layout.source_field) >= theme::K_SOURCE_FIELD_TWO_LINE_MIN_HEIGHT
            {
                self.draw_string(
                    &model.source_summary,
                    FontRole::BodyStrong,
                    TextAlign::Leading,
                    theme::rect(
                        content.left + pad,
                        content.top + theme::SPACE_2,
                        content.right - pad,
                        content.top + theme::SPACE_2 + theme::TEXT_BODY.line_height,
                    ),
                    ColorToken::TextPrimary,
                    true,
                    true,
                );
                self.draw_string(
                    &model.source_hint,
                    FontRole::Caption,
                    TextAlign::Leading,
                    theme::rect(
                        content.left + pad,
                        content.top
                            + theme::SPACE_2
                            + theme::TEXT_BODY.line_height
                            + theme::K_SOURCE_LINE_GAP,
                        content.right - pad,
                        content.top
                            + theme::SPACE_2
                            + theme::TEXT_BODY.line_height
                            + theme::K_SOURCE_LINE_GAP
                            + theme::TEXT_CAPTION.line_height,
                    ),
                    ColorToken::TextTertiary,
                    true,
                    false,
                );
            } else {
                self.draw_string(
                    &model.source_summary,
                    FontRole::BodyStrong,
                    TextAlign::Leading,
                    theme::rect(
                        content.left + pad,
                        content.top,
                        content.right - pad,
                        content.bottom,
                    ),
                    ColorToken::TextPrimary,
                    true,
                    true,
                );
            }
        }

        if !theme::is_empty(layout.swap_button) {
            let swap_label = crate::ui::i18n::t("ui.swap");
            self.draw_button(
                layout.swap_button,
                if swap_label.is_empty() { "⇄ Swap" } else { &swap_label },
                ButtonKind::Secondary,
                self.state_for(UiHit::SwapPaths, model.can_swap, model),
                self.is_focused(UiHit::SwapPaths, model),
                model.can_swap,
                false,
            );
        }

        if !theme::is_empty(layout.destination_label) {
            self.draw_string(
                crate::ui::i18n::t("ui.dest"),
                FontRole::BodyStrong,
                TextAlign::Leading,
                layout.destination_label,
                ColorToken::TextPrimary,
                true,
                false,
            );
        }

        let field = if !theme::is_empty(layout.destination_field) {
            layout.destination_field
        } else {
            layout.destination_box
        };
        if !theme::is_empty(field) {
            let enabled = model.destination_enabled;
            let invalid = enabled && !model.destination_valid;
            let focused = enabled && self.is_focused(UiHit::DestinationField, model);
            self.fill_solid_round_rect(
                field,
                theme::RADIUS_MD,
                if enabled {
                    ColorToken::Surface
                } else {
                    ColorToken::SurfaceSunken
                },
            );
            let mut border = ColorToken::BorderControl;
            let mut border_width = theme::STROKE_CONTROL;
            if !enabled {
                border = ColorToken::BorderSubtle;
            } else if invalid {
                border = ColorToken::Danger;
                border_width = theme::STROKE_FOCUS;
            } else if focused {
                border = ColorToken::Accent;
                border_width = theme::STROKE_FOCUS;
            }
            self.stroke_round_rect(field, theme::RADIUS_MD, border, border_width);
            if focused {
                // Focused+invalid must remain visibly focused while the danger frame stays red:
                // draw the 2-DIP focusOuter outside the field and the 1-DIP focusInner just
                // inside it, so the field border (danger or accent) stays visible between them.
                self.stroke_round_rect(
                    theme::inset(field, -theme::STROKE_FOCUS),
                    theme::RADIUS_MD + theme::STROKE_FOCUS,
                    ColorToken::FocusOuter,
                    theme::STROKE_FOCUS,
                );
                if !self.high_contrast {
                    // Keep the 1-DIP inner ring two DIPs inside the border so the 2-DIP danger
                    // (or accent) frame remains fully visible between the two focus strokes.
                    self.stroke_round_rect(
                        theme::inset(field, theme::STROKE_FOCUS),
                        theme::RADIUS_MD - theme::STROKE_FOCUS,
                        ColorToken::FocusInner,
                        theme::STROKE_FOCUS_INNER,
                    );
                }
            }
            // The native EDIT child window renders the value and caret on top of this frame.
        }

        self.draw_button(
            layout.browse_button,
            crate::ui::i18n::t("ui.browse"),
            ButtonKind::Secondary,
            self.state_for(UiHit::Browse, model.can_browse, model),
            self.is_focused(UiHit::Browse, model),
            model.can_browse,
            false,
        );
    }

    /// Port of `Renderer::DrawList` (contract 3.8): frame, header, empty state, virtualized rows
    /// and the visual-only scrollbar.
    fn draw_list(&self, layout: &Layout, model: &UiModel, rows: &dyn RowSource) {
        let frame = layout.list_frame;
        if theme::is_empty(frame) {
            return;
        }

        if !self.high_contrast {
            self.fill_round_rect(
                theme::rect(
                    frame.left,
                    frame.top + theme::ELEVATION_1_OFFSET_Y,
                    frame.right,
                    frame.bottom + theme::ELEVATION_1_OFFSET_Y,
                ),
                theme::RADIUS_LG,
                ColorToken::Shadow,
            );
        }
        self.fill_round_rect(frame, theme::RADIUS_LG, ColorToken::Surface);
        self.stroke_round_rect(
            frame,
            theme::RADIUS_LG,
            ColorToken::BorderControl,
            theme::STROKE_CONTROL,
        );

        let columns = resolve_columns(layout, &frame);
        if !theme::is_empty(layout.list_header) {
            let header = layout.list_header;
            self.fill_rect(
                theme::rect(
                    frame.left + theme::STROKE_CONTROL,
                    header.bottom - theme::STROKE_DIVIDER,
                    frame.right - theme::STROKE_CONTROL,
                    header.bottom,
                ),
                ColorToken::BorderSubtle,
            );
            let text_top = header.top + theme::K_LIST_HEADER_TEXT_TOP;
            let text_bottom = text_top + theme::TEXT_CAPTION_STRONG.line_height;
            self.draw_string(
                crate::ui::i18n::t("ui.col_name"),
                FontRole::CaptionStrong,
                TextAlign::Leading,
                theme::rect(columns.name.left, text_top, columns.name.right, text_bottom),
                ColorToken::TextSecondary,
                true,
                false,
            );
            self.draw_string(
                crate::ui::i18n::t("ui.col_size"),
                FontRole::CaptionStrong,
                TextAlign::Trailing,
                theme::rect(columns.size.left, text_top, columns.size.right, text_bottom),
                ColorToken::TextSecondary,
                false,
                false,
            );
            self.draw_string(
                crate::ui::i18n::t("ui.col_state"),
                FontRole::CaptionStrong,
                TextAlign::Leading,
                theme::rect(
                    columns.state.left,
                    text_top,
                    columns.state.right,
                    text_bottom,
                ),
                ColorToken::TextSecondary,
                true,
                false,
            );
            self.draw_string(
                crate::ui::i18n::t("ui.col_progress"),
                FontRole::CaptionStrong,
                TextAlign::Trailing,
                theme::rect(
                    columns.progress.left,
                    text_top,
                    columns.progress.right,
                    text_bottom,
                ),
                ColorToken::TextSecondary,
                false,
                false,
            );
        }

        let body = *layout::list_body_of(layout);
        if theme::is_empty(body) {
            return;
        }
        let Some(target) = self.target.as_ref() else {
            return;
        };

        let mut visible_rows = (theme::height(body) / layout.row_height).floor() as i32;
        if visible_rows < 1 {
            visible_rows = 1;
        }
        if layout.visible_rows > 0 {
            visible_rows = visible_rows.min(layout.visible_rows.max(1));
        }

        // One clip guard for the whole list body; it pops when this function returns, even on an
        // early return inside a draw helper.
        let body_clip = AxisClip::new(target, body);

        if model.row_count == 0 {
            // Empty state (contract 3.8): header stays visible, content centered, no illustration.
            let title = if model.empty_title.is_empty() {
                "No items yet"
            } else {
                model.empty_title.as_str()
            };
            let message = if model.empty_body.is_empty() {
                "Add files or folders, then choose a destination."
            } else {
                model.empty_body.as_str()
            };
            let mut title_rect = layout.empty_title;
            let mut body_rect = layout.empty_body;
            if theme::is_empty(title_rect) {
                let center_x = (body.left + body.right) * 0.5;
                let half_width = theme::K_EMPTY_STATE_MAX_WIDTH * 0.5;
                let title_y = body.top
                    + theme::SPACE_5.max(
                        (theme::height(body) - theme::K_EMPTY_STATE_MIN_HEIGHT_FOR_BODY) * 0.5,
                    );
                title_rect = theme::rect(
                    center_x - half_width,
                    title_y,
                    center_x + half_width,
                    title_y + theme::K_EMPTY_STATE_TITLE_HEIGHT,
                );
                body_rect = theme::rect(
                    center_x - half_width,
                    title_y + theme::SPACE_6,
                    center_x + half_width,
                    title_y + theme::SPACE_6 + theme::K_EMPTY_STATE_BODY_HEIGHT,
                );
            }
            // Contract 3.8: title always, body only at >=160 DIP, buttons only at >=96 DIP and
            // only when their rects actually fit the body (never a half-clipped button).
            let show_body = theme::height(body) >= theme::K_EMPTY_STATE_MIN_HEIGHT_FOR_BODY;
            let allow_buttons = theme::height(body) >= theme::K_EMPTY_STATE_MIN_HEIGHT_FOR_TITLE;
            let fits_body = |rect: &D2D_RECT_F| -> bool {
                !theme::is_empty(*rect) && rect.top >= body.top && rect.bottom <= body.bottom
            };
            self.draw_string(
                title,
                FontRole::Display,
                TextAlign::Center,
                title_rect,
                ColorToken::TextPrimary,
                true,
                false,
            );
            if show_body {
                self.draw_string(
                    message,
                    FontRole::BodyWrap,
                    TextAlign::Center,
                    body_rect,
                    ColorToken::TextSecondary,
                    false,
                    false,
                );
            }
            let mut drew_button = false;
            if allow_buttons && fits_body(&layout.empty_add_files) {
                self.draw_button(
                    layout.empty_add_files,
                    crate::ui::i18n::t("ui.add_files"),
                    ButtonKind::Primary,
                    self.state_for(UiHit::EmptyAddFiles, model.can_add, model),
                    self.is_focused(UiHit::EmptyAddFiles, model),
                    model.can_add,
                    false,
                );
                drew_button = true;
            }
            if allow_buttons && fits_body(&layout.empty_add_folder) {
                self.draw_button(
                    layout.empty_add_folder,
                    crate::ui::i18n::t("ui.add_folder"),
                    ButtonKind::Secondary,
                    self.state_for(UiHit::EmptyAddFolder, model.can_add, model),
                    self.is_focused(UiHit::EmptyAddFolder, model),
                    model.can_add,
                    false,
                );
                drew_button = true;
            }
            if show_body && !drew_button {
                // Actionable hint when the layout does not provide the empty-state buttons yet.
                self.draw_string(
                    "Use Add Files, Add Folder, or drag items here.",
                    FontRole::Caption,
                    TextAlign::Center,
                    theme::rect(
                        body_rect.left,
                        body_rect.bottom + theme::SPACE_1,
                        body_rect.right,
                        body_rect.bottom + theme::SPACE_1 + theme::TEXT_CAPTION.line_height,
                    ),
                    ColorToken::TextTertiary,
                    true,
                    false,
                );
            }
        } else {
            let first_visible = model.scroll_offset.max(0);
            let last_visible = (model.row_count as i32).min(first_visible + visible_rows);
            for index in first_visible..last_visible {
                let mut row = RowView::default();
                rows.get_row(index as usize, &mut row);
                let row_rect = layout::list_row_rect(layout, index - first_visible);
                let selected = row.selected;
                if selected {
                    self.fill_rect(row_rect, ColorToken::Selection);
                } else if index == model.hovered_row {
                    self.fill_rect(row_rect, ColorToken::SurfaceHover);
                }

                // Semantic state: a 3-DIP leading bar keeps text contrast independent of the
                // selection fill.
                let mut bar_token = ColorToken::Transparent;
                let mut state_token = ColorToken::TextSecondary;
                match row.status.as_str() {
                    "Failed" => {
                        bar_token = ColorToken::Danger;
                        state_token = ColorToken::Danger;
                    }
                    "Done" => {
                        bar_token = ColorToken::Success;
                        state_token = ColorToken::Success;
                    }
                    "Copying" => {
                        bar_token = ColorToken::Accent;
                        state_token = ColorToken::Accent;
                    }
                    "Paused" => {
                        bar_token = ColorToken::Warning;
                        state_token = ColorToken::Accent;
                    }
                    "Cancelled" => {
                        bar_token = ColorToken::Warning;
                        state_token = ColorToken::Warning;
                    }
                    _ => {}
                }
                if selected {
                    state_token = ColorToken::SelectionText;
                }
                if bar_token != ColorToken::Transparent {
                    self.fill_rect(
                        theme::rect(
                            row_rect.left,
                            row_rect.top,
                            row_rect.left + theme::STROKE_SELECTED_BAR,
                            row_rect.bottom,
                        ),
                        bar_token,
                    );
                }

                let name_token = if selected {
                    ColorToken::SelectionText
                } else if row.status == "Failed" {
                    ColorToken::Danger
                } else {
                    ColorToken::TextPrimary
                };
                let meta_token = if selected {
                    ColorToken::SelectionText
                } else {
                    ColorToken::TextSecondary
                };

                // Code-drawn 12-DIP glyphs (no image/font asset): folder for directories, page
                // for files. Name text starts after the glyph, matching contract 3.8.
                let glyph_rect = theme::rect(
                    columns.name.left,
                    row_rect.top + (theme::height(row_rect) - theme::K_GLYPH_SIZE) * 0.5,
                    columns.name.left + theme::K_GLYPH_SIZE,
                    row_rect.top + (theme::height(row_rect) + theme::K_GLYPH_SIZE) * 0.5,
                );
                let glyph_token = if selected {
                    ColorToken::SelectionText
                } else {
                    ColorToken::TextTertiary
                };
                if row.is_directory {
                    self.draw_folder_glyph(glyph_rect, glyph_token);
                } else {
                    self.draw_file_glyph(glyph_rect, glyph_token);
                }

                self.draw_string(
                    &row.name,
                    FontRole::Body,
                    TextAlign::Leading,
                    theme::rect(
                        columns.name.left + theme::K_GLYPH_SIZE,
                        row_rect.top,
                        columns.name.right,
                        row_rect.bottom,
                    ),
                    name_token,
                    true,
                    false,
                );
                self.draw_string(
                    if row.size_text.is_empty() {
                        "\u{2014}"
                    } else {
                        row.size_text.as_str()
                    },
                    FontRole::Caption,
                    TextAlign::Trailing,
                    theme::rect(
                        columns.size.left,
                        row_rect.top,
                        columns.size.right,
                        row_rect.bottom,
                    ),
                    meta_token,
                    false,
                    true,
                );
                self.draw_string(
                    &row.status,
                    FontRole::CaptionStrong,
                    TextAlign::Leading,
                    theme::rect(
                        columns.state.left,
                        row_rect.top,
                        columns.state.right,
                        row_rect.bottom,
                    ),
                    state_token,
                    true,
                    false,
                );

                let cell_width = theme::width(columns.progress);
                if row.progress >= 0.0 && cell_width > theme::K_PROGRESS_CELL_RESERVE {
                    let track_width = cell_width - theme::K_PROGRESS_CELL_RESERVE;
                    let track = theme::rect(
                        columns.progress.left,
                        row_rect.top
                            + (theme::height(row_rect) - theme::K_PROGRESS_CELL_HEIGHT) * 0.5,
                        columns.progress.left + track_width,
                        row_rect.top
                            + (theme::height(row_rect) + theme::K_PROGRESS_CELL_HEIGHT) * 0.5,
                    );
                    self.draw_progress_bar(track, row.progress, ColorToken::ProgressFill);
                    let percent = if row.progress_text.is_empty() {
                        percent_text(row.progress)
                    } else {
                        row.progress_text.clone()
                    };
                    self.draw_string(
                        &percent,
                        FontRole::CaptionStrong,
                        TextAlign::Trailing,
                        theme::rect(
                            track.right + theme::SPACE_2,
                            row_rect.top,
                            columns.progress.right,
                            row_rect.bottom,
                        ),
                        if selected {
                            ColorToken::SelectionText
                        } else {
                            ColorToken::TextSecondary
                        },
                        false,
                        true,
                    );
                } else {
                    self.draw_string(
                        "\u{2014}",
                        FontRole::Caption,
                        TextAlign::Trailing,
                        theme::rect(
                            columns.progress.left,
                            row_rect.top,
                            columns.progress.right,
                            row_rect.bottom,
                        ),
                        meta_token,
                        false,
                        false,
                    );
                }

                if model.focus_visible && model.focused == UiHit::List && model.focused_row == index
                {
                    self.draw_focus_ring_inside(row_rect);
                }
            }
        }

        // Helper to build a D2D1_COLOR_F with custom alpha from the active theme palette.
        let pal_color = |tok: ColorToken, a: f32| -> windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F {
            let c = self.palette_colors[self.active_palette].colors[tok as usize];
            windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F {
                r: ((c.rgb >> 16) & 0xFF) as f32 / 255.0,
                g: ((c.rgb >> 8) & 0xFF) as f32 / 255.0,
                b: (c.rgb & 0xFF) as f32 / 255.0,
                a,
            }
        };

        // Slide-out-right animation for recently removed rows.
        if !model.removing_rows.is_empty() {
            let body_w = theme::width(body);
            for rem in &model.removing_rows {
                let t = rem.t.clamp(0.0, 1.0);
                let ease = 1.0 - (1.0 - t).powi(3);
                let alpha = (1.0 - ease).clamp(0.0, 1.0);
                if alpha <= 0.01 {
                    continue;
                }
                let dx = ease * (body_w.min(280.0) + 64.0);
                let base_rect = layout::list_row_rect(layout, rem.visual_row.max(0));
                if base_rect.top >= body.bottom || base_rect.bottom <= body.top {
                    continue;
                }
                let shifted = theme::rect(
                    base_rect.left + dx,
                    base_rect.top,
                    base_rect.right + dx,
                    base_rect.bottom,
                );
                let bg_color = pal_color(ColorToken::Danger, 0.16 * alpha);
                if let Ok(bg_brush) = unsafe { target.CreateSolidColorBrush(&bg_color, None) } {
                    let rr = D2D1_ROUNDED_RECT {
                        rect: shifted,
                        radiusX: theme::RADIUS_SM,
                        radiusY: theme::RADIUS_SM,
                    };
                    unsafe {
                        target.FillRoundedRectangle(&rr, &bg_brush);
                    }
                }
                let text_rc = theme::rect(
                    columns.name.left + theme::K_GLYPH_SIZE + dx,
                    shifted.top,
                    columns.name.right + dx,
                    shifted.bottom,
                );
                self.draw_string(
                    &rem.name,
                    FontRole::Body,
                    TextAlign::Leading,
                    text_rc,
                    ColorToken::TextSecondary,
                    true,
                    false,
                );
                if !rem.size_text.is_empty() {
                    let size_rc = theme::rect(
                        columns.size.left + dx,
                        shifted.top,
                        columns.size.right + dx,
                        shifted.bottom,
                    );
                    self.draw_string(
                        &rem.size_text,
                        FontRole::Caption,
                        TextAlign::Trailing,
                        size_rc,
                        ColorToken::TextTertiary,
                        false,
                        true,
                    );
                }
            }
        }

        // Broom + airflow sweep animation when clearing the list.
        if model.clear_anim_active {
            let t = model.clear_anim_t.clamp(0.0, 1.0);
            let ease = if t < 0.5 {
                2.0 * t * t
            } else {
                1.0 - (-2.0 * t + 2.0).powi(2) * 0.5
            };
            let body_w = theme::width(body);
            let sweep_x = body.left - 36.0 + ease * (body_w + 116.0);

            // Fade out already-swept region to the left of the broom.
            let veil_right = sweep_x.clamp(body.left, body.right);
            if veil_right > body.left {
                let veil_color = pal_color(ColorToken::Surface, 0.94);
                if let Ok(veil_brush) = unsafe { target.CreateSolidColorBrush(&veil_color, None) } {
                    unsafe {
                        target.FillRectangle(
                            &theme::rect(body.left, body.top, veil_right, body.bottom),
                            &veil_brush,
                        );
                    }
                }
            }

            // Animated airflow streaks trailing behind the broom.
            let cy = (body.top + body.bottom) * 0.5;
            let air_color = pal_color(ColorToken::Accent, (1.0 - t * 0.6).clamp(0.15, 0.75));
            if let Ok(air_brush) = unsafe { target.CreateSolidColorBrush(&air_color, None) } {
                for i in 0..4 {
                    let y_off = (i as f32 - 1.5) * 16.0 + (t * 14.0 + i as f32 * 1.3).sin() * 3.5;
                    let len = 46.0 + (i as f32 * 11.0);
                    let x1 = sweep_x - 14.0 - (i as f32 * 6.0);
                    let x0 = x1 - len;
                    let y = cy + y_off;
                    unsafe {
                        target.DrawLine(
                            D2D_POINT_2F { x: x0, y },
                            D2D_POINT_2F { x: x1, y: y - 2.0 },
                            &air_brush,
                            2.0,
                            None,
                        );
                    }
                }
            }

            // Crisp vector broom icon sweeping left-to-right.
            let handle_color = pal_color(ColorToken::TextSecondary, 0.95);
            let bristle_color = pal_color(ColorToken::Accent, 0.95);
            let band_color = pal_color(ColorToken::Warning, 0.95);
            let tilt = ((t * 18.0).sin()) * 3.0;
            if let (Ok(hb), Ok(bb), Ok(fb)) = unsafe {
                (
                    target.CreateSolidColorBrush(&handle_color, None),
                    target.CreateSolidColorBrush(&bristle_color, None),
                    target.CreateSolidColorBrush(&band_color, None),
                )
            } {
                unsafe {
                    // Handle angled diagonally from top-left down to ferrule.
                    target.DrawLine(
                        D2D_POINT_2F { x: sweep_x - 22.0 + tilt, y: cy - 34.0 },
                        D2D_POINT_2F { x: sweep_x + 2.0, y: cy + 2.0 },
                        &hb,
                        3.5,
                        None,
                    );
                    // Ferrule / collar band.
                    target.DrawLine(
                        D2D_POINT_2F { x: sweep_x - 7.0, y: cy + 5.0 },
                        D2D_POINT_2F { x: sweep_x + 11.0, y: cy - 2.0 },
                        &fb,
                        4.0,
                        None,
                    );
                    // Bristle fan (5 flared strokes).
                    for b in -2..=2 {
                        let bf = b as f32;
                        let sx = sweep_x + 2.0 + bf * 2.4;
                        let sy = cy + 2.0 - bf * 0.9;
                        let ex = sweep_x + 12.0 + bf * 5.2 - tilt * 0.6;
                        let ey = cy + 24.0 - bf * 1.4;
                        target.DrawLine(
                            D2D_POINT_2F { x: sx, y: sy },
                            D2D_POINT_2F { x: ex, y: ey },
                            &bb,
                            2.2,
                            None,
                        );
                    }
                }
            }
        }

        // Scrollbar (visual only; the wheel and keyboard handle scrolling).
        let total_rows = model.row_count as i32;
        if total_rows > visible_rows && visible_rows > 0 {
            let track_left = frame.right - theme::K_SCROLLBAR_INSET;
            let track = theme::rect(
                track_left,
                body.top + theme::SPACE_1,
                track_left + theme::K_SCROLLBAR_WIDTH,
                body.bottom - theme::SPACE_1,
            );
            if !theme::is_empty(track) {
                let radius = theme::K_SCROLLBAR_WIDTH * 0.5;
                self.fill_round_rect(track, radius, ColorToken::BorderSubtle);
                let thumb_height = theme::SPACE_5
                    .max(theme::height(track) * visible_rows as f32 / total_rows as f32);
                let max_scroll = (total_rows - visible_rows) as f32;
                let fraction = if max_scroll > 0.0 {
                    model.scroll_offset.max(0) as f32 / max_scroll
                } else {
                    0.0
                };
                let thumb_top =
                    track.top + (theme::height(track) - thumb_height) * theme::clamp01(fraction);
                self.fill_round_rect(
                    theme::rect(track.left, thumb_top, track.right, thumb_top + thumb_height),
                    radius,
                    ColorToken::TextTertiary,
                );
            }
        }
        drop(body_clip);
    }

    /// Port of `Renderer::DrawOptionsRail` (contract 3.9), including the compact scroll offset.
    fn draw_options_rail(&self, layout: &Layout, model: &UiModel) {
        if theme::is_empty(layout.options_rail) {
            return;
        }
        let enabled = model.advanced_enabled;
        let rail_offset = layout.rail_scroll_offset.max(0.0);
        let Some(target) = self.target.as_ref() else {
            return;
        };
        {
            // Clip to the rail viewport and translate by the compact-mode scroll offset so cards
            // can never paint over the status strip (contract 3.9).
            let _rail_clip = AxisClip::new(target, layout.options_rail);
            let _rail_scroll =
                TransformScope::new(target, Matrix3x2::translation(0.0, -rail_offset));

            // Transfer card.
            if !theme::is_empty(layout.rail_transfer) {
                let transfer_header = if model.transfer_mode_label.is_empty() {
                    crate::ui::i18n::t("ui.rail_transfer").to_owned()
                } else {
                    format!(
                        "{} \u{00B7} {}",
                        crate::ui::i18n::t("ui.rail_transfer"),
                        model.transfer_mode_label
                    )
                };
                self.draw_card(layout.rail_transfer, Some(&transfer_header));
                if !theme::is_empty(layout.rail_mode) {
                    let selected = if model.mode_index == 1 { 1 } else { 0 };
                    let mode_enabled = enabled && !model.is_delete && !model.is_verify && !model.is_sync;
                    self.draw_segmented(
                        layout.rail_mode,
                        &[crate::ui::i18n::t("ui.copy"), crate::ui::i18n::t("ui.move")],
                        selected,
                        mode_enabled,
                        self.is_focused(UiHit::RailModeCopy, model)
                            || self.is_focused(UiHit::RailModeMove, model),
                        mode_index_from_hit(model.hovered),
                        mode_index_from_hit(model.pressed),
                        false,
                    );
                }
                self.draw_string(
                    crate::ui::i18n::t("ui.if_exists"),
                    FontRole::Caption,
                    TextAlign::Leading,
                    theme::rect(
                        layout.rail_transfer.left + theme::K_CARD_PADDING,
                        layout.rail_transfer.top + theme::K_RAIL_POLICY_CAPTION_TOP,
                        layout.rail_transfer.right - theme::K_CARD_PADDING,
                        layout.rail_transfer.top
                            + theme::K_RAIL_POLICY_CAPTION_TOP
                            + theme::TEXT_CAPTION.line_height,
                    ),
                    ColorToken::TextSecondary,
                    true,
                    false,
                );
                if !theme::is_empty(layout.rail_policy) {
                    let selected = model.policy_index.clamp(0, 2);
                    let policy_enabled = enabled && !model.is_delete && !model.is_verify && !model.is_sync;
                    self.draw_segmented(
                        layout.rail_policy,
                        &[
                            crate::ui::i18n::t("policy.overwrite"),
                            crate::ui::i18n::t("policy.skip"),
                            crate::ui::i18n::t("policy.rename"),
                        ],
                        selected,
                        policy_enabled,
                        self.is_focused(UiHit::RailPolicyOverwrite, model)
                            || self.is_focused(UiHit::RailPolicySkip, model)
                            || self.is_focused(UiHit::RailPolicyRename, model),
                        policy_index_from_hit(model.hovered),
                        policy_index_from_hit(model.pressed),
                        true,
                    );
                }
            }

            // Copy options card.
            if !theme::is_empty(layout.rail_options) {
                self.draw_card(layout.rail_options, Some(crate::ui::i18n::t("ui.copy_options")));
                let verify_enabled = enabled && !model.is_delete && !model.is_verify;
                let meta_enabled = enabled && !model.is_delete && !model.is_verify;
                self.draw_checkbox(
                    layout.rail_verify,
                    crate::ui::i18n::t("ui.opt_verify"),
                    model.has_verify,
                    verify_enabled,
                    self.is_focused(UiHit::RailVerify, model),
                    self.state_for(UiHit::RailVerify, verify_enabled, model),
                );
                self.draw_checkbox(
                    layout.rail_timestamps,
                    crate::ui::i18n::t("ui.opt_timestamps"),
                    model.has_timestamps,
                    meta_enabled,
                    self.is_focused(UiHit::RailTimestamps, model),
                    self.state_for(UiHit::RailTimestamps, meta_enabled, model),
                );
                self.draw_checkbox(
                    layout.rail_attributes,
                    crate::ui::i18n::t("ui.opt_attributes"),
                    model.has_attributes,
                    meta_enabled,
                    self.is_focused(UiHit::RailAttributes, model),
                    self.state_for(UiHit::RailAttributes, meta_enabled, model),
                );
                self.draw_checkbox(
                    layout.rail_acl,
                    crate::ui::i18n::t("ui.opt_acl"),
                    model.has_acl,
                    meta_enabled,
                    self.is_focused(UiHit::RailAcl, model),
                    self.state_for(UiHit::RailAcl, meta_enabled, model),
                );
            }

            // Performance card.
            if !theme::is_empty(layout.rail_performance) {
                self.draw_card(layout.rail_performance, Some(crate::ui::i18n::t("ui.performance")));
                let mut minus = layout.rail_workers_minus;
                let mut value = layout.rail_workers_value;
                let mut plus = layout.rail_workers_plus;
                if theme::is_empty(minus) && !theme::is_empty(layout.rail_workers) {
                    minus = theme::rect(
                        layout.rail_workers.left,
                        layout.rail_workers.top,
                        layout.rail_workers.left + theme::K_STEPPER_BUTTON_WIDTH,
                        layout.rail_workers.top + theme::K_STEPPER_BUTTON_WIDTH,
                    );
                    value = theme::rect(
                        minus.right,
                        minus.top,
                        minus.right + theme::K_STEPPER_VALUE_WIDTH,
                        minus.bottom,
                    );
                    plus = theme::rect(
                        value.right,
                        value.top,
                        value.right + theme::K_STEPPER_BUTTON_WIDTH,
                        value.bottom,
                    );
                }
                if !theme::is_empty(minus) && !theme::is_empty(value) && !theme::is_empty(plus) {
                    self.draw_stepper(minus, value, plus, model);
                    if !theme::is_empty(layout.rail_workers)
                        && theme::width(layout.rail_workers) >= theme::K_STEPPER_WIDTH
                    {
                        self.draw_string(
                            crate::ui::i18n::t("ui.auto_workers"),
                            FontRole::Caption,
                            TextAlign::Leading,
                            theme::rect(
                                plus.right + theme::SPACE_2,
                                plus.top + theme::SPACE_2,
                                layout.rail_performance.right - theme::K_CARD_PADDING,
                                plus.top + theme::SPACE_2 + theme::TEXT_CAPTION.line_height,
                            ),
                            ColorToken::TextSecondary,
                            true,
                            false,
                        );
                    }
                }
            }
        } // rail clip/scroll scope

        // Compact-mode rail scrollbar (contract 3.9). Content height is the lowest card bottom.
        let mut content_bottom = layout.options_rail.top;
        content_bottom = content_bottom.max(layout.rail_transfer.bottom);
        content_bottom = content_bottom.max(layout.rail_options.bottom);
        content_bottom = content_bottom.max(layout.rail_performance.bottom);
        let content_height = content_bottom - layout.options_rail.top;
        let viewport_height = theme::height(layout.options_rail);
        if content_height > viewport_height + 1.0 {
            let track_left = layout.options_rail.right - theme::K_SCROLLBAR_INSET;
            let track = theme::rect(
                track_left,
                layout.options_rail.top + theme::SPACE_1,
                track_left + theme::K_SCROLLBAR_WIDTH,
                layout.options_rail.bottom - theme::SPACE_1,
            );
            if !theme::is_empty(track) {
                let radius = theme::K_SCROLLBAR_WIDTH * 0.5;
                self.fill_round_rect(track, radius, ColorToken::BorderSubtle);
                let thumb_height =
                    theme::SPACE_5.max(theme::height(track) * viewport_height / content_height);
                let max_scroll = content_height - viewport_height;
                let fraction = if max_scroll > 0.0 {
                    theme::clamp01(rail_offset / max_scroll)
                } else {
                    0.0
                };
                let thumb_top = track.top + (theme::height(track) - thumb_height) * fraction;
                self.fill_round_rect(
                    theme::rect(track.left, thumb_top, track.right, thumb_top + thumb_height),
                    radius,
                    ColorToken::TextTertiary,
                );
            }
        }
    }

    /// Compatibility path only: the pre-layout-rewrite Advanced panel. The new layout replaces it
    /// with the options rail, so nothing here is drawn once `options_rail` exists.
    fn draw_legacy_advanced(&self, layout: &Layout, model: &UiModel) {
        if !theme::is_empty(layout.options_rail) {
            return;
        }
        if theme::is_empty(layout.advanced_panel) && theme::is_empty(layout.advanced_toggle) {
            return;
        }
        let enabled = model.advanced_enabled;

        if !theme::is_empty(layout.advanced_toggle) {
            let toggle_token = if self.is_focused(UiHit::AdvancedToggle, model) {
                ColorToken::TextPrimary
            } else {
                ColorToken::TextSecondary
            };
            self.draw_string(
                if model.advanced_open {
                    "\u{25BE} Advanced"
                } else {
                    "\u{25B8} Advanced"
                },
                FontRole::BodyStrong,
                TextAlign::Leading,
                layout.advanced_toggle,
                toggle_token,
                true,
                false,
            );
        }
        if !model.advanced_open || theme::is_empty(layout.advanced_panel) {
            return;
        }

        self.draw_card(layout.advanced_panel, None);
        self.draw_checkbox(
            layout.advanced_verify,
            "Verify after copy",
            model.has_verify,
            enabled,
            self.is_focused(UiHit::AdvancedVerify, model),
            self.state_for(UiHit::AdvancedVerify, enabled, model),
        );
        self.draw_checkbox(
            layout.advanced_timestamps,
            "Preserve timestamps",
            model.has_timestamps,
            enabled,
            self.is_focused(UiHit::AdvancedTimestamps, model),
            self.state_for(UiHit::AdvancedTimestamps, enabled, model),
        );
        self.draw_checkbox(
            layout.advanced_attributes,
            "Preserve attributes",
            model.has_attributes,
            enabled,
            self.is_focused(UiHit::AdvancedAttributes, model),
            self.state_for(UiHit::AdvancedAttributes, enabled, model),
        );
        self.draw_checkbox(
            layout.advanced_acl,
            "Preserve ACL/owner",
            model.has_acl,
            enabled,
            self.is_focused(UiHit::AdvancedAcl, model),
            self.state_for(UiHit::AdvancedAcl, enabled, model),
        );

        if !theme::is_empty(layout.advanced_policy) {
            let labels = ["Overwrite", "Skip", "Rename"];
            let selected = model.policy_index.clamp(0, 2) as usize;
            self.draw_string(
                "Same name:",
                FontRole::Caption,
                TextAlign::Trailing,
                theme::rect(
                    layout.advanced_policy.left - theme::K_LEGACY_LABEL_COLUMN_WIDTH,
                    layout.advanced_policy.top,
                    layout.advanced_policy.left - theme::K_LEGACY_LABEL_GAP,
                    layout.advanced_policy.bottom,
                ),
                ColorToken::TextSecondary,
                true,
                false,
            );
            self.draw_button(
                layout.advanced_policy,
                labels[selected],
                ButtonKind::Secondary,
                self.state_for(UiHit::AdvancedPolicy, enabled, model),
                self.is_focused(UiHit::AdvancedPolicy, model),
                enabled,
                false,
            );
        }

        if !theme::is_empty(layout.advanced_workers_minus)
            && !theme::is_empty(layout.advanced_workers_plus)
        {
            let workers = model.workers.clamp(0, theme::K_STEPPER_MAX as i32);
            let can_decrease = enabled && workers > 0;
            let can_increase = enabled && workers < theme::K_STEPPER_MAX as i32;
            self.draw_string(
                "Workers:",
                FontRole::Caption,
                TextAlign::Trailing,
                theme::rect(
                    layout.advanced_workers_minus.left - theme::K_LEGACY_LABEL_COLUMN_WIDTH,
                    layout.advanced_workers_minus.top,
                    layout.advanced_workers_minus.left - theme::K_LEGACY_LABEL_GAP,
                    layout.advanced_workers_minus.bottom,
                ),
                ColorToken::TextSecondary,
                true,
                false,
            );
            self.draw_button(
                layout.advanced_workers_minus,
                "",
                ButtonKind::Secondary,
                self.state_for(UiHit::AdvancedWorkersMinus, can_decrease, model),
                self.is_focused(UiHit::AdvancedWorkersMinus, model),
                can_decrease,
                false,
            );
            self.draw_stepper_glyph(
                layout.advanced_workers_minus,
                false,
                if can_decrease {
                    ColorToken::TextPrimary
                } else {
                    ColorToken::TextDisabled
                },
            );
            self.draw_button(
                layout.advanced_workers_plus,
                "",
                ButtonKind::Secondary,
                self.state_for(UiHit::AdvancedWorkersPlus, can_increase, model),
                self.is_focused(UiHit::AdvancedWorkersPlus, model),
                can_increase,
                false,
            );
            self.draw_stepper_glyph(
                layout.advanced_workers_plus,
                true,
                if can_increase {
                    ColorToken::TextPrimary
                } else {
                    ColorToken::TextDisabled
                },
            );
            let value_text = if workers == 0 {
                "Auto".to_string()
            } else {
                workers.to_string()
            };
            self.draw_string(
                &value_text,
                FontRole::BodyStrong,
                TextAlign::Center,
                theme::rect(
                    layout.advanced_workers_minus.right + theme::SPACE_1,
                    layout.advanced_workers_minus.top,
                    layout.advanced_workers_plus.left - theme::SPACE_1,
                    layout.advanced_workers_minus.bottom,
                ),
                if enabled {
                    ColorToken::TextPrimary
                } else {
                    ColorToken::TextDisabled
                },
                false,
                true,
            );
        }
    }

    /// Port of `Renderer::DrawStatusStrip` (contract 3.10).
    fn draw_status_strip(&self, layout: &Layout, model: &UiModel) {
        let strip = if !theme::is_empty(layout.action_strip) {
            layout.action_strip
        } else {
            layout.status_strip
        };
        if theme::is_empty(strip) {
            return;
        }
        self.fill_rect(
            theme::rect(
                strip.left,
                strip.top,
                strip.right,
                strip.top + theme::STROKE_DIVIDER,
            ),
            ColorToken::BorderSubtle,
        );

        if !theme::is_empty(layout.progress_track) {
            let fill = if model.failed {
                ColorToken::Danger
            } else if model.cancelled {
                ColorToken::Warning
            } else if model.paused {
                ColorToken::ProgressPaused
            } else {
                ColorToken::ProgressFill
            };
            if model.file_progress01 > 0.0 && model.running {
                let track = layout.progress_track;
                let mid_y = (track.top + track.bottom) * 0.5;
                let file_track = theme::rect(track.left, track.top, track.right, mid_y - 0.5);
                let total_track = theme::rect(track.left, mid_y + 0.5, track.right, track.bottom);
                self.draw_progress_bar(file_track, model.file_progress01, ColorToken::Accent);
                self.draw_progress_bar(total_track, model.progress01, fill);
            } else {
                self.draw_progress_bar(layout.progress_track, model.progress01, fill);
            }
        }

        if !theme::is_empty(layout.progress_percent) {
            let show_percent =
                model.running || model.failed || model.cancelled || model.progress01 > 0.0;
            if show_percent {
                self.draw_string(
                    &percent_text(model.progress01),
                    FontRole::CaptionStrong,
                    TextAlign::Trailing,
                    layout.progress_percent,
                    ColorToken::TextPrimary,
                    false,
                    true,
                );
            }
        }

        // State + detail: the new layout provides the rects; the legacy strip derives them.
        let mut state_rect = layout.state_text;
        let mut detail_rect = layout.detail_text;
        if theme::is_empty(state_rect) {
            let track_left = if !theme::is_empty(layout.progress_track) {
                layout.progress_track.left
            } else {
                strip.left + theme::SPACE_3
            };
            let mut limit = strip.right - theme::SPACE_3;
            for action in [
                layout.pause_button,
                layout.resume_button,
                layout.cancel_button,
            ] {
                if !theme::is_empty(action) && action.left > track_left {
                    limit = limit.min(action.left - theme::SPACE_3);
                }
            }
            let state_top = if !theme::is_empty(layout.progress_track) {
                layout.progress_track.bottom + theme::SPACE_1
            } else {
                strip.top + theme::SPACE_2
            };
            state_rect = theme::rect(
                track_left,
                state_top,
                limit,
                state_top + theme::K_LEGACY_STATE_HEIGHT,
            );
            detail_rect = theme::rect(
                track_left,
                state_rect.bottom + theme::K_LEGACY_DETAIL_GAP,
                limit,
                state_rect.bottom + theme::K_LEGACY_DETAIL_GAP + theme::TEXT_CAPTION.line_height,
            );
        }

        if !model.state_text.is_empty() {
            self.draw_string(
                &model.state_text,
                FontRole::BodyStrong,
                TextAlign::Leading,
                state_rect,
                ColorToken::TextPrimary,
                true,
                false,
            );
        }
        let detail = detail_text(model);
        if !detail.is_empty() {
            self.draw_string(
                &detail,
                FontRole::Caption,
                TextAlign::Leading,
                detail_rect,
                ColorToken::TextSecondary,
                true,
                true,
            );
        }

        let new_actions = !theme::is_empty(layout.action_copy)
            || !theme::is_empty(layout.action_move)
            || !theme::is_empty(layout.action_pause)
            || !theme::is_empty(layout.action_resume)
            || !theme::is_empty(layout.action_cancel);
        if new_actions {
            if model.running {
                if model.paused {
                    self.draw_button(
                        layout.action_resume,
                        crate::ui::i18n::t("ui.resume"),
                        ButtonKind::Primary,
                        self.state_for(UiHit::Resume, model.can_resume, model),
                        self.is_focused(UiHit::Resume, model),
                        model.can_resume,
                        false,
                    );
                } else {
                    self.draw_button(
                        layout.action_pause,
                        crate::ui::i18n::t("ui.pause"),
                        ButtonKind::Primary,
                        self.state_for(UiHit::Pause, model.can_pause, model),
                        self.is_focused(UiHit::Pause, model),
                        model.can_pause,
                        false,
                    );
                }
                // Cancel stays secondary with danger text so a stray Enter cannot cancel a copy.
                self.draw_button(
                    layout.action_cancel,
                    crate::ui::i18n::t("ui.cancel"),
                    ButtonKind::Secondary,
                    self.state_for(UiHit::Cancel, model.can_cancel, model),
                    self.is_focused(UiHit::Cancel, model),
                    model.can_cancel,
                    true,
                );
            } else if model.is_delete {
                let delete_label = crate::ui::i18n::t("ui.delete");
                let action_rect = if !theme::is_empty(layout.action_move) {
                    theme::rect(
                        layout.action_copy.left,
                        layout.action_copy.top,
                        layout.action_move.right,
                        layout.action_copy.bottom,
                    )
                } else {
                    layout.action_copy
                };
                self.draw_button(
                    action_rect,
                    if delete_label.is_empty() { "Delete" } else { &delete_label },
                    ButtonKind::Danger,
                    self.state_for(UiHit::Copy, model.can_start, model),
                    self.is_focused(UiHit::Copy, model),
                    model.can_start,
                    false,
                );
            } else if model.is_verify {
                let verify_label = crate::ui::i18n::t("ui.verify_action");
                let action_rect = if !theme::is_empty(layout.action_move) {
                    theme::rect(
                        layout.action_copy.left,
                        layout.action_copy.top,
                        layout.action_move.right,
                        layout.action_copy.bottom,
                    )
                } else {
                    layout.action_copy
                };
                self.draw_button(
                    action_rect,
                    if verify_label.is_empty() { "Verify" } else { &verify_label },
                    ButtonKind::Primary,
                    self.state_for(UiHit::Copy, model.can_start, model),
                    self.is_focused(UiHit::Copy, model),
                    model.can_start,
                    false,
                );
            } else if model.is_sync {
                let sync_label = crate::ui::i18n::t("ui.sync_action");
                let action_rect = if !theme::is_empty(layout.action_move) {
                    theme::rect(
                        layout.action_copy.left,
                        layout.action_copy.top,
                        layout.action_move.right,
                        layout.action_copy.bottom,
                    )
                } else {
                    layout.action_copy
                };
                self.draw_button(
                    action_rect,
                    if sync_label.is_empty() { "Sync" } else { &sync_label },
                    ButtonKind::Primary,
                    self.state_for(UiHit::Copy, model.can_start, model),
                    self.is_focused(UiHit::Copy, model),
                    model.can_start,
                    false,
                );
            } else {
                let copy_kind = if model.is_move_mode {
                    ButtonKind::Secondary
                } else {
                    ButtonKind::Primary
                };
                let move_kind = if model.is_move_mode {
                    ButtonKind::Primary
                } else {
                    ButtonKind::Secondary
                };
                self.draw_button(
                    layout.action_copy,
                    crate::ui::i18n::t("ui.copy"),
                    copy_kind,
                    self.state_for(UiHit::Copy, model.can_start, model),
                    self.is_focused(UiHit::Copy, model),
                    model.can_start,
                    false,
                );
                self.draw_button(
                    layout.action_move,
                    crate::ui::i18n::t("ui.move"),
                    move_kind,
                    self.state_for(UiHit::Move, model.can_start, model),
                    self.is_focused(UiHit::Move, model),
                    model.can_start,
                    false,
                );
            }
        } else {
            // Legacy layout: all five action rects exist and stay hit-testable, so all are drawn.
            if model.is_delete {
                let delete_label = crate::ui::i18n::t("ui.delete");
                self.draw_button(
                    layout.copy_button,
                    if delete_label.is_empty() { "Delete" } else { &delete_label },
                    ButtonKind::Danger,
                    self.state_for(UiHit::Copy, model.can_start, model),
                    self.is_focused(UiHit::Copy, model),
                    model.can_start,
                    false,
                );
            } else if model.is_verify {
                let verify_label = crate::ui::i18n::t("ui.verify_action");
                self.draw_button(
                    layout.copy_button,
                    if verify_label.is_empty() { "Verify" } else { &verify_label },
                    ButtonKind::Primary,
                    self.state_for(UiHit::Copy, model.can_start, model),
                    self.is_focused(UiHit::Copy, model),
                    model.can_start,
                    false,
                );
            } else if model.is_sync {
                let sync_label = crate::ui::i18n::t("ui.sync_action");
                self.draw_button(
                    layout.copy_button,
                    if sync_label.is_empty() { "Sync" } else { &sync_label },
                    ButtonKind::Primary,
                    self.state_for(UiHit::Copy, model.can_start, model),
                    self.is_focused(UiHit::Copy, model),
                    model.can_start,
                    false,
                );
            } else {
                let copy_kind = if model.is_move_mode {
                    ButtonKind::Secondary
                } else {
                    ButtonKind::Primary
                };
                let move_kind = if model.is_move_mode {
                    ButtonKind::Primary
                } else {
                    ButtonKind::Secondary
                };
                self.draw_button(
                    layout.copy_button,
                    crate::ui::i18n::t("ui.copy"),
                    copy_kind,
                    self.state_for(UiHit::Copy, model.can_start, model),
                    self.is_focused(UiHit::Copy, model),
                    model.can_start,
                    false,
                );
                self.draw_button(
                    layout.move_button,
                    crate::ui::i18n::t("ui.move"),
                    move_kind,
                    self.state_for(UiHit::Move, model.can_start, model),
                    self.is_focused(UiHit::Move, model),
                    model.can_start,
                    false,
                );
            }
            self.draw_button(
                layout.pause_button,
                crate::ui::i18n::t("ui.pause"),
                ButtonKind::Primary,
                self.state_for(UiHit::Pause, model.can_pause, model),
                self.is_focused(UiHit::Pause, model),
                model.can_pause,
                false,
            );
            self.draw_button(
                layout.resume_button,
                crate::ui::i18n::t("ui.resume"),
                ButtonKind::Primary,
                self.state_for(UiHit::Resume, model.can_resume, model),
                self.is_focused(UiHit::Resume, model),
                model.can_resume,
                false,
            );
            self.draw_button(
                layout.cancel_button,
                crate::ui::i18n::t("ui.cancel"),
                ButtonKind::Secondary,
                self.state_for(UiHit::Cancel, model.can_cancel, model),
                self.is_focused(UiHit::Cancel, model),
                model.can_cancel,
                true,
            );
            if !theme::is_empty(layout.move_button) && !theme::is_empty(layout.status_strip) {
                self.draw_string(
                    "Ctrl/Shift click to multi-select.  Drag files or folders onto the window.",
                    FontRole::Caption,
                    TextAlign::Leading,
                    theme::rect(
                        layout.move_button.right + theme::SPACE_4,
                        layout.copy_button.top,
                        layout.status_strip.right - theme::SPACE_3,
                        layout.copy_button.bottom,
                    ),
                    ColorToken::TextSecondary,
                    true,
                    false,
                );
            }
        }
    }

    // ---- Primitives -------------------------------------------------------------------------

    fn fill_rect(&self, rect: D2D_RECT_F, token: ColorToken) {
        if theme::is_empty(rect) {
            return;
        }
        let (Some(target), Some(brush)) = (self.target.as_ref(), self.brush(token)) else {
            return;
        };
        // SAFETY: the render target and brush are alive; the rect is a DIP rectangle.
        unsafe {
            let _ = target.FillRectangle(&rect, brush);
        }
    }

    fn fill_round_rect(&self, rect: D2D_RECT_F, radius: f32, token: ColorToken) {
        if theme::is_empty(rect) {
            return;
        }
        let clamped = radius.min(theme::width(rect).min(theme::height(rect)) * 0.5);
        // Liquid Glass cards across ALL tabs & modals: uses the cached/live blurred backdrop + tint/rim.
        if matches!(
            token,
            ColorToken::Surface
                | ColorToken::SurfaceRaised
                | ColorToken::SurfaceHover
                | ColorToken::SurfaceSunken
        ) {
            if let Some(target) = self.target.as_ref() {
                let is_hover = matches!(token, ColorToken::SurfaceHover);
                if self
                    .liquid_glass
                    .draw_surface_ex(target, rect, clamped, self.dpi, is_hover)
                {
                    return;
                }
                // In Windows 11 Mica / Mica Alt / Acrylic mode, paint translucent elevated
                // cards so the live desktop blur shines softly through cards as well as canvas.
                let sys_backdrop = self
                    .d2d_backend
                    .as_ref()
                    .map(|b| b.uses_composition_alpha)
                    .unwrap_or(false)
                    && matches!(self.backdrop_material.as_str(), "mica" | "mica_alt" | "acrylic");
                if sys_backdrop {
                    let rgb = self.palette_colors[self.active_palette].colors
                        [theme::token_index(token)]
                    .rgb;
                    let op = self.sys_surface_opacity.get().clamp(0.0, 1.0);
                    let alpha = match token {
                        ColorToken::SurfaceHover => (0.28 + 0.54 * op).clamp(0.24, 0.82),
                        ColorToken::SurfaceSunken => (0.18 + 0.48 * op).clamp(0.16, 0.68),
                        _ => (0.22 + 0.52 * op).clamp(0.20, 0.76),
                    };
                    if let Some(br) = self.overlay_brush(rgb, alpha) {
                        let rounded = D2D1_ROUNDED_RECT {
                            rect,
                            radiusX: clamped,
                            radiusY: clamped,
                        };
                        unsafe {
                            target.FillRoundedRectangle(&rounded, &br);
                        }
                        return;
                    }
                }
            }
        }
        let (Some(target), Some(brush)) = (self.target.as_ref(), self.brush(token)) else {
            return;
        };
        let rounded = D2D1_ROUNDED_RECT {
            rect,
            radiusX: clamped,
            radiusY: clamped,
        };
        // SAFETY: the render target and brush are alive; the rounded rect is initialized.
        unsafe {
            let _ = target.FillRoundedRectangle(&rounded, brush);
        }
    }

    /// Fills a rounded interactive surface with an accent highlight while preserving Liquid Glass
    /// (and Win11 Mica/Acrylic) frosted translucency instead of turning into an opaque solid box.
    fn fill_glass_accent_round_rect(&self, rect: D2D_RECT_F, radius: f32, hovered: bool) {
        if theme::is_empty(rect) {
            return;
        }
        let sys_backdrop = self
            .d2d_backend
            .as_ref()
            .map(|b| b.uses_composition_alpha)
            .unwrap_or(false)
            && matches!(self.backdrop_material.as_str(), "mica" | "mica_alt" | "acrylic");
        if self.liquid_glass.is_active() || sys_backdrop {
            let base_tok = if hovered {
                ColorToken::SurfaceHover
            } else {
                ColorToken::Surface
            };
            self.fill_round_rect(rect, radius, base_tok);
            let clamped = radius.min(theme::width(rect).min(theme::height(rect)) * 0.5);
            let accent_rgb = self.palette_colors[self.active_palette].colors
                [theme::token_index(ColorToken::Accent)]
            .rgb;
            let wash_alpha = if hovered { 0.16 } else { 0.12 };
            if let (Some(target), Some(br)) = (
                self.target.as_ref(),
                self.overlay_brush(accent_rgb, wash_alpha),
            ) {
                let rounded = D2D1_ROUNDED_RECT {
                    rect,
                    radiusX: clamped,
                    radiusY: clamped,
                };
                unsafe {
                    target.FillRoundedRectangle(&rounded, &br);
                }
            }
        } else {
            self.fill_round_rect(rect, radius, ColorToken::AccentSubtle);
        }
    }

    /// Always fills a rounded rectangle with an opaque solid resolved color, bypassing Liquid
    /// Glass and Acrylic translucency. Used for input frames hosting native Win32 `EDIT` child
    /// HWNDs so their outer rounded background matches `WM_CTLCOLOREDIT` pixel-for-pixel with
    /// zero inner grey box seam.
    fn fill_solid_round_rect(&self, rect: D2D_RECT_F, radius: f32, token: ColorToken) {
        if theme::is_empty(rect) {
            return;
        }
        let clamped = radius.min(theme::width(rect).min(theme::height(rect)) * 0.5);
        let (Some(target), Some(brush)) = (self.target.as_ref(), self.brush(token)) else {
            return;
        };
        let rounded = D2D1_ROUNDED_RECT {
            rect,
            radiusX: clamped,
            radiusY: clamped,
        };
        unsafe {
            // Native EDIT backgrounds are opaque, including on a translucent backdrop.
            let color = brush.GetColor();
            let opacity = brush.GetOpacity();
            let mut opaque = color;
            opaque.a = 1.0;
            brush.SetColor(&opaque);
            brush.SetOpacity(1.0);
            target.FillRoundedRectangle(&rounded, brush);
            brush.SetOpacity(opacity);
            brush.SetColor(&color);
        }
    }

    /// Port of `Renderer::StrokeRect`. Every component in contract 3 strokes a rounded rectangle,
    /// so this primitive has no caller yet; it stays for parity with the C++ `Renderer.h`.
    #[allow(dead_code)]
    fn stroke_rect(&self, rect: D2D_RECT_F, token: ColorToken, width: f32) {
        if theme::is_empty(rect) {
            return;
        }
        let (Some(target), Some(brush)) = (self.target.as_ref(), self.brush(token)) else {
            return;
        };
        // SAFETY: the render target and brush are alive; a solid stroke style is used.
        unsafe {
            let _ = target.DrawRectangle(&rect, brush, width, None::<&ID2D1StrokeStyle>);
        }
    }

    fn stroke_round_rect(&self, rect: D2D_RECT_F, radius: f32, token: ColorToken, width: f32) {
        if theme::is_empty(rect) {
            return;
        }
        let (Some(target), Some(brush)) = (self.target.as_ref(), self.brush(token)) else {
            return;
        };
        let clamped = radius.min(theme::width(rect).min(theme::height(rect)) * 0.5);
        let rounded = D2D1_ROUNDED_RECT {
            rect,
            radiusX: clamped,
            radiusY: clamped,
        };
        // SAFETY: the render target and brush are alive; the rounded rect is initialized.
        unsafe {
            let _ = target.DrawRoundedRectangle(&rounded, brush, width, None::<&ID2D1StrokeStyle>);
        }
    }

    /// Port of `Renderer::DrawCard`: elevation.1 shadow, surface fill, subtle border, optional
    /// 12/600 group label at +8.
    fn draw_card(&self, rect: D2D_RECT_F, title: Option<&str>) {
        if theme::is_empty(rect) {
            return;
        }
        if !self.high_contrast {
            self.fill_round_rect(
                theme::rect(
                    rect.left,
                    rect.top + theme::ELEVATION_1_OFFSET_Y,
                    rect.right,
                    rect.bottom + theme::ELEVATION_1_OFFSET_Y,
                ),
                theme::RADIUS_LG,
                ColorToken::Shadow,
            );
        }
        self.fill_round_rect(rect, theme::RADIUS_LG, ColorToken::Surface);
        self.stroke_round_rect(
            rect,
            theme::RADIUS_LG,
            ColorToken::BorderSubtle,
            theme::STROKE_CONTROL,
        );
        if let Some(title) = title {
            self.draw_string(
                title,
                FontRole::CaptionStrong,
                TextAlign::Leading,
                theme::rect(
                    rect.left + theme::K_CARD_PADDING,
                    rect.top + theme::K_CARD_PADDING,
                    rect.right - theme::K_CARD_PADDING,
                    rect.top + theme::K_CARD_PADDING + theme::TEXT_CAPTION_STRONG.line_height,
                ),
                ColorToken::TextSecondary,
                true,
                false,
            );
        }
    }

    /// Port of `Renderer::DrawString`. Ellipsis and tabular figures need a text layout; the
    /// typography and trimming-sign objects are created once (device independent) and reused.
    fn draw_string(
        &self,
        text: &str,
        role: FontRole,
        align: TextAlign,
        rect: D2D_RECT_F,
        token: ColorToken,
        ellipsis: bool,
        tabular: bool,
    ) {
        if text.is_empty() || theme::is_empty(rect) {
            return;
        }
        let (Some(target), Some(format), Some(brush)) = (
            self.target.as_ref(),
            self.format(role, align),
            self.brush(token),
        ) else {
            return;
        };
        let wide = to_wide(text);

        if !ellipsis && !tabular {
            // SAFETY: the render target, text format and brush are alive.
            unsafe {
                let _ = target.DrawText(
                    &wide,
                    format,
                    &rect,
                    brush,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }
            return;
        }

        let max_w = theme::width(rect);
        let max_h = theme::height(rect);
        let cache_key = crate::ui::d2d_backend::TextLayoutKey {
            text: text.to_owned(),
            role: role as u8,
            align: align as u8,
            ellipsis,
            tabular,
            max_w_q: (max_w * 2.0).round() as i32,
            max_h_q: (max_h * 2.0).round() as i32,
        };
        let cached = self.text_layouts.borrow().get(&cache_key);
        let layout = if let Some(hit) = cached {
            Some(hit)
        } else {
            let built = self.write_factory.as_ref().and_then(|factory| {
                // SAFETY: the factory and text format are alive; the size is in DIPs.
                unsafe { factory.CreateTextLayout(&wide, format, max_w, max_h).ok() }
            });
            if let Some(ref built_layout) = built {
                if ellipsis {
                    if let Some(sign) = self.trimming_sign(role) {
                        let trimming = DWRITE_TRIMMING {
                            granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                            delimiter: 0,
                            delimiterCount: 0,
                        };
                        let _ = unsafe { built_layout.SetTrimming(&trimming, sign) };
                    }
                }
                if tabular {
                    if let Some(typography) = self.tabular_figures.as_ref() {
                        let range = DWRITE_TEXT_RANGE {
                            startPosition: 0,
                            length: wide.len() as u32,
                        };
                        let _ = unsafe { built_layout.SetTypography(typography, range) };
                    }
                }
                self.text_layouts
                    .borrow_mut()
                    .insert(cache_key, built_layout.clone());
            }
            built
        };
        let Some(layout) = layout else {
            // SAFETY: same objects as above; fall back to the direct draw path.
            unsafe {
                let _ = target.DrawText(
                    &wide,
                    format,
                    &rect,
                    brush,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }
            return;
        };
        // SAFETY: the render target, layout and brush are alive.
        unsafe {
            let _ = target.DrawTextLayout(
                D2D_POINT_2F {
                    x: rect.left,
                    y: rect.top,
                },
                &layout,
                brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
            );
        }
    }

    /// Measures `text` with the DirectWrite format for `role` (single line, unlimited width).
    ///
    /// Reuses the bounded [`crate::ui::d2d_backend::TextLayoutCache`] so repeated labels (share
    /// code, peer names, buttons) are measured once per font/device generation.
    fn measure_label_width(&self, text: &str, role: FontRole) -> Option<f32> {
        if text.is_empty() {
            return Some(0.0);
        }
        let factory = self.write_factory.as_ref()?;
        let format = self.format(role, TextAlign::Leading)?;
        let wide = to_wide(text);
        let key = crate::ui::d2d_backend::TextLayoutKey {
            text: text.to_owned(),
            role: role as u8,
            align: TextAlign::Leading as u8,
            ellipsis: false,
            tabular: false,
            max_w_q: 16384,
            max_h_q: 16384,
        };
        let cached = self.text_layouts.borrow().get(&key);
        let layout = if let Some(hit) = cached {
            hit
        } else {
            // SAFETY: the factory and text format are alive; the size is in DIPs.
            let built = unsafe { factory.CreateTextLayout(&wide, format, 8192.0, 8192.0).ok()? };
            self.text_layouts.borrow_mut().insert(key, built.clone());
            built
        };
        let mut metrics = DWRITE_TEXT_METRICS::default();
        // SAFETY: the layout is alive and the out-parameter is a valid local.
        unsafe { layout.GetMetrics(&mut metrics).ok()? };
        Some(metrics.widthIncludingTrailingWhitespace)
    }

    /// Next smaller role in the type scale, used by [`Self::draw_string_fit`] instead of clipping.
    fn next_smaller_role(role: FontRole) -> Option<FontRole> {
        match role {
            FontRole::Display => Some(FontRole::Title),
            FontRole::Hero => Some(FontRole::Title),
            FontRole::Title => Some(FontRole::PageTitle),
            FontRole::PageTitle => Some(FontRole::Subtitle),
            FontRole::Subtitle => Some(FontRole::BodyStrong),
            FontRole::BodyStrong => Some(FontRole::Body),
            FontRole::Body | FontRole::BodyWrap => Some(FontRole::CaptionStrong),
            FontRole::CaptionStrong => Some(FontRole::Caption),
            FontRole::Caption => Some(FontRole::Micro),
            FontRole::Micro | FontRole::Percent => None,
        }
    }

    /// Draws a label without ever hard-clipping it mid-glyph.
    ///
    /// `Shrink` keeps the largest role from the requested one downwards that fits `rect`; if even
    /// the smallest role overflows, the last role is drawn with character trimming (ellipsis).
    /// `Wrap` wraps at word boundaries and clips only whole trailing lines (use for hints/bodies,
    /// with enough reserved height).
    fn draw_string_fit(
        &self,
        text: &str,
        role: FontRole,
        align: TextAlign,
        rect: D2D_RECT_F,
        token: ColorToken,
        mode: FitMode,
    ) {
        if text.is_empty() || theme::is_empty(rect) {
            return;
        }
        if mode == FitMode::Wrap {
            self.draw_string(text, FontRole::BodyWrap, align, rect, token, true, false);
            return;
        }
        let available = theme::width(rect);
        let mut chosen = role;
        loop {
            match self.measure_label_width(text, chosen) {
                Some(width) if width <= available || Self::next_smaller_role(chosen).is_none() => {
                    break;
                }
                _ => match Self::next_smaller_role(chosen) {
                    Some(smaller) => chosen = smaller,
                    None => break,
                },
            }
        }
        self.draw_string(text, chosen, align, rect, token, true, false);
    }

    /// Port of `Renderer::DrawFocusRing`: 2-DIP focusOuter outside the control plus a 1-DIP
    /// focusInner (contract 3). High contrast uses a single 2-DIP highlight ring (contract 5.4).
    fn draw_focus_ring(&self, rect: D2D_RECT_F, radius: f32) {
        if theme::is_empty(rect) {
            return;
        }
        if self.high_contrast {
            self.stroke_round_rect(
                theme::inset(rect, -theme::STROKE_CONTROL),
                radius + theme::STROKE_CONTROL,
                ColorToken::FocusOuter,
                theme::STROKE_FOCUS,
            );
        } else {
            self.stroke_round_rect(
                theme::inset(rect, -1.0),
                radius + 1.0,
                ColorToken::Accent,
                1.25,
            );
        }
    }

    /// Port of `Renderer::DrawFocusRingInside`: rows draw the ring inside their own edges so it
    /// cannot overlap a neighbour.
    fn draw_focus_ring_inside(&self, rect: D2D_RECT_F) {
        if theme::is_empty(rect) {
            return;
        }
        self.stroke_round_rect(
            theme::inset(rect, theme::STROKE_CONTROL),
            theme::RADIUS_SM,
            ColorToken::FocusOuter,
            theme::STROKE_FOCUS,
        );
        if !self.high_contrast {
            self.stroke_round_rect(
                theme::inset(rect, theme::STROKE_CONTROL + theme::STROKE_FOCUS),
                theme::RADIUS_SM,
                ColorToken::FocusInner,
                theme::STROKE_FOCUS_INNER,
            );
        }
    }

    /// Port of `Renderer::DrawButton` (contract 3.3).
    fn draw_button(
        &self,
        rect: D2D_RECT_F,
        label: &str,
        kind: ButtonKind,
        mut state: UiState,
        focused: bool,
        enabled: bool,
        danger_text: bool,
    ) {
        if theme::is_empty(rect) {
            return;
        }
        if !enabled {
            state = UiState::Disabled;
        }
        let visual = visual_for(kind, state);
        if visual.fill != ColorToken::Transparent {
            self.fill_round_rect(rect, theme::RADIUS_MD, visual.fill);
        }
        if visual.border != ColorToken::Transparent {
            self.stroke_round_rect(rect, theme::RADIUS_MD, visual.border, theme::STROKE_CONTROL);
        }
        let mut text_token = visual.text;
        if danger_text && enabled {
            text_token = ColorToken::Danger;
        }
        if !label.is_empty() {
            // Use compact horizontal insets (4-8 DIP) so labels never clip or prematurely ellipsize
            // even with custom fonts or larger font sizes.
            let inset = if theme::width(rect) <= 128.0 {
                theme::SPACE_1
            } else {
                theme::SPACE_2
            };
            self.draw_string_fit(
                label,
                FontRole::BodyStrong,
                TextAlign::Center,
                theme::rect(rect.left + inset, rect.top, rect.right - inset, rect.bottom),
                text_token,
                FitMode::Shrink,
            );
        }
        if focused && enabled {
            self.draw_focus_ring(rect, theme::RADIUS_MD);
        }
    }

    /// Port of `Renderer::DrawCheckbox` (contract 3.5: 20x20 box, radius 4, 8-DIP label gap).
    fn draw_checkbox(
        &self,
        rect: D2D_RECT_F,
        label: &str,
        checked: bool,
        enabled: bool,
        focused: bool,
        state: UiState,
    ) {
        if theme::is_empty(rect) {
            return;
        }
        let box_top = rect.top + (theme::height(rect) - theme::K_CHECKBOX_SIZE) * 0.5;
        let checkbox_box = theme::rect(
            rect.left,
            box_top,
            rect.left + theme::K_CHECKBOX_SIZE,
            box_top + theme::K_CHECKBOX_SIZE,
        );

        let mut fill = ColorToken::Surface;
        let mut border = ColorToken::BorderControl;
        let mut glyph = ColorToken::TextOnAccent;
        let mut label_token = ColorToken::TextPrimary;
        if !enabled {
            fill = ColorToken::SurfaceSunken;
            border = ColorToken::BorderSubtle;
            glyph = ColorToken::TextDisabled;
            label_token = ColorToken::TextDisabled;
        } else if state == UiState::Pressed {
            fill = ColorToken::AccentPressed;
            border = ColorToken::AccentPressed;
        } else if checked {
            fill = if state == UiState::Hover {
                ColorToken::AccentHover
            } else {
                ColorToken::Accent
            };
            border = fill;
        } else if state == UiState::Hover {
            border = ColorToken::Accent;
        }

        self.fill_round_rect(checkbox_box, theme::RADIUS_SM, fill);
        self.stroke_round_rect(
            checkbox_box,
            theme::RADIUS_SM,
            border,
            theme::STROKE_CONTROL,
        );
        if checked {
            self.draw_check_glyph(checkbox_box, glyph);
        }
        self.draw_string(
            label,
            FontRole::Body,
            TextAlign::Leading,
            theme::rect(
                checkbox_box.right + theme::K_CHECKBOX_LABEL_GAP,
                rect.top,
                rect.right.max(checkbox_box.right + 140.0),
                rect.bottom,
            ),
            label_token,
            true,
            false,
        );
        if focused && enabled {
            self.draw_focus_ring(checkbox_box, theme::RADIUS_SM);
        }
    }

    /// Port of `Renderer::DrawSegmented` (contract 3.6: 2-DIP inset, 4-DIP gaps).
    fn draw_segmented(
        &self,
        rect: D2D_RECT_F,
        labels: &[&str],
        selected: i32,
        enabled: bool,
        focused: bool,
        hovered_index: i32,
        pressed_index: i32,
        compact_text: bool,
    ) {
        if theme::is_empty(rect) || labels.is_empty() {
            return;
        }
        let count = labels.len() as i32;
        self.fill_round_rect(rect, theme::RADIUS_MD, ColorToken::SurfaceSunken);
        self.stroke_round_rect(
            rect,
            theme::RADIUS_MD,
            ColorToken::BorderSubtle,
            theme::STROKE_CONTROL,
        );

        let inner = theme::inset(rect, theme::K_SEGMENT_INSET);
        let gap = theme::K_SEGMENT_GAP;
        let segment_width = (theme::width(inner) - gap * (count - 1) as f32) / count as f32;
        if segment_width <= 0.0 {
            return;
        }

        for (index, label) in labels.iter().enumerate() {
            let index = index as i32;
            let left = inner.left + index as f32 * (segment_width + gap);
            let segment = theme::rect(left, inner.top, left + segment_width, inner.bottom);
            if index == selected {
                self.fill_round_rect(
                    segment,
                    theme::RADIUS_SM,
                    if enabled {
                        ColorToken::Surface
                    } else {
                        ColorToken::SurfaceSunken
                    },
                );
                self.stroke_round_rect(
                    segment,
                    theme::RADIUS_SM,
                    if enabled {
                        ColorToken::BorderControl
                    } else {
                        ColorToken::BorderSubtle
                    },
                    theme::STROKE_CONTROL,
                );
            } else if enabled && index == pressed_index {
                self.fill_round_rect(segment, theme::RADIUS_SM, ColorToken::AccentSubtle);
            }

            let mut text_token = ColorToken::TextSecondary;
            if !enabled {
                text_token = ColorToken::TextDisabled;
            } else if index == selected || index == hovered_index || index == pressed_index {
                text_token = ColorToken::TextPrimary;
            }
            let role = if compact_text {
                if index == selected {
                    FontRole::CaptionStrong
                } else {
                    FontRole::Caption
                }
            } else if index == selected {
                FontRole::BodyStrong
            } else {
                FontRole::Body
            };
            self.draw_string(
                label,
                role,
                TextAlign::Center,
                segment,
                text_token,
                true,
                false,
            );
        }

        if focused && enabled {
            self.draw_focus_ring(rect, theme::RADIUS_MD);
        }
    }

    /// Port of `Renderer::DrawStepper` (contract 3.7: minus 32, value 64, plus 32).
    fn draw_stepper(
        &self,
        minus: D2D_RECT_F,
        value: D2D_RECT_F,
        plus: D2D_RECT_F,
        model: &UiModel,
    ) {
        let enabled = model.advanced_enabled;
        let workers = model.workers.clamp(0, theme::K_STEPPER_MAX as i32);
        let can_decrease = enabled && workers > 0;
        let can_increase = enabled && workers < theme::K_STEPPER_MAX as i32;

        self.draw_button(
            minus,
            "",
            ButtonKind::Secondary,
            self.state_for(UiHit::RailWorkersMinus, can_decrease, model),
            self.is_focused(UiHit::RailWorkersMinus, model),
            can_decrease,
            false,
        );
        self.draw_stepper_glyph(
            minus,
            false,
            if can_decrease {
                ColorToken::TextPrimary
            } else {
                ColorToken::TextDisabled
            },
        );

        self.draw_button(
            plus,
            "",
            ButtonKind::Secondary,
            self.state_for(UiHit::RailWorkersPlus, can_increase, model),
            self.is_focused(UiHit::RailWorkersPlus, model),
            can_increase,
            false,
        );
        self.draw_stepper_glyph(
            plus,
            true,
            if can_increase {
                ColorToken::TextPrimary
            } else {
                ColorToken::TextDisabled
            },
        );

        if !theme::is_empty(value) {
            self.fill_round_rect(value, theme::RADIUS_MD, ColorToken::Surface);
            self.stroke_round_rect(
                value,
                theme::RADIUS_MD,
                ColorToken::BorderControl,
                theme::STROKE_CONTROL,
            );
            let text = if workers == 0 {
                "Auto".to_string()
            } else {
                workers.to_string()
            };
            self.draw_string(
                &text,
                FontRole::BodyStrong,
                TextAlign::Center,
                value,
                if enabled {
                    ColorToken::TextPrimary
                } else {
                    ColorToken::TextDisabled
                },
                false,
                true,
            );
        }
    }

    /// Port of `Renderer::DrawStepperGlyph`: 12-DIP horizontal line, plus a vertical line for "+".
    fn draw_refresh_arrow(&self, rect: D2D_RECT_F, phase: f32, token: ColorToken) {
        let (Some(target), Some(brush)) = (self.target.as_ref(), self.brush(token)) else {
            return;
        };
        let center_x = (rect.left + rect.right) * 0.5;
        let center_y = (rect.top + rect.bottom) * 0.5;
        let radius = theme::width(rect).min(theme::height(rect)) * 0.22;
        let rotation = phase * std::f32::consts::TAU;
        let point = |angle: f32, r: f32| D2D_POINT_2F {
            x: center_x + (angle + rotation).cos() * r,
            y: center_y + (angle + rotation).sin() * r,
        };
        let line = |a, b| unsafe {
            target.DrawLine(a, b, brush, theme::STROKE_GLYPH, self.round_stroke.as_ref());
        };
        // Draw directly in button coordinates so scrolling and DPI transforms stay active.
        let sweep = 285_f32.to_radians();
        let mut last = point(0.0, radius);
        for segment in 1..=24 {
            let next = point(sweep * segment as f32 / 24.0, radius);
            line(last, next);
            last = next;
        }
        line(last, point(sweep - 0.48, radius * 1.28));
        line(last, point(sweep - 0.48, radius * 0.56));
    }

    fn draw_stepper_glyph(&self, button: D2D_RECT_F, plus: bool, token: ColorToken) {
        if theme::is_empty(button) {
            return;
        }
        let (Some(target), Some(brush)) = (self.target.as_ref(), self.brush(token)) else {
            return;
        };
        let center_x = (button.left + button.right) * 0.5;
        let center_y = (button.top + button.bottom) * 0.5;
        let half = theme::K_GLYPH_SIZE * 0.5;
        let style = self.round_stroke.as_ref();
        // SAFETY: the render target, brush and stroke style are alive.
        unsafe {
            let _ = target.DrawLine(
                D2D_POINT_2F {
                    x: center_x - half,
                    y: center_y,
                },
                D2D_POINT_2F {
                    x: center_x + half,
                    y: center_y,
                },
                brush,
                theme::STROKE_GLYPH,
                style,
            );
            if plus {
                let _ = target.DrawLine(
                    D2D_POINT_2F {
                        x: center_x,
                        y: center_y - half,
                    },
                    D2D_POINT_2F {
                        x: center_x,
                        y: center_y + half,
                    },
                    brush,
                    theme::STROKE_GLYPH,
                    style,
                );
            }
        }
    }

    /// Port of `Renderer::DrawProgressBar`: track plus clamped fill, radius min(4, h/2).
    fn draw_progress_bar(&self, rect: D2D_RECT_F, fraction: f32, fill: ColorToken) {
        if theme::is_empty(rect) {
            return;
        }
        let radius = theme::RADIUS_SM.min(theme::height(rect) * 0.5);
        self.fill_round_rect(rect, radius, ColorToken::ProgressTrack);
        let clamped = theme::clamp01(fraction);
        if clamped <= 0.0 {
            return;
        }
        let fill_rect = theme::rect(
            rect.left,
            rect.top,
            rect.left + theme::width(rect) * clamped,
            rect.bottom,
        );
        let fill_radius = radius.min(theme::width(fill_rect) * 0.5);
        self.fill_round_rect(fill_rect, fill_radius, fill);
    }

    /// Port of `Renderer::DrawCheckGlyph`: vector path (5,10) -> (8.5,13.5) -> (15,6) in a 20x20
    /// box, 2-DIP stroke, round caps/joins (contract 3.5). Not an image or a glyph font.
    fn draw_check_glyph(&self, checkbox_box: D2D_RECT_F, token: ColorToken) {
        let (Some(target), Some(brush)) = (self.target.as_ref(), self.brush(token)) else {
            return;
        };
        let start = D2D_POINT_2F {
            x: checkbox_box.left + 5.0,
            y: checkbox_box.top + 10.0,
        };
        let corner = D2D_POINT_2F {
            x: checkbox_box.left + 8.5,
            y: checkbox_box.top + 13.5,
        };
        let end = D2D_POINT_2F {
            x: checkbox_box.left + 15.0,
            y: checkbox_box.top + 6.0,
        };
        let style = self.round_stroke.as_ref();
        // SAFETY: the render target, brush and stroke style are alive.
        unsafe {
            let _ = target.DrawLine(start, corner, brush, theme::STROKE_GLYPH, style);
            let _ = target.DrawLine(corner, end, brush, theme::STROKE_GLYPH, style);
        }
    }

    /// Port of `Renderer::DrawFolderGlyph`: 12x12 vector folder (tab plus body), no asset.
    fn draw_folder_glyph(&self, rect: D2D_RECT_F, token: ColorToken) {
        if self.brush(token).is_none() {
            return;
        }
        self.fill_rect(
            theme::rect(
                rect.left + 1.0,
                rect.top + 1.0,
                rect.left + 5.0,
                rect.top + 4.0,
            ),
            token,
        );
        self.fill_round_rect(
            theme::rect(
                rect.left + 1.0,
                rect.top + 3.0,
                rect.left + 11.0,
                rect.top + 10.0,
            ),
            1.5,
            token,
        );
    }

    /// Two overlapping rounded rectangles: the Fluent "copy" affordance drawn inside the share
    /// code box (clicking the box copies, so no extra footer button is needed).
    fn draw_copy_glyph(&self, rect: D2D_RECT_F, token: ColorToken) {
        if theme::is_empty(rect) || self.brush(token).is_none() {
            return;
        }
        let back = theme::rect(
            rect.left + 3.0,
            rect.top + 1.0,
            rect.right - 1.0,
            rect.bottom - 3.0,
        );
        self.stroke_round_rect(back, 2.0, token, 1.2);
        let front = theme::rect(
            rect.left + 1.0,
            rect.top + 4.0,
            rect.right - 3.0,
            rect.bottom - 1.0,
        );
        self.fill_round_rect(front, 2.0, ColorToken::SurfaceSunken);
        self.stroke_round_rect(front, 2.0, token, 1.2);
    }

    /// Port of `Renderer::DrawFileGlyph`: 12x12 vector page with a folded corner.
    fn draw_file_glyph(&self, rect: D2D_RECT_F, token: ColorToken) {
        let Some(brush) = self.brush(token) else {
            return;
        };
        let page = theme::rect(
            rect.left + 2.0,
            rect.top + 1.0,
            rect.left + 10.0,
            rect.top + 11.0,
        );
        self.stroke_round_rect(page, 1.0, token, theme::STROKE_CONTROL);
        let Some(target) = self.target.as_ref() else {
            return;
        };
        let fold_start = D2D_POINT_2F {
            x: rect.left + 6.0,
            y: rect.top + 1.0,
        };
        let fold_corner = D2D_POINT_2F {
            x: rect.left + 10.0,
            y: rect.top + 5.0,
        };
        // SAFETY: the render target and brush are alive.
        unsafe {
            let _ = target.DrawLine(
                fold_start,
                fold_corner,
                brush,
                theme::STROKE_CONTROL,
                None::<&ID2D1StrokeStyle>,
            );
        }
    }

    // =========================================================================================
    // =========================================================================================
    // Fluent shell drawing
    //
    // Every value drawn here comes from `UiModel`, which `MainWindow` fills from the engine, the
    // queue, the settings and the real volumes. Nothing in this section invents data, and every
    // control that reacts to a click has a real handler on the window.
    // =========================================================================================

    fn draw_fluent_main_window(&self, layout: &Layout, model: &UiModel, rows: &dyn RowSource) {
        self.sys_surface_opacity
            .set(model.glass_params.surface_alpha.clamp(0.0, 1.0));
        let uses_mica = self
            .d2d_backend
            .as_ref()
            .map(|b| b.uses_composition_alpha)
            .unwrap_or(false);
        let is_system_backdrop = matches!(
            model.backdrop_material.as_str(),
            "mica" | "mica_alt" | "acrylic"
        );
        let global_glass_active = model.window_glass
            && model.backdrop_material == "liquid_glass"
            && !self.background_image_path.is_empty()
            && !model.live_girl_active;
        if model.live_girl_active
            && (model.backdrop_material == "liquid_glass" || model.backdrop_material == "solid")
        {
            let use_live_glass =
                model.backdrop_material == "liquid_glass" && model.window_glass;
            let rendered = if use_live_glass {
                self.target
                    .as_ref()
                    .is_some_and(|t| self.liquid_glass.draw_live_backdrop(t, layout.client))
            } else {
                self.liquid_glass.end();
                self.draw_live_girl_backdrop(layout.client, model)
            };
            if !rendered {
                self.liquid_glass.end();
                if !self.draw_live_girl_backdrop(layout.client, model) {
                    self.fill_rect(layout.client, ColorToken::Canvas);
                }
            }
        } else if global_glass_active {
            self.liquid_glass.begin_global(
                true,
                model.glass_params,
                &self.background_image_path,
            );
            if let Some(target) = self.target.as_ref() {
                if !self.liquid_glass.draw_backdrop(target, self.dpi) {
                    self.fill_rect(layout.client, ColorToken::Canvas);
                }
            }
        } else {
            self.liquid_glass.end();
            if is_system_backdrop && uses_mica && self.system_backdrop_active() {
                // True Windows 11 Mica / Mica Alt / Acrylic desktop transparency via DirectComposition:
                // Leave the transparent Clear(0,0,0,0) intact so DWM's own Mica/Acrylic backdrop
                // renders clearly; in Acrylic mode, `glass_blur` (0..1) modulates weak-to-strong
                // frosted luminosity/diffusion over DWM Acrylic, while `glass_tint` adds theme tint.
                let blur_norm = ((model.glass_params.sigma - 2.0) / 34.0).clamp(0.0, 1.0);
                let tint = model.glass_params.tint_alpha.clamp(0.0, 1.0);
                let canvas_rgb = self.palette_colors[self.active_palette].colors
                    [theme::token_index(ColorToken::Canvas)]
                .rgb;
                let base_alpha = if model.backdrop_material == "acrylic" {
                    // 0% -> 0.03 (weak/clear desktop blur), 50% -> 0.25 (balanced), 100% -> 0.62 (strong frost)
                    let frost = 0.03 + blur_norm.powf(1.25) * 0.55;
                    (frost + tint * 0.10).clamp(0.02, 0.27)
                } else if tint > 0.05 {
                    ((tint - 0.05) * 0.22).clamp(0.0, 0.22)
                } else {
                    0.0
                };
                if base_alpha > 0.01 {
                    if let (Some(target), Some(br)) = (
                        self.target.as_ref(),
                        self.overlay_brush(canvas_rgb, base_alpha),
                    ) {
                        unsafe { target.FillRectangle(&layout.client, &br) };
                    }
                }
            } else if (model.backdrop_material == "liquid_glass"
                || model.backdrop_material == "solid")
                && self.draw_window_backdrop(layout.client, model.window_glass)
            {
                // Wallpaper drawn cleanly behind cards in Solid mode (or Liquid Glass with glass off).
            } else {
                // Solid mode without wallpaper (or Win7-10 fallback when DWM system backdrop is unavailable).
                self.fill_rect(layout.client, ColorToken::Canvas);
            }
        }
        if let Some(seasonal) = model.seasonal_theme {
            self.draw_seasonal_animation(
                layout.client,
                seasonal,
                model,
                is_system_backdrop && uses_mica && self.system_backdrop_active(),
            );
        } else if !model.seasonal_bursts.is_empty() {
            if let Some(acc) = model.title_accessory_theme {
                self.draw_seasonal_bursts_only(acc, model);
            }
        }
        if model.mini_mode {
            self.draw_fluent_mini_mode(layout, model);
            return;
        }
        if model.sidebar_tab != 2 {
            self.draw_fluent_sidebar(layout, model);
        }
        {
            // GPU Direct2D slide-up entrance animation for tab switches & composer sheet
            let content_bounds = theme::rect(layout.client.left, layout.title_bar.bottom, layout.client.right, layout.client.bottom);
            let _page_clip = self.target.as_ref().map(|target| AxisClip::new(target, content_bounds));
            let page_t = model.page_anim_t.clamp(0.0, 1.0);
            let _page_xform = if !model.reduced_motion && page_t < 0.999 {
                let eased = 1.0 - (1.0 - page_t).powi(3);
                let dy = (1.0 - eased) * 18.0;
                self.target
                    .as_ref()
                    .map(|target| TransformScope::new(target, Matrix3x2::translation(0.0, dy)))
            } else {
                None
            };
            if model.composer_open {
                // The composer sheet carries the whole transfer setup (source, destination, list,
                // options rail, Copy/Move actions), so it replaces the page content while it is open.
                self.draw_fluent_composer(layout, model, rows);
            } else if model.sidebar_tab == 1 {
                self.draw_fluent_history(layout, model);
            } else if model.sidebar_tab == 2 {
                self.draw_fluent_settings(layout, model);
            } else if model.sidebar_tab == 3 {
                self.draw_fluent_browser(layout, model);
            } else if model.sidebar_tab == 4 {
                self.draw_fluent_remote_sites(layout, model);
            } else if model.sidebar_tab == 5 {
                self.draw_fluent_lan_transfer(layout, model);
            } else if model.sidebar_tab == 6 {
                self.draw_fluent_home(layout, model);
            } else if model.sidebar_tab == 7 {
                self.draw_fluent_jobs(layout, model);
            } else {
                self.draw_fluent_transfers(layout, model);
            }
        }
        // The caption strip and the footer are drawn last so a page can never paint over them.
        if model.console_open {
            self.draw_fluent_console_drawer(layout, model);
        }
        self.draw_fluent_top_bar(layout, model);
        if model.sidebar_tab != 2 && model.sidebar_tab != 6 && model.sidebar_tab != 7 {
            self.draw_fluent_footer(layout, model);
        }
        if model.search_open && model.sidebar_tab != 2 {
            self.draw_fluent_search(layout, model);
        }
        if model.theme_popover_open && model.modal_kind == FluentModalKind::None {
            self.draw_quick_theme_popover(layout, model);
        }
        if model.recovery_banner.visible && model.modal_kind == FluentModalKind::None {
            self.draw_recovery_banner(layout, model);
        }
        if model.p2p_hint.visible && model.modal_kind == FluentModalKind::None {
            self.draw_p2p_fallback_hint_card(layout, model);
        }
        if model.snackbar.visible && model.modal_kind == FluentModalKind::None {
            self.draw_fluent_snackbar(layout, model);
        }
        if model.modal_kind != FluentModalKind::None {
            self.draw_fluent_modal(layout, model);
        }
        if model.onboarding_open {
            self.draw_fluent_onboarding_guide(layout, model);
        }
    }

    fn draw_fluent_settings(&self, _layout: &Layout, model: &UiModel) {
        use crate::ui::i18n::t;
        use crate::ui::settings_view::{SettingId, SettingRowKind};

        let sv = &model.settings_view;
        let Some(target) = self.target.as_ref() else {
            return;
        };

        // Left Navigation Panel (uses Liquid Glass when active, translucent Mica/Acrylic, or solid SidebarBackground)
        if !self.liquid_glass.draw_panel(target, sv.nav_panel_rect, self.dpi) {
            if self.system_backdrop_active() {
                let rgb = self.palette_colors[self.active_palette].colors
                    [theme::token_index(ColorToken::SidebarBackground)].rgb;
                if let Some(brush) = self.overlay_brush(rgb, 0.62) {
                    unsafe { target.FillRectangle(&sv.nav_panel_rect, &brush) };
                }
            } else {
                self.fill_rect(sv.nav_panel_rect, ColorToken::SidebarBackground);
            }
        }
        self.fill_rect(
            theme::rect(
                sv.nav_panel_rect.right - 1.0,
                sv.nav_panel_rect.top,
                sv.nav_panel_rect.right,
                sv.nav_panel_rect.bottom,
            ),
            ColorToken::BorderSubtle,
        );

        // Back button (matches Main UI Fluent reveal + hover/press states)
        let back_hovered = sv.hovered_id == Some(SettingId::BackButton);
        let back_pressed = sv.pressed_id == Some(SettingId::BackButton);
        let back_focused = sv.focus_visible && sv.focused_id == Some(SettingId::BackButton);
        if back_pressed {
            self.fill_round_rect(sv.back_rect, theme::RADIUS_SM, ColorToken::SurfaceHover);
        } else if back_hovered {
            self.fill_round_rect(sv.back_rect, theme::RADIUS_SM, ColorToken::SurfaceHover);
            self.draw_fluent_reveal_glow(sv.back_rect, theme::RADIUS_SM, model, 0.14);
        }
        self.draw_string(
            &format!("← {}", t("settings.back")),
            FontRole::BodyStrong,
            TextAlign::Leading,
            theme::rect(
                sv.back_rect.left + 10.0,
                sv.back_rect.top,
                sv.back_rect.right - 6.0,
                sv.back_rect.bottom,
            ),
            ColorToken::SidebarTextPrimary,
            true,
            false,
        );
        if back_focused {
            self.draw_focus_ring(theme::inset(sv.back_rect, 1.0), theme::RADIUS_SM);
        }

        // Settings header + subtitle in left rail ("設定" + "讓這個應用程式更符合您的習慣")
        self.draw_string(
            crate::ui::i18n::tf("fluent.nav.settings"),
            FontRole::PageTitle,
            TextAlign::Leading,
            theme::rect(
                18.0,
                sv.back_rect.bottom + 6.0,
                sv.nav_panel_rect.right - 12.0,
                sv.back_rect.bottom + 40.0,
            ),
            ColorToken::SidebarTextPrimary,
            true,
            false,
        );
        let sub_color = self.palette_colors[self.active_palette].colors
            [theme::token_index(ColorToken::SidebarTextSecondary)];
        self.draw_string_wrapped_color(
            crate::ui::i18n::tf("settings.nav.subtitle"),
            FontRole::Caption,
            TextAlign::Leading,
            theme::rect(
                18.0,
                sv.back_rect.bottom + 40.0,
                sv.nav_panel_rect.right - 12.0,
                sv.back_rect.bottom + 82.0,
            ),
            sub_color,
            1.4,
            false,
        );

        // 10 Navigation items with uniform monochrome Direct2D vector icons + smooth sliding pill
        for (idx, (rect, title)) in sv
            .nav_item_rects
            .iter()
            .zip(sv.nav_titles.iter())
            .enumerate()
        {
            let active = idx == sv.active_page;
            let hovered = sv.hovered_nav == Some(idx);
            if active {
                self.fill_round_rect(*rect, theme::RADIUS_SM, ColorToken::SurfaceHover);
            } else if hovered {
                self.fill_round_rect(*rect, theme::RADIUS_SM, ColorToken::Surface);
            }
            if active || hovered {
                self.draw_fluent_reveal_glow(*rect, theme::RADIUS_SM, model, 0.14);
            }
            if active
                && sv.focus_visible
                && sv.focus_zone == crate::ui::settings_view::FocusZone::NavRail
            {
                self.draw_focus_ring(theme::inset(*rect, 1.0), theme::RADIUS_SM);
            }
            let icon_color = self.palette_colors[self.active_palette].colors[theme::token_index(
                if active {
                    ColorToken::Accent
                } else {
                    ColorToken::SidebarTextSecondary
                },
            )];
            self.draw_settings_nav_icon(
                idx,
                rect.left + 21.0,
                (rect.top + rect.bottom) * 0.5,
                icon_color,
            );
            self.draw_string(
                title,
                if active {
                    FontRole::BodyStrong
                } else {
                    FontRole::Body
                },
                TextAlign::Leading,
                theme::rect(rect.left + 36.0, rect.top, rect.right - 8.0, rect.bottom),
                if active {
                    ColorToken::TextPrimary
                } else {
                    ColorToken::SidebarTextPrimary
                },
                true,
                false,
            );
        }
        if let Some(active_rc) = sv.nav_item_rects.get(sv.active_page) {
            let cy = if sv.nav_pill_y > 0.0 && !model.reduced_motion {
                sv.nav_pill_y
            } else {
                (active_rc.top + active_rc.bottom) * 0.5
            };
            let pill = theme::rect(active_rc.left + 3.0, cy - 8.0, active_rc.left + 6.0, cy + 8.0);
            self.fill_round_rect(pill, 1.5, ColorToken::Accent);
        }

        // Page Header (Title + Subtitle)
        let hdr_l = sv.content_viewport.left + 8.0;
        let hdr_r = sv.content_viewport.right - 16.0;
        let hdr_top = sv.nav_panel_rect.top + 14.0;
        self.draw_string(
            &sv.page_title,
            FontRole::PageTitle,
            TextAlign::Leading,
            theme::rect(hdr_l, hdr_top, hdr_r, hdr_top + 36.0),
            ColorToken::TextPrimary,
            true,
            false,
        );
        self.draw_string(
            &sv.page_subtitle,
            FontRole::Body,
            TextAlign::Leading,
            theme::rect(hdr_l, hdr_top + 38.0, hdr_r, hdr_top + 60.0),
            ColorToken::TextSecondary,
            true,
            false,
        );

        // Scrollable Content Viewport (Pure GPU Direct2D)
        // Liquid Glass is already active globally via `draw_fluent_main_window` (no duplicate
        // `liquid_glass.frame` / `draw_backdrop` pass that would thrash the blurred bitmap cache).
        {
            let _vp_clip = AxisClip::new(target, sv.content_viewport);
            let enter_dy = if model.reduced_motion || sv.page_enter_t >= 0.999 {
                0.0
            } else {
                let eased = 1.0 - (1.0 - sv.page_enter_t.clamp(0.0, 1.0)).powi(3);
                (1.0 - eased) * 16.0
            };
            let _scroll_xf = TransformScope::new(
                target,
                Matrix3x2::translation(0.0, -sv.scroll_y + enter_dy),
            );

            for row in &sv.rows {
                let vis_top = row.card_rect.top - sv.scroll_y;
                let vis_bot = row.card_rect.bottom - sv.scroll_y;
                if vis_bot < sv.content_viewport.top - 40.0
                    || vis_top > sv.content_viewport.bottom + 40.0
                {
                    continue;
                }

                match &row.kind {
                    SettingRowKind::Section(title) => {
                        self.draw_string(
                            title,
                            FontRole::BodyStrong,
                            TextAlign::Leading,
                            theme::rect(
                                row.card_rect.left + 4.0,
                                row.card_rect.top + 4.0,
                                row.card_rect.right,
                                row.card_rect.bottom,
                            ),
                            ColorToken::TextSecondary,
                            true,
                            false,
                        );
                    }
                    SettingRowKind::Toggle {
                        id,
                        label,
                        desc,
                        checked,
                        disabled_reason,
                    } => {
                        let enabled = disabled_reason.is_none();
                        let sub = disabled_reason.as_deref().unwrap_or(desc.as_str());
                        let hovered = enabled && sv.hovered_id == Some(*id);
                        let focused = enabled && sv.focus_visible && sv.focused_id == Some(*id);
                        self.fill_round_rect(
                            row.card_rect,
                            theme::RADIUS_MD,
                            if hovered {
                                ColorToken::SurfaceHover
                            } else {
                                ColorToken::Surface
                            },
                        );
                        self.stroke_round_rect(
                            row.card_rect,
                            theme::RADIUS_MD,
                            if focused {
                                ColorToken::Accent
                            } else {
                                ColorToken::BorderSubtle
                            },
                            if focused { 1.5 } else { 1.0 },
                        );
                        if hovered {
                            self.draw_fluent_reveal_glow(row.card_rect, theme::RADIUS_MD, model, 0.14);
                        }
                        let text_r = (row.control_rect.left - 12.0).max(row.card_rect.left + 60.0);
                        let lbl_col = if enabled {
                            ColorToken::TextPrimary
                        } else {
                            ColorToken::TextSecondary
                        };
                        if sub.is_empty() {
                            self.draw_string(
                                label,
                                FontRole::Body,
                                TextAlign::Leading,
                                theme::rect(
                                    row.card_rect.left + 16.0,
                                    row.card_rect.top,
                                    text_r,
                                    row.card_rect.bottom,
                                ),
                                lbl_col,
                                true,
                                false,
                            );
                        } else {
                            self.draw_string(
                                label,
                                FontRole::BodyStrong,
                                TextAlign::Leading,
                                theme::rect(
                                    row.card_rect.left + 16.0,
                                    row.card_rect.top + 10.0,
                                    text_r,
                                    row.card_rect.top + 32.0,
                                ),
                                lbl_col,
                                true,
                                false,
                            );
                            self.draw_string(
                                sub,
                                FontRole::Caption,
                                TextAlign::Leading,
                                theme::rect(
                                    row.card_rect.left + 16.0,
                                    row.card_rect.top + 32.0,
                                    text_r,
                                    row.card_rect.bottom - 6.0,
                                ),
                                ColorToken::TextSecondary,
                                false,
                                false,
                            );
                        }

                        // Animated Fluent Toggle Switch
                        let anim = sv
                            .toggle_anim
                            .get(id)
                            .copied()
                            .unwrap_or(if *checked { 1.0 } else { 0.0 });
                        let state_lbl = if *checked {
                            t("settings.toggle.on")
                        } else {
                            t("settings.toggle.off")
                        };
                        let track_w = 40.0f32;
                        let track_h = 20.0f32;
                        let cy = (row.control_rect.top + row.control_rect.bottom) * 0.5;
                        let track_rc = theme::rect(
                            row.control_rect.right - track_w,
                            cy - track_h * 0.5,
                            row.control_rect.right,
                            cy + track_h * 0.5,
                        );
                        self.draw_string(
                            state_lbl,
                            FontRole::Caption,
                            TextAlign::Trailing,
                            theme::rect(
                                row.control_rect.left,
                                row.control_rect.top,
                                track_rc.left - 8.0,
                                row.control_rect.bottom,
                            ),
                            ColorToken::TextSecondary,
                            true,
                            false,
                        );
                        self.fill_round_rect(
                            track_rc,
                            track_h * 0.5,
                            if enabled && anim > 0.5 {
                                ColorToken::Accent
                            } else {
                                ColorToken::SurfaceSunken
                            },
                        );
                        self.stroke_round_rect(
                            track_rc,
                            track_h * 0.5,
                            if enabled && anim > 0.5 {
                                ColorToken::Accent
                            } else {
                                ColorToken::BorderControl
                            },
                            1.0,
                        );
                        let knob_d = 12.0f32;
                        let pad = 4.0f32;
                        let kx = track_rc.left + pad + (track_w - pad * 2.0 - knob_d) * anim;
                        let knob_rc = theme::rect(kx, cy - knob_d * 0.5, kx + knob_d, cy + knob_d * 0.5);
                        self.fill_round_rect(
                            knob_rc,
                            knob_d * 0.5,
                            if enabled && anim > 0.5 {
                                ColorToken::TextOnAccent
                            } else {
                                ColorToken::TextSecondary
                            },
                        );
                    }
                    SettingRowKind::Slider {
                        id,
                        label,
                        desc,
                        value,
                    } => {
                        let hovered = sv.hovered_id == Some(*id);
                        let focused = sv.focus_visible && sv.focused_id == Some(*id);
                        self.fill_round_rect(
                            row.card_rect,
                            theme::RADIUS_MD,
                            if hovered {
                                ColorToken::SurfaceHover
                            } else {
                                ColorToken::Surface
                            },
                        );
                        self.stroke_round_rect(
                            row.card_rect,
                            theme::RADIUS_MD,
                            if focused {
                                ColorToken::Accent
                            } else {
                                ColorToken::BorderSubtle
                            },
                            if focused { 1.5 } else { 1.0 },
                        );
                        if hovered {
                            self.draw_fluent_reveal_glow(row.card_rect, theme::RADIUS_MD, model, 0.14);
                        }
                        let text_r = (row.control_rect.left - 12.0).max(row.card_rect.left + 60.0);
                        self.draw_string(
                            label,
                            FontRole::BodyStrong,
                            TextAlign::Leading,
                            theme::rect(
                                row.card_rect.left + 16.0,
                                row.card_rect.top + 10.0,
                                text_r,
                                row.card_rect.top + 32.0,
                            ),
                            ColorToken::TextPrimary,
                            true,
                            false,
                        );
                        if !desc.is_empty() {
                            self.draw_string(
                                desc,
                                FontRole::Caption,
                                TextAlign::Leading,
                                theme::rect(
                                    row.card_rect.left + 16.0,
                                    row.card_rect.top + 32.0,
                                    text_r,
                                    row.card_rect.bottom - 6.0,
                                ),
                                ColorToken::TextSecondary,
                                false,
                                false,
                            );
                        }
                        let (track_l, track_r) =
                            crate::ui::settings_view::slider_track_span(row.control_rect);
                        let cy = (row.control_rect.top + row.control_rect.bottom) * 0.5;
                        let track = theme::rect(track_l, cy - 3.0, track_r, cy + 3.0);
                        self.fill_round_rect(track, 3.0, ColorToken::BorderSubtle);
                        let v = value.clamp(0.0, 1.0);
                        let fill_w = theme::width(track) * v;
                        if fill_w > 0.5 {
                            self.fill_round_rect(
                                theme::rect(track.left, track.top, track.left + fill_w, track.bottom),
                                3.0,
                                ColorToken::Accent,
                            );
                        }
                        let knob_x = track.left + fill_w;
                        let knob_d = 14.0f32;
                        self.fill_round_rect(
                            theme::rect(
                                knob_x - knob_d * 0.5,
                                cy - knob_d * 0.5,
                                knob_x + knob_d * 0.5,
                                cy + knob_d * 0.5,
                            ),
                            knob_d * 0.5,
                            ColorToken::TextOnAccent,
                        );
                        self.stroke_round_rect(
                            theme::rect(
                                knob_x - knob_d * 0.5,
                                cy - knob_d * 0.5,
                                knob_x + knob_d * 0.5,
                                cy + knob_d * 0.5,
                            ),
                            knob_d * 0.5,
                            ColorToken::BorderControl,
                            1.0,
                        );
                        self.draw_string(
                            &format!("{}%", (v * 100.0).round() as i32),
                            FontRole::Caption,
                            TextAlign::Trailing,
                            theme::rect(
                                track.right + 8.0,
                                row.control_rect.top,
                                row.control_rect.right,
                                row.control_rect.bottom,
                            ),
                            ColorToken::TextSecondary,
                            false,
                            false,
                        );
                    }
                    SettingRowKind::Dropdown {
                        id,
                        label,
                        desc,
                        options,
                        selected,
                        disabled_reason,
                    } => {
                        let enabled = disabled_reason.is_none();
                        let sub = disabled_reason.as_deref().unwrap_or(desc.as_str());
                        let hovered = enabled && sv.hovered_id == Some(*id);
                        let focused = enabled && sv.focus_visible && sv.focused_id == Some(*id);
                        self.fill_round_rect(row.card_rect, theme::RADIUS_MD, ColorToken::Surface);
                        self.stroke_round_rect(
                            row.card_rect,
                            theme::RADIUS_MD,
                            if focused {
                                ColorToken::Accent
                            } else {
                                ColorToken::BorderSubtle
                            },
                            if focused { 1.5 } else { 1.0 },
                        );
                        if hovered {
                            self.draw_fluent_reveal_glow(row.card_rect, theme::RADIUS_MD, model, 0.14);
                        }
                        let text_r = (row.control_rect.left - 12.0).max(row.card_rect.left + 60.0);
                        self.draw_string(
                            label,
                            FontRole::Body,
                            TextAlign::Leading,
                            theme::rect(
                                row.card_rect.left + 16.0,
                                if sub.is_empty() {
                                    row.card_rect.top
                                } else {
                                    row.card_rect.top + 8.0
                                },
                                text_r,
                                if sub.is_empty() {
                                    row.card_rect.bottom
                                } else {
                                    row.card_rect.top + 32.0
                                },
                            ),
                            if enabled {
                                ColorToken::TextPrimary
                            } else {
                                ColorToken::TextSecondary
                            },
                            true,
                            false,
                        );
                        if !sub.is_empty() {
                            self.draw_string(
                                sub,
                                FontRole::Caption,
                                TextAlign::Leading,
                                theme::rect(
                                    row.card_rect.left + 16.0,
                                    row.card_rect.top + 32.0,
                                    text_r,
                                    row.card_rect.bottom - 6.0,
                                ),
                                ColorToken::TextSecondary,
                                false,
                                false,
                            );
                        }
                        self.fill_round_rect(
                            row.control_rect,
                            theme::RADIUS_SM,
                            if hovered {
                                ColorToken::SurfaceHover
                            } else {
                                ColorToken::SurfaceSunken
                            },
                        );
                        self.stroke_round_rect(
                            row.control_rect,
                            theme::RADIUS_SM,
                            if focused || hovered {
                                ColorToken::Accent
                            } else {
                                ColorToken::BorderControl
                            },
                            1.0,
                        );
                        let cur_val = options.get(*selected).map(|s| s.as_str()).unwrap_or("");
                        self.draw_string(
                            cur_val,
                            FontRole::Body,
                            TextAlign::Leading,
                            theme::rect(
                                row.control_rect.left + 10.0,
                                row.control_rect.top,
                                row.control_rect.right - 26.0,
                                row.control_rect.bottom,
                            ),
                            if enabled {
                                ColorToken::TextPrimary
                            } else {
                                ColorToken::TextSecondary
                            },
                            true,
                            false,
                        );
                        self.draw_string(
                            "▾",
                            FontRole::Caption,
                            TextAlign::Center,
                            theme::rect(
                                row.control_rect.right - 24.0,
                                row.control_rect.top,
                                row.control_rect.right - 4.0,
                                row.control_rect.bottom,
                            ),
                            ColorToken::TextSecondary,
                            false,
                            false,
                        );
                    }
                    SettingRowKind::TextInput {
                        id,
                        label,
                        desc,
                        value,
                        disabled_reason,
                    } => {
                        let enabled = disabled_reason.is_none();
                        let sub = disabled_reason.as_deref().unwrap_or(desc.as_str());
                        let hovered = enabled && sv.hovered_id == Some(*id);
                        let focused = enabled
                            && ((sv.focus_visible && sv.focused_id == Some(*id))
                                || sv.editing_id == Some(*id));
                        self.fill_round_rect(row.card_rect, theme::RADIUS_MD, ColorToken::Surface);
                        self.stroke_round_rect(
                            row.card_rect,
                            theme::RADIUS_MD,
                            if focused {
                                ColorToken::Accent
                            } else {
                                ColorToken::BorderSubtle
                            },
                            if focused { 1.5 } else { 1.0 },
                        );
                        if hovered {
                            self.draw_fluent_reveal_glow(row.card_rect, theme::RADIUS_MD, model, 0.14);
                        }
                        let text_r = (row.control_rect.left - 12.0).max(row.card_rect.left + 60.0);
                        self.draw_string(
                            label,
                            FontRole::Body,
                            TextAlign::Leading,
                            theme::rect(
                                row.card_rect.left + 16.0,
                                if sub.is_empty() {
                                    row.card_rect.top
                                } else {
                                    row.card_rect.top + 8.0
                                },
                                text_r,
                                if sub.is_empty() {
                                    row.card_rect.bottom
                                } else {
                                    row.card_rect.top + 32.0
                                },
                            ),
                            if enabled {
                                ColorToken::TextPrimary
                            } else {
                                ColorToken::TextSecondary
                            },
                            true,
                            false,
                        );
                        if !sub.is_empty() {
                            self.draw_string(
                                sub,
                                FontRole::Caption,
                                TextAlign::Leading,
                                theme::rect(
                                    row.card_rect.left + 16.0,
                                    row.card_rect.top + 32.0,
                                    text_r,
                                    row.card_rect.bottom - 6.0,
                                ),
                                ColorToken::TextSecondary,
                                false,
                                false,
                            );
                        }
                        let is_capturing = sv.capturing_shortcut == Some(*id);
                        if sv.editing_id == Some(*id) {
                            self.fill_solid_round_rect(
                                row.control_rect,
                                theme::RADIUS_SM,
                                ColorToken::SurfaceSunken,
                            );
                        } else {
                            self.fill_round_rect(
                                row.control_rect,
                                theme::RADIUS_SM,
                                if hovered {
                                    ColorToken::SurfaceHover
                                } else {
                                    ColorToken::SurfaceSunken
                                },
                            );
                        }
                        self.stroke_round_rect(
                            row.control_rect,
                            theme::RADIUS_SM,
                            if is_capturing || focused || hovered {
                                ColorToken::Accent
                            } else {
                                ColorToken::BorderControl
                            },
                            if is_capturing || sv.editing_id == Some(*id) { 1.8 } else { 1.0 },
                        );
                        let mut text_left = row.control_rect.left + 10.0;
                        let mut text_right = row.control_rect.right - 8.0;
                        if id.is_color_hex() {
                            let sw_rect = theme::rect(
                                row.control_rect.left + 4.0,
                                row.control_rect.top + 4.0,
                                row.control_rect.left + 28.0,
                                row.control_rect.bottom - 4.0,
                            );
                            let parsed_rgb = theme::parse_hex_rgb(value);
                            if let Some(rgb) = parsed_rgb {
                                self.fill_round_rect_color(sw_rect, 4.0, theme::Color::new(rgb, 1.0));
                            } else {
                                self.fill_round_rect(sw_rect, 4.0, ColorToken::SurfaceRaised);
                                let dot = theme::inset(sw_rect, 7.0);
                                self.fill_round_rect(dot, 3.0, ColorToken::Accent);
                            }
                            self.stroke_round_rect(sw_rect, 4.0, ColorToken::BorderControl, 1.0);
                            // Dedicated right-aligned Direct2D vector paintbrush icon button
                            // (zero emoji `口` tofu box risk across Windows 7–11).
                            let brush_btn = theme::rect(
                                row.control_rect.right - 30.0,
                                row.control_rect.top + 3.0,
                                row.control_rect.right - 3.0,
                                row.control_rect.bottom - 3.0,
                            );
                            self.fill_round_rect(
                                brush_btn,
                                4.0,
                                if hovered {
                                    ColorToken::AccentSubtle
                                } else {
                                    ColorToken::SurfaceRaised
                                },
                            );
                            self.stroke_round_rect(
                                brush_btn,
                                4.0,
                                if hovered {
                                    ColorToken::Accent
                                } else {
                                    ColorToken::BorderSubtle
                                },
                                1.0,
                            );
                            let bcx = (brush_btn.left + brush_btn.right) * 0.5;
                            let bcy = (brush_btn.top + brush_btn.bottom) * 0.5;
                            let brush_col = self.palette_colors[self.active_palette].colors
                                [theme::token_index(if hovered {
                                    ColorToken::Accent
                                } else {
                                    ColorToken::TextPrimary
                                })];
                            self.draw_paintbrush_icon(bcx, bcy, brush_col);
                            text_left = row.control_rect.left + 34.0;
                            text_right = brush_btn.left - 6.0;
                        }
                        if sv.editing_id != Some(*id) {
                            let display_text = if is_capturing {
                                crate::ui::i18n::tf("shortcuts.press_keys")
                            } else {
                                value.as_str()
                            };
                            self.draw_string(
                                display_text,
                                FontRole::Body,
                                TextAlign::Leading,
                                theme::rect(
                                    text_left,
                                    row.control_rect.top,
                                    text_right,
                                    row.control_rect.bottom,
                                ),
                                if is_capturing {
                                    ColorToken::Accent
                                } else if enabled {
                                    ColorToken::TextPrimary
                                } else {
                                    ColorToken::TextSecondary
                                },
                                true,
                                false,
                            );
                        }
                    }
                    SettingRowKind::ComboInput {
                        id,
                        label,
                        desc,
                        value,
                        disabled_reason,
                        ..
                    } => {
                        let enabled = disabled_reason.is_none();
                        let sub = disabled_reason.as_deref().unwrap_or(desc.as_str());
                        let hovered = enabled && sv.hovered_id == Some(*id);
                        let focused = enabled
                            && ((sv.focus_visible && sv.focused_id == Some(*id))
                                || sv.editing_id == Some(*id));
                        self.fill_round_rect(row.card_rect, theme::RADIUS_MD, ColorToken::Surface);
                        self.stroke_round_rect(
                            row.card_rect,
                            theme::RADIUS_MD,
                            if focused {
                                ColorToken::Accent
                            } else {
                                ColorToken::BorderSubtle
                            },
                            if focused { 1.5 } else { 1.0 },
                        );
                        if hovered {
                            self.draw_fluent_reveal_glow(row.card_rect, theme::RADIUS_MD, model, 0.14);
                        }
                        let text_r = (row.control_rect.left - 12.0).max(row.card_rect.left + 60.0);
                        self.draw_string(
                            label,
                            FontRole::Body,
                            TextAlign::Leading,
                            theme::rect(
                                row.card_rect.left + 16.0,
                                if sub.is_empty() {
                                    row.card_rect.top
                                } else {
                                    row.card_rect.top + 8.0
                                },
                                text_r,
                                if sub.is_empty() {
                                    row.card_rect.bottom
                                } else {
                                    row.card_rect.top + 32.0
                                },
                            ),
                            if enabled {
                                ColorToken::TextPrimary
                            } else {
                                ColorToken::TextSecondary
                            },
                            true,
                            false,
                        );
                        if !sub.is_empty() {
                            self.draw_string(
                                sub,
                                FontRole::Caption,
                                TextAlign::Leading,
                                theme::rect(
                                    row.card_rect.left + 16.0,
                                    row.card_rect.top + 32.0,
                                    text_r,
                                    row.card_rect.bottom - 6.0,
                                ),
                                ColorToken::TextSecondary,
                                false,
                                false,
                            );
                        }
                        if sv.editing_id == Some(*id) {
                            self.fill_solid_round_rect(
                                row.control_rect,
                                theme::RADIUS_SM,
                                ColorToken::SurfaceSunken,
                            );
                        } else {
                            self.fill_round_rect(
                                row.control_rect,
                                theme::RADIUS_SM,
                                if hovered {
                                    ColorToken::SurfaceHover
                                } else {
                                    ColorToken::SurfaceSunken
                                },
                            );
                        }
                        if sv.scrubbing_id == Some(*id) {
                            if let Some((min_v, max_v, _)) =
                                crate::ui::settings_view::SettingsViewState::numeric_bounds(*id)
                            {
                                let cur = value
                                    .trim()
                                    .chars()
                                    .take_while(|c| c.is_ascii_digit())
                                    .collect::<String>()
                                    .parse::<i64>()
                                    .unwrap_or(min_v)
                                    .clamp(min_v, max_v);
                                let frac = if max_v > min_v {
                                    ((cur - min_v) as f32 / (max_v - min_v) as f32).clamp(0.0, 1.0)
                                } else {
                                    0.0
                                };
                                let bar_w = (row.aux_rect.left - row.control_rect.left) * frac;
                                if bar_w > 1.0 {
                                    self.fill_round_rect(
                                        theme::rect(
                                            row.control_rect.left,
                                            row.control_rect.top,
                                            row.control_rect.left + bar_w,
                                            row.control_rect.bottom,
                                        ),
                                        theme::RADIUS_SM,
                                        ColorToken::AccentSubtle,
                                    );
                                    self.fill_rect(
                                        theme::rect(
                                            row.control_rect.left + 1.0,
                                            row.control_rect.bottom - 2.5,
                                            row.control_rect.left + bar_w,
                                            row.control_rect.bottom - 0.5,
                                        ),
                                        ColorToken::Accent,
                                    );
                                }
                            }
                        }
                        if hovered && enabled {
                            self.fill_round_rect(
                                row.aux_rect,
                                theme::RADIUS_SM,
                                ColorToken::SurfaceHover,
                            );
                        }
                        self.stroke_round_rect(
                            row.control_rect,
                            theme::RADIUS_SM,
                            if focused || hovered {
                                ColorToken::Accent
                            } else {
                                ColorToken::BorderControl
                            },
                            if sv.editing_id == Some(*id) || focused { 1.5 } else { 1.0 },
                        );
                        // Subtle divider between text box and dropdown arrow
                        self.fill_rect(
                            theme::rect(
                                row.aux_rect.left,
                                row.control_rect.top + 5.0,
                                row.aux_rect.left + 1.0,
                                row.control_rect.bottom - 5.0,
                            ),
                            ColorToken::BorderSubtle,
                        );
                        if sv.editing_id != Some(*id) {
                            self.draw_string(
                                value,
                                FontRole::Body,
                                TextAlign::Leading,
                                theme::rect(
                                    row.control_rect.left + 10.0,
                                    row.control_rect.top,
                                    row.aux_rect.left - 4.0,
                                    row.control_rect.bottom,
                                ),
                                if enabled {
                                    ColorToken::TextPrimary
                                } else {
                                    ColorToken::TextSecondary
                                },
                                true,
                                false,
                            );
                        }
                        self.draw_string(
                            "▾",
                            FontRole::Caption,
                            TextAlign::Center,
                            row.aux_rect,
                            if enabled && (hovered || focused) {
                                ColorToken::Accent
                            } else {
                                ColorToken::TextSecondary
                            },
                            false,
                            false,
                        );
                    }
                    SettingRowKind::TextWithBrowse {
                        id,
                        browse_id,
                        label,
                        desc,
                        value,
                        browse_text,
                    } => {
                        let hovered = sv.hovered_id == Some(*id);
                        let focused = (sv.focus_visible && sv.focused_id == Some(*id))
                            || sv.editing_id == Some(*id);
                        self.fill_round_rect(row.card_rect, theme::RADIUS_MD, ColorToken::Surface);
                        self.stroke_round_rect(
                            row.card_rect,
                            theme::RADIUS_MD,
                            if focused {
                                ColorToken::Accent
                            } else {
                                ColorToken::BorderSubtle
                            },
                            if focused { 1.5 } else { 1.0 },
                        );
                        if hovered {
                            self.draw_fluent_reveal_glow(row.card_rect, theme::RADIUS_MD, model, 0.14);
                        }
                        let text_r = (row.control_rect.left - 12.0).max(row.card_rect.left + 60.0);
                        self.draw_string(
                            label,
                            FontRole::Body,
                            TextAlign::Leading,
                            theme::rect(
                                row.card_rect.left + 16.0,
                                if desc.is_empty() {
                                    row.card_rect.top
                                } else {
                                    row.card_rect.top + 8.0
                                },
                                text_r,
                                if desc.is_empty() {
                                    row.card_rect.bottom
                                } else {
                                    row.card_rect.top + 32.0
                                },
                            ),
                            ColorToken::TextPrimary,
                            true,
                            false,
                        );
                        if sv.editing_id == Some(*id) {
                            self.fill_solid_round_rect(
                                row.control_rect,
                                theme::RADIUS_SM,
                                ColorToken::SurfaceSunken,
                            );
                        } else {
                            self.fill_round_rect(
                                row.control_rect,
                                theme::RADIUS_SM,
                                if hovered {
                                    ColorToken::SurfaceHover
                                } else {
                                    ColorToken::SurfaceSunken
                                },
                            );
                        }
                        self.stroke_round_rect(
                            row.control_rect,
                            theme::RADIUS_SM,
                            if focused || hovered {
                                ColorToken::Accent
                            } else {
                                ColorToken::BorderControl
                            },
                            if sv.editing_id == Some(*id) { 1.5 } else { 1.0 },
                        );
                        if sv.editing_id != Some(*id) {
                            self.draw_string(
                                value,
                                FontRole::Body,
                                TextAlign::Leading,
                                theme::rect(
                                    row.control_rect.left + 10.0,
                                    row.control_rect.top,
                                    row.control_rect.right - 8.0,
                                    row.control_rect.bottom,
                                ),
                                ColorToken::TextPrimary,
                                true,
                                false,
                            );
                        }
                        self.draw_button(
                            row.aux_rect,
                            browse_text,
                            ButtonKind::Secondary,
                            if sv.hovered_id == Some(*browse_id) {
                                UiState::Hover
                            } else {
                                UiState::Rest
                            },
                            sv.focus_visible && sv.focused_id == Some(*browse_id),
                            true,
                            false,
                        );
                    }
                    SettingRowKind::ChipRow { chips } => {
                        self.fill_round_rect(row.card_rect, theme::RADIUS_MD, ColorToken::Surface);
                        self.stroke_round_rect(
                            row.card_rect,
                            theme::RADIUS_MD,
                            ColorToken::BorderSubtle,
                            1.0,
                        );
                        for (idx, (cid, lbl)) in chips.iter().enumerate() {
                            if let Some(&cr) = row.chip_rects.get(idx) {
                                self.draw_button(
                                    cr,
                                    lbl,
                                    ButtonKind::Secondary,
                                    if sv.hovered_id == Some(*cid) {
                                        UiState::Hover
                                    } else {
                                        UiState::Rest
                                    },
                                    sv.focus_visible && sv.focused_id == Some(*cid),
                                    true,
                                    false,
                                );
                            }
                        }
                    }
                    SettingRowKind::ActionButton {
                        id,
                        label,
                        desc,
                        button_text,
                        accent,
                        disabled_reason,
                    } => {
                        let enabled = disabled_reason.is_none();
                        let sub = disabled_reason.as_deref().unwrap_or(desc.as_str());
                        let hovered = enabled && sv.hovered_id == Some(*id);
                        let focused = enabled && sv.focus_visible && sv.focused_id == Some(*id);
                        self.fill_round_rect(row.card_rect, theme::RADIUS_MD, ColorToken::Surface);
                        self.stroke_round_rect(
                            row.card_rect,
                            theme::RADIUS_MD,
                            if focused {
                                ColorToken::Accent
                            } else {
                                ColorToken::BorderSubtle
                            },
                            if focused { 1.5 } else { 1.0 },
                        );
                        if hovered {
                            self.draw_fluent_reveal_glow(row.card_rect, theme::RADIUS_MD, model, 0.14);
                        }
                        let text_r = (row.control_rect.left - 12.0).max(row.card_rect.left + 60.0);
                        self.draw_string(
                            label,
                            FontRole::Body,
                            TextAlign::Leading,
                            theme::rect(
                                row.card_rect.left + 16.0,
                                if sub.is_empty() {
                                    row.card_rect.top
                                } else {
                                    row.card_rect.top + 8.0
                                },
                                text_r,
                                if sub.is_empty() {
                                    row.card_rect.bottom
                                } else {
                                    row.card_rect.top + 32.0
                                },
                            ),
                            if enabled {
                                ColorToken::TextPrimary
                            } else {
                                ColorToken::TextSecondary
                            },
                            true,
                            false,
                        );
                        if !sub.is_empty() {
                            self.draw_string(
                                sub,
                                FontRole::Caption,
                                TextAlign::Leading,
                                theme::rect(
                                    row.card_rect.left + 16.0,
                                    row.card_rect.top + 32.0,
                                    text_r,
                                    row.card_rect.bottom - 6.0,
                                ),
                                ColorToken::TextSecondary,
                                false,
                                false,
                            );
                        }
                        self.draw_button(
                            row.control_rect,
                            button_text,
                            if *accent {
                                ButtonKind::Primary
                            } else {
                                ButtonKind::Secondary
                            },
                            if !enabled {
                                UiState::Disabled
                            } else if sv.pressed_id == Some(*id) {
                                UiState::Pressed
                            } else if hovered {
                                UiState::Hover
                            } else {
                                UiState::Rest
                            },
                            focused,
                            enabled,
                            false,
                        );
                    }
                    SettingRowKind::PresetGrid { active } => {
                        self.fill_round_rect(row.card_rect, theme::RADIUS_MD, ColorToken::Surface);
                        self.stroke_round_rect(
                            row.card_rect,
                            theme::RADIUS_MD,
                            ColorToken::BorderSubtle,
                            1.0,
                        );
                        let presets = [
                            (
                                SettingId::PresetBalanced,
                                crate::platform::settings::TransferPreset::Balanced,
                                t("settings.preset.balanced"),
                            ),
                            (
                                SettingId::PresetNvme,
                                crate::platform::settings::TransferPreset::NvmeTurbo,
                                t("settings.preset.nvme"),
                            ),
                            (
                                SettingId::PresetHdd,
                                crate::platform::settings::TransferPreset::HddQuiet,
                                t("settings.preset.hdd"),
                            ),
                            (
                                SettingId::PresetNas,
                                crate::platform::settings::TransferPreset::NasNetwork,
                                t("settings.preset.nas"),
                            ),
                            (
                                SettingId::PresetCustom,
                                crate::platform::settings::TransferPreset::Custom,
                                t("settings.preset.custom"),
                            ),
                        ];
                        for (idx, (pid, preset_val, lbl)) in presets.iter().enumerate() {
                            let is_active = *active == *preset_val;
                            let hovered = sv.hovered_id == Some(*pid);
                            let focused = sv.focus_visible && sv.focused_id == Some(*pid);
                            self.draw_button(
                                row.preset_rects[idx],
                                lbl,
                                if is_active {
                                    ButtonKind::Primary
                                } else {
                                    ButtonKind::Secondary
                                },
                                if hovered {
                                    UiState::Hover
                                } else {
                                    UiState::Rest
                                },
                                focused,
                                true,
                                false,
                            );
                        }
                    }
                    SettingRowKind::FontPreview { family, size_pt } => {
                        self.fill_round_rect(row.card_rect, theme::RADIUS_MD, ColorToken::Surface);
                        self.stroke_round_rect(
                            row.card_rect,
                            theme::RADIUS_MD,
                            ColorToken::BorderSubtle,
                            1.0,
                        );
                        let meta = format!("{family} · {size_pt} px");
                        self.draw_string(
                            &meta,
                            FontRole::Caption,
                            TextAlign::Leading,
                            theme::rect(
                                row.card_rect.left + 16.0,
                                row.card_rect.top + 8.0,
                                row.card_rect.right - 16.0,
                                row.card_rect.top + 26.0,
                            ),
                            ColorToken::TextSecondary,
                            true,
                            false,
                        );
                        let sample = t("font.sample_text");
                        let preview_rc = theme::rect(
                            row.card_rect.left + 16.0,
                            row.card_rect.top + 28.0,
                            row.card_rect.right - 16.0,
                            row.card_rect.bottom - 10.0,
                        );
                        let mut drew_custom = false;
                        if let Some(dw) = self.write_factory.as_ref() {
                            let actual_family = if family == t("settings.font.default_family")
                                || family.is_empty()
                            {
                                if self.font_family.is_empty() {
                                    theme::FONT_FAMILY_FALLBACK
                                } else {
                                    self.font_family.as_str()
                                }
                            } else {
                                family.as_str()
                            };
                            let fam_w: Vec<u16> =
                                actual_family.encode_utf16().chain(std::iter::once(0)).collect();
                            let locale_w: Vec<u16> =
                                "en-us".encode_utf16().chain(std::iter::once(0)).collect();
                            let dip_px = (*size_pt).clamp(11, 24) as f32;
                            if let Ok(fmt) = unsafe {
                                dw.CreateTextFormat(
                                    windows::core::PCWSTR::from_raw(fam_w.as_ptr()),
                                    None,
                                    windows::Win32::Graphics::DirectWrite::DWRITE_FONT_WEIGHT_REGULAR,
                                    windows::Win32::Graphics::DirectWrite::DWRITE_FONT_STYLE_NORMAL,
                                    windows::Win32::Graphics::DirectWrite::DWRITE_FONT_STRETCH_NORMAL,
                                    dip_px,
                                    windows::core::PCWSTR::from_raw(locale_w.as_ptr()),
                                )
                            } {
                                let text_w: Vec<u16> = sample.encode_utf16().collect();
                                if let Some(brush) = self.brush(ColorToken::TextPrimary) {
                                    unsafe {
                                        target.DrawText(
                                            &text_w,
                                            &fmt,
                                            &preview_rc,
                                            brush,
                                            windows::Win32::Graphics::Direct2D::D2D1_DRAW_TEXT_OPTIONS_CLIP,
                                            windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
                                        );
                                    }
                                    drew_custom = true;
                                }
                            }
                        }
                        if !drew_custom {
                            self.draw_string(
                                sample,
                                FontRole::Title,
                                TextAlign::Leading,
                                preview_rc,
                                ColorToken::TextPrimary,
                                true,
                                true,
                            );
                        }
                    }
                    SettingRowKind::DatePickerButton {
                        id,
                        label,
                        desc,
                        value,
                    } => {
                        let hovered = sv.hovered_id == Some(*id);
                        let focused = sv.focus_visible
                            && sv.focus_zone == crate::ui::settings_view::FocusZone::Content
                            && sv.focused_id == Some(*id);
                        self.fill_round_rect(row.card_rect, theme::RADIUS_MD, ColorToken::Surface);
                        self.stroke_round_rect(
                            row.card_rect,
                            theme::RADIUS_MD,
                            if focused {
                                ColorToken::Accent
                            } else {
                                ColorToken::BorderSubtle
                            },
                            if focused { 1.5 } else { 1.0 },
                        );
                        if hovered {
                            self.draw_fluent_reveal_glow(row.card_rect, theme::RADIUS_MD, model, 0.14);
                        }
                        let text_r = (row.control_rect.left - 12.0).max(row.card_rect.left + 60.0);
                        self.draw_string(
                            label,
                            FontRole::Body,
                            TextAlign::Leading,
                            theme::rect(
                                row.card_rect.left + 16.0,
                                if desc.is_empty() {
                                    row.card_rect.top
                                } else {
                                    row.card_rect.top + 8.0
                                },
                                text_r,
                                if desc.is_empty() {
                                    row.card_rect.bottom
                                } else {
                                    row.card_rect.top + 32.0
                                },
                            ),
                            ColorToken::TextPrimary,
                            true,
                            false,
                        );
                        if !desc.is_empty() {
                            self.draw_string(
                                desc,
                                FontRole::Caption,
                                TextAlign::Leading,
                                theme::rect(
                                    row.card_rect.left + 16.0,
                                    row.card_rect.top + 32.0,
                                    text_r,
                                    row.card_rect.bottom - 6.0,
                                ),
                                ColorToken::TextSecondary,
                                false,
                                false,
                            );
                        }
                        self.fill_round_rect(
                            row.control_rect,
                            theme::RADIUS_SM,
                            if hovered {
                                ColorToken::SurfaceHover
                            } else {
                                ColorToken::SurfaceSunken
                            },
                        );
                        self.stroke_round_rect(
                            row.control_rect,
                            theme::RADIUS_SM,
                            if focused || hovered {
                                ColorToken::Accent
                            } else {
                                ColorToken::BorderControl
                            },
                            if focused { 1.5 } else { 1.0 },
                        );
                        self.draw_string(
                            value,
                            FontRole::Body,
                            TextAlign::Leading,
                            theme::rect(
                                row.control_rect.left + 10.0,
                                row.control_rect.top,
                                row.control_rect.right - 28.0,
                                row.control_rect.bottom,
                            ),
                            ColorToken::TextPrimary,
                            true,
                            false,
                        );
                        self.draw_string(
                            "📅",
                            FontRole::Caption,
                            TextAlign::Center,
                            theme::rect(
                                row.control_rect.right - 26.0,
                                row.control_rect.top,
                                row.control_rect.right - 4.0,
                                row.control_rect.bottom,
                            ),
                            ColorToken::TextSecondary,
                            false,
                            false,
                        );
                    }
                    SettingRowKind::DrivePickerCard {
                        hint,
                        drives,
                        btn_labels,
                    } => {
                        self.fill_round_rect(row.card_rect, theme::RADIUS_MD, ColorToken::Surface);
                        self.stroke_round_rect(
                            row.card_rect,
                            theme::RADIUS_MD,
                            ColorToken::BorderSubtle,
                            1.0,
                        );
                        self.draw_string(
                            hint,
                            FontRole::Caption,
                            TextAlign::Leading,
                            theme::rect(
                                row.card_rect.left + 14.0,
                                row.card_rect.top + 8.0,
                                row.card_rect.right - 14.0,
                                row.card_rect.top + 28.0,
                            ),
                            ColorToken::TextSecondary,
                            true,
                            false,
                        );
                        for (idx, d) in drives.iter().enumerate() {
                            if let Some(&dr) = row.drive_row_rects.get(idx) {
                                let did = SettingId::DriveItem(idx as u8);
                                let hovered = sv.hovered_id == Some(did);
                                let focused = sv.focus_visible
                                    && sv.focus_zone
                                        == crate::ui::settings_view::FocusZone::Content
                                    && sv.focused_id == Some(did);
                                self.fill_round_rect(
                                    dr,
                                    theme::RADIUS_SM,
                                    if d.selected {
                                        ColorToken::AccentSubtle
                                    } else if hovered {
                                        ColorToken::SurfaceHover
                                    } else {
                                        ColorToken::SurfaceSunken
                                    },
                                );
                                self.stroke_round_rect(
                                    dr,
                                    theme::RADIUS_SM,
                                    if focused || d.selected {
                                        ColorToken::Accent
                                    } else {
                                        ColorToken::BorderSubtle
                                    },
                                    if focused { 1.5 } else { 1.0 },
                                );
                                let mark = if d.selected { "☑" } else { "☐" };
                                self.draw_string(
                                    mark,
                                    FontRole::Body,
                                    TextAlign::Center,
                                    theme::rect(dr.left + 6.0, dr.top, dr.left + 26.0, dr.bottom),
                                    if d.selected {
                                        ColorToken::Accent
                                    } else {
                                        ColorToken::TextSecondary
                                    },
                                    false,
                                    false,
                                );
                                self.draw_string(
                                    &d.description,
                                    FontRole::Caption,
                                    TextAlign::Leading,
                                    theme::rect(dr.left + 30.0, dr.top, dr.right - 10.0, dr.bottom),
                                    ColorToken::TextPrimary,
                                    true,
                                    false,
                                );
                            }
                        }
                        let btn_ids = [
                            SettingId::DriveAddParallel,
                            SettingId::DriveAddGroup,
                            SettingId::DriveRefresh,
                        ];
                        for (idx, br) in row.drive_btn_rects.iter().enumerate() {
                            let bid = btn_ids[idx];
                            let hovered = sv.hovered_id == Some(bid);
                            let focused = sv.focus_visible
                                && sv.focus_zone == crate::ui::settings_view::FocusZone::Content
                                && sv.focused_id == Some(bid);
                            self.draw_button(
                                *br,
                                &btn_labels[idx],
                                ButtonKind::Secondary,
                                if hovered {
                                    UiState::Hover
                                } else {
                                    UiState::Rest
                                },
                                focused,
                                true,
                                false,
                            );
                        }
                    }
                    SettingRowKind::InfoBanner { text, is_warning } => {
                        self.fill_round_rect(
                            row.card_rect,
                            theme::RADIUS_SM,
                            ColorToken::SurfaceSunken,
                        );
                        self.stroke_round_rect(
                            row.card_rect,
                            theme::RADIUS_SM,
                            if *is_warning {
                                ColorToken::Warning
                            } else {
                                ColorToken::BorderSubtle
                            },
                            1.0,
                        );
                        self.draw_string(
                            text,
                            FontRole::Caption,
                            TextAlign::Leading,
                            theme::rect(
                                row.card_rect.left + 14.0,
                                row.card_rect.top,
                                row.card_rect.right - 14.0,
                                row.card_rect.bottom,
                            ),
                            if *is_warning {
                                ColorToken::Warning
                            } else {
                                ColorToken::TextSecondary
                            },
                            true,
                            false,
                        );
                    }
                }
            }
        }

        // Scrollbar thumb (hover / drag highlights match Main UI)
        if !theme::is_empty(sv.scrollbar_thumb) {
            let thumb = if sv.scrollbar_hovered || sv.scrollbar_dragging {
                theme::rect(
                    sv.scrollbar_thumb.left - 2.0,
                    sv.scrollbar_thumb.top,
                    sv.scrollbar_thumb.right + 1.0,
                    sv.scrollbar_thumb.bottom,
                )
            } else {
                sv.scrollbar_thumb
            };
            self.fill_round_rect(
                thumb,
                3.5,
                if sv.scrollbar_dragging {
                    ColorToken::Accent
                } else if sv.scrollbar_hovered {
                    ColorToken::TextSecondary
                } else {
                    ColorToken::BorderControl
                },
            );
        }

        // Footer bar (Liquid Glass when active, translucent in Mica/Acrylic, solid fallback)
        if !self.liquid_glass.draw_panel(target, sv.footer_rect, self.dpi) {
            if self.system_backdrop_active() {
                let rgb = self.palette_colors[self.active_palette].colors
                    [theme::token_index(ColorToken::SurfaceSunken)].rgb;
                if let Some(brush) = self.overlay_brush(rgb, 0.62) {
                    unsafe { target.FillRectangle(&sv.footer_rect, &brush) };
                } else {
                    self.fill_rect(sv.footer_rect, ColorToken::SurfaceSunken);
                }
            } else {
                self.fill_rect(sv.footer_rect, ColorToken::SurfaceSunken);
            }
        }
        self.fill_rect(
            theme::rect(
                sv.footer_rect.left,
                sv.footer_rect.top,
                sv.footer_rect.right,
                sv.footer_rect.top + 1.0,
            ),
            ColorToken::BorderSubtle,
        );
        self.draw_button(
            sv.restore_rect,
            t("settings.btn.restore"),
            ButtonKind::Secondary,
            if sv.pressed_id == Some(SettingId::RestoreDefaults) {
                UiState::Pressed
            } else if sv.hovered_id == Some(SettingId::RestoreDefaults) {
                UiState::Hover
            } else {
                UiState::Rest
            },
            sv.focus_visible && sv.focused_id == Some(SettingId::RestoreDefaults),
            true,
            true,
        );
        let status_lbl = if !sv.status_text.is_empty() {
            sv.status_text.as_str()
        } else if sv.saved_flash_t > 0.05 {
            crate::ui::i18n::tf("settings.auto_saved_pill")
        } else {
            crate::ui::i18n::tf("settings.auto_save")
        };
        self.draw_string(
            status_lbl,
            FontRole::Caption,
            TextAlign::Leading,
            theme::rect(
                sv.restore_rect.right + 16.0,
                sv.footer_rect.top,
                sv.footer_rect.right - 16.0,
                sv.footer_rect.bottom,
            ),
            if sv.saved_flash_t > 0.05 {
                ColorToken::Accent
            } else {
                ColorToken::TextSecondary
            },
            true,
            false,
        );

        // Topmost Pure Direct2D Color Swatch Popover (for custom hex color rows)
        if let Some(cp) = &sv.open_color_picker {
            let pop_rc = crate::ui::settings_view::SettingsViewState::color_picker_popup_rect(
                cp,
                sv.footer_rect.top,
            );
            self.fill_round_rect(
                theme::rect(pop_rc.left + 2.0, pop_rc.top + 4.0, pop_rc.right + 2.0, pop_rc.bottom + 6.0),
                theme::RADIUS_MD,
                ColorToken::Shadow,
            );
            self.fill_round_rect(pop_rc, theme::RADIUS_MD, ColorToken::SurfaceRaised);
            self.stroke_round_rect(pop_rc, theme::RADIUS_MD, ColorToken::BorderControl, 1.0);
            let sw = 28.0f32;
            let gap = 6.0f32;
            let gx = pop_rc.left + 10.0;
            let gy = pop_rc.top + 10.0;
            for (i, hex) in crate::ui::settings_view::COLOR_PICKER_SWATCHES.iter().enumerate() {
                let col = (i % 6) as f32;
                let row = (i / 6) as f32;
                let sr = theme::rect(
                    gx + col * (sw + gap),
                    gy + row * (sw + gap),
                    gx + col * (sw + gap) + sw,
                    gy + row * (sw + gap) + sw,
                );
                if let Some(rgb) = hex.strip_prefix('#').and_then(|h| u32::from_str_radix(h, 16).ok()) {
                    self.fill_round_rect_color(sr, 5.0, theme::Color::new(rgb, 1.0));
                }
                let is_active = cp.current_hex.eq_ignore_ascii_case(hex);
                let is_hov = cp.hovered_swatch == Some(i);
                let draw_sr = if is_hov {
                    theme::rect(sr.left - 1.5, sr.top - 1.5, sr.right + 1.5, sr.bottom + 1.5)
                } else {
                    sr
                };
                if let Some(rgb) = hex.strip_prefix('#').and_then(|h| u32::from_str_radix(h, 16).ok()) {
                    self.fill_round_rect_color(draw_sr, 5.0, theme::Color::new(rgb, 1.0));
                }
                self.stroke_round_rect(
                    draw_sr,
                    5.0,
                    if is_active || is_hov { ColorToken::Accent } else { ColorToken::BorderControl },
                    if is_active || is_hov { 2.2 } else { 1.0 },
                );
            }
            let btn_y = gy + 2.0 * (sw + gap) + 4.0;
            let btn_h = 28.0f32;
            let clear_w = 64.0f32;
            let more_rc = theme::rect(
                pop_rc.left + 10.0,
                btn_y,
                pop_rc.right - 10.0 - clear_w - 6.0,
                btn_y + btn_h,
            );
            let clear_rc = theme::rect(
                pop_rc.right - 10.0 - clear_w,
                btn_y,
                pop_rc.right - 10.0,
                btn_y + btn_h,
            );
            self.fill_round_rect(
                more_rc,
                theme::RADIUS_SM,
                if cp.hovered_more { ColorToken::Accent } else { ColorToken::AccentSubtle },
            );
            self.stroke_round_rect(more_rc, theme::RADIUS_SM, ColorToken::Accent, 1.0);
            self.draw_string(
                crate::ui::i18n::tf("color.more_colors"),
                FontRole::Caption,
                TextAlign::Center,
                more_rc,
                if cp.hovered_more { ColorToken::TextOnAccent } else { ColorToken::Accent },
                false,
                true,
            );
            self.fill_round_rect(
                clear_rc,
                theme::RADIUS_SM,
                if cp.hovered_clear { ColorToken::SurfaceHover } else { ColorToken::Surface },
            );
            self.stroke_round_rect(
                clear_rc,
                theme::RADIUS_SM,
                if cp.hovered_clear { ColorToken::Accent } else { ColorToken::BorderControl },
                1.0,
            );
            self.draw_string(
                crate::ui::i18n::tf("color.clear"),
                FontRole::Caption,
                TextAlign::Center,
                clear_rc,
                if cp.hovered_clear { ColorToken::TextPrimary } else { ColorToken::TextSecondary },
                false,
                true,
            );
        }

        // Topmost Pure Direct2D Dropdown Flyout Menu (auto-flips upward + interactive scrollbar)
        if let Some(dd) = &sv.open_dropdown {
            let item_h = 32.0f32;
            let max_bot = sv.footer_rect.top - 6.0;
            let min_top = theme::K_FLUENT_TITLE_BAR_HEIGHT + 6.0;
            let below_space = (max_bot - (dd.anchor.bottom + 4.0)).max(0.0);
            let above_space = ((dd.anchor.top - 4.0) - min_top).max(0.0);
            let best_space = below_space.max(above_space).max(item_h * 2.0 + 8.0);
            let vis = dd.visible_count_for_height(best_space);
            let pop_h = (vis as f32) * item_h + 8.0;
            let below_top = dd.anchor.bottom + 4.0;
            let pop_top = if below_top + pop_h <= max_bot {
                below_top
            } else {
                (dd.anchor.top - 4.0 - pop_h).max(min_top)
            };
            let pop_w = dd.desired_width();
            let pop_r = dd.anchor.right;
            let min_l = sv.content_viewport.left + 8.0;
            let pop_l = (pop_r - pop_w).max(min_l);
            let pop_rc = theme::rect(pop_l, pop_top, pop_r, pop_top + pop_h);
            self.fill_round_rect(
                theme::rect(pop_rc.left + 2.0, pop_rc.top + 4.0, pop_rc.right + 2.0, pop_rc.bottom + 6.0),
                theme::RADIUS_MD,
                ColorToken::Shadow,
            );
            self.fill_round_rect(pop_rc, theme::RADIUS_MD, ColorToken::SurfaceRaised);
            self.stroke_round_rect(pop_rc, theme::RADIUS_MD, ColorToken::BorderControl, 1.0);
            let start = dd.scroll_offset.min(dd.options.len().saturating_sub(vis));
            let has_scroll = dd.options.len() > vis;
            let right_pad = if has_scroll { 16.0 } else { 4.0 };
            for (slot, (idx, opt)) in dd
                .options
                .iter()
                .enumerate()
                .skip(start)
                .take(vis)
                .enumerate()
            {
                let iy = pop_rc.top + 4.0 + (slot as f32) * item_h;
                let item_rc = theme::rect(
                    pop_rc.left + 4.0,
                    iy,
                    pop_rc.right - right_pad,
                    iy + item_h,
                );
                let is_hov = dd.hovered_opt == Some(idx);
                let is_sel = dd.selected == idx;
                if is_hov {
                    self.fill_round_rect(item_rc, theme::RADIUS_SM, ColorToken::Accent);
                } else if is_sel {
                    self.fill_round_rect(item_rc, theme::RADIUS_SM, ColorToken::AccentSubtle);
                }
                self.draw_string(
                    opt,
                    if is_hov || is_sel {
                        FontRole::BodyStrong
                    } else {
                        FontRole::Body
                    },
                    TextAlign::Leading,
                    theme::rect(item_rc.left + 10.0, item_rc.top, item_rc.right - 8.0, item_rc.bottom),
                    if is_hov {
                        ColorToken::TextOnAccent
                    } else if is_sel {
                        ColorToken::Accent
                    } else {
                        ColorToken::TextPrimary
                    },
                    true,
                    false,
                );
            }
            if has_scroll {
                let track_top = pop_rc.top + 6.0;
                let track_bot = (pop_rc.bottom - 6.0).max(track_top + 16.0);
                let track_h = (track_bot - track_top).max(16.0);
                let total = dd.options.len().max(1) as f32;
                let thumb_h = ((vis as f32 / total) * track_h).clamp(24.0, track_h);
                let max_off = dd.options.len().saturating_sub(vis).max(1) as f32;
                let ratio = (start as f32 / max_off).clamp(0.0, 1.0);
                let thumb_y = track_top + ratio * (track_h - thumb_h);
                let track_rc = theme::rect(pop_rc.right - 10.0, track_top, pop_rc.right - 4.0, track_bot);
                self.fill_round_rect(track_rc, 3.0, ColorToken::SurfaceSunken);
                let thumb_rc = theme::rect(
                    pop_rc.right - 10.0,
                    thumb_y,
                    pop_rc.right - 4.0,
                    thumb_y + thumb_h,
                );
                self.fill_round_rect(
                    thumb_rc,
                    3.0,
                    if sv.dd_scroll_dragging {
                        ColorToken::Accent
                    } else if sv.dd_scroll_hovered {
                        ColorToken::TextSecondary
                    } else {
                        ColorToken::BorderControl
                    },
                );
            }
        }
    }

    /// Draws Nano Banana seasonal backdrop (respecting Mica/Acrylic transparency), corner ornament,
    /// interactive floating 3D sprite particles (with vector fallback), and celebratory bursts.
    fn draw_seasonal_animation(
        &self,
        client: D2D_RECT_F,
        seasonal: theme::SeasonalTheme,
        model: &UiModel,
        uses_system_backdrop: bool,
    ) {
        use crate::ui::seasonal_decor::SeasonalDecorSlot;
        use windows::Win32::Graphics::Direct2D::D2D1_BITMAP_INTERPOLATION_MODE_LINEAR;

        let Some(target) = self.target.as_ref() else {
            return;
        };
        let w = (client.right - client.left).max(1.0);
        let h = (client.bottom - client.top).max(1.0);
        let t = if model.reduced_motion {
            0.0
        } else {
            model.seasonal_anim_phase
        };
        let dark = self.active_palette == 1;

        // 1. Subtle Nano Banana seasonal ambient backdrop (Invariant 18: low alpha over Mica/Acrylic)
        if model.seasonal_backdrop_enabled {
            let mut cache = self.seasonal_cache.borrow_mut();
            if let Some(bmp) = cache.get_or_decode(target, seasonal, SeasonalDecorSlot::Backdrop) {
                let bmp_sz = unsafe { bmp.GetSize() };
                if bmp_sz.width > 1.0 && bmp_sz.height > 1.0 {
                    // Aspect-fill (cover) without stretching
                    let scale = (w / bmp_sz.width).max(h / bmp_sz.height);
                    let dw = bmp_sz.width * scale;
                    let dh = bmp_sz.height * scale;
                    let dst = theme::rect(
                        client.left + (w - dw) * 0.5,
                        client.top + (h - dh) * 0.5,
                        client.left + (w + dw) * 0.5,
                        client.top + (h + dh) * 0.5,
                    );
                    let opacity = if uses_system_backdrop {
                        if dark { 0.16 } else { 0.14 }
                    } else if dark {
                        0.28
                    } else {
                        0.24
                    };
                    let _clip = AxisClip::new(target, client);
                    unsafe {
                        target.DrawBitmap(
                            bmp,
                            Some(&dst),
                            opacity,
                            D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                            None,
                        );
                    }
                }
            }
        }

        if !model.seasonal_decorations_enabled {
            if !model.seasonal_bursts.is_empty() {
                self.draw_seasonal_bursts_only(seasonal, model);
            }
            return;
        }

        // 2. Subtle transparent corner ornament (bottom-right framing, never blocks controls)
        {
            let mut cache = self.seasonal_cache.borrow_mut();
            if let Some(corner_bmp) =
                cache.get_or_decode(target, seasonal, SeasonalDecorSlot::Corner)
            {
                let orn = (w.min(h) * 0.24).clamp(110.0, 210.0);
                let bob = if model.reduced_motion {
                    0.0
                } else {
                    (t * 0.9).sin() * 3.0
                };
                let dst = theme::rect(
                    client.right - orn - 10.0,
                    client.bottom - orn - 44.0 + bob,
                    client.right - 10.0,
                    client.bottom - 44.0 + bob,
                );
                unsafe {
                    target.DrawBitmap(
                        corner_bmp,
                        Some(&dst),
                        if dark { 0.42 } else { 0.36 },
                        D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                        None,
                    );
                }
            }
        }

        // 3. Theme-specific subtle top accent (fairy lights for Christmas, swaying lanterns for CNY)
        match seasonal {
            theme::SeasonalTheme::Christmas => {
                let light_colors = [0xFFD166u32, 0xEF476F, 0x2ECC71, 0x7CC6FE];
                let count = ((w / 64.0) as usize).clamp(4, 22);
                for i in 0..count {
                    let x = client.left + (i as f32 + 0.5) * (w / count as f32);
                    let y = client.top + theme::K_FLUENT_TITLE_BAR_HEIGHT + 4.0 + ((i % 2) as f32) * 3.0;
                    let twinkle = 0.45 + 0.55 * (t * 2.2 + i as f32 * 1.15).sin().abs();
                    let rgb = light_colors[i % light_colors.len()];
                    if let Some(glow) = self.overlay_brush(rgb, twinkle * (if dark { 0.22 } else { 0.16 })) {
                        let ell = D2D1_ELLIPSE {
                            point: D2D_POINT_2F { x, y },
                            radiusX: 7.0,
                            radiusY: 7.0,
                        };
                        unsafe { target.FillEllipse(&ell, &glow) };
                    }
                    if let Some(core) = self.overlay_brush(rgb, twinkle * 0.68) {
                        let ell = D2D1_ELLIPSE {
                            point: D2D_POINT_2F { x, y },
                            radiusX: 2.3,
                            radiusY: 2.3,
                        };
                        unsafe { target.FillEllipse(&ell, &core) };
                    }
                }
            }
            theme::SeasonalTheme::ChineseNewYear => {
                let lantern_xs = [
                    (client.right - 96.0).max(client.left + 160.0),
                    (client.right - 44.0).max(client.left + 210.0),
                ];
                for (idx, base_x) in lantern_xs.iter().copied().enumerate() {
                    let sway = (t * 1.35 + idx as f32 * 1.1).sin() * 5.0;
                    let top_y = client.top + theme::K_FLUENT_TITLE_BAR_HEIGHT;
                    let cy = top_y + if idx % 2 == 0 { 26.0 } else { 38.0 };
                    let cx = base_x + sway;
                    if let Some(cord) = self.overlay_brush(0xF5C542, if dark { 0.48 } else { 0.55 }) {
                        unsafe {
                            target.DrawLine(
                                D2D_POINT_2F { x: base_x, y: top_y },
                                D2D_POINT_2F { x: cx, y: cy - 10.0 },
                                &cord,
                                1.2,
                                None,
                            );
                            target.DrawLine(
                                D2D_POINT_2F { x: cx, y: cy + 10.0 },
                                D2D_POINT_2F { x: cx + sway * 0.35, y: cy + 20.0 },
                                &cord,
                                1.5,
                                None,
                            );
                        }
                    }
                    if let Some(glow) = self.overlay_brush(0xFF8C42, if dark { 0.16 } else { 0.11 }) {
                        let ell = D2D1_ELLIPSE {
                            point: D2D_POINT_2F { x: cx, y: cy },
                            radiusX: 17.0,
                            radiusY: 15.0,
                        };
                        unsafe { target.FillEllipse(&ell, &glow) };
                    }
                    if let Some(body) = self.overlay_brush(0xD92626, if dark { 0.48 } else { 0.36 }) {
                        let ell = D2D1_ELLIPSE {
                            point: D2D_POINT_2F { x: cx, y: cy },
                            radiusX: 11.0,
                            radiusY: 9.0,
                        };
                        unsafe { target.FillEllipse(&ell, &body) };
                    }
                    if let Some(cap) = self.overlay_brush(0xF5C542, if dark { 0.58 } else { 0.48 }) {
                        let top_cap = theme::rect(cx - 4.5, cy - 10.5, cx + 4.5, cy - 8.0);
                        let bot_cap = theme::rect(cx - 4.0, cy + 8.0, cx + 4.0, cy + 10.5);
                        unsafe {
                            target.FillRectangle(&top_cap, &cap);
                            target.FillRectangle(&bot_cap, &cap);
                        }
                    }
                }
            }
            theme::SeasonalTheme::Easter
            | theme::SeasonalTheme::Sakura
            | theme::SeasonalTheme::MidAutumn
            | theme::SeasonalTheme::Halloween => {}
        }

        // 4. Depth-layered interactive Nano Banana 3D sprites from SeasonalParticleEngine
        let mut cache = self.seasonal_cache.borrow_mut();
        let bmp_a = cache
            .get_or_decode(target, seasonal, SeasonalDecorSlot::SpriteA)
            .cloned();
        let bmp_b = cache
            .get_or_decode(target, seasonal, SeasonalDecorSlot::SpriteB)
            .cloned();
        drop(cache);

        let fallback_rgb = seasonal.accent_shimmer_colors().0;
        let _clip = AxisClip::new(target, client);
        for p in &model.seasonal_ambient {
            let sz = 14.0 + p.depth * 18.0;
            let half = sz * 0.5;
            let alpha = (0.16 + p.depth * (if dark { 0.36 } else { 0.32 })).clamp(0.10, 0.58);
            let bmp = if p.sprite_kind == 0 {
                bmp_a.as_ref()
            } else {
                bmp_b.as_ref()
            };
            if let Some(bmp) = bmp {
                let rad = p.rot_deg.to_radians();
                let (s, c) = rad.sin_cos();
                let rot = Matrix3x2 {
                    M11: c,
                    M12: s,
                    M21: -s,
                    M22: c,
                    M31: p.x - c * p.x + s * p.y,
                    M32: p.y - s * p.x - c * p.y,
                };
                let _xf = TransformScope::new(target, rot);
                let dst = theme::rect(p.x - half, p.y - half, p.x + half, p.y + half);
                unsafe {
                    target.DrawBitmap(
                        bmp,
                        Some(&dst),
                        alpha,
                        D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                        None,
                    );
                }
            } else if let Some(br) = self.overlay_brush(fallback_rgb, alpha) {
                let ell = D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: p.x, y: p.y },
                    radiusX: half * 0.4,
                    radiusY: half * 0.4,
                };
                unsafe { target.FillEllipse(&ell, &br) };
            }
        }

        // 5. Celebratory burst particles (title hat click / transfer completion)
        if !model.seasonal_bursts.is_empty() {
            self.draw_seasonal_bursts_with_bitmaps(
                target,
                bmp_a.as_ref(),
                bmp_b.as_ref(),
                fallback_rgb,
                &model.seasonal_bursts,
            );
        }
    }

    fn draw_seasonal_bursts_only(&self, theme_id: theme::SeasonalTheme, model: &UiModel) {
        use crate::ui::seasonal_decor::SeasonalDecorSlot;
        let Some(target) = self.target.as_ref() else {
            return;
        };
        let mut cache = self.seasonal_cache.borrow_mut();
        let bmp_a = cache
            .get_or_decode(target, theme_id, SeasonalDecorSlot::SpriteA)
            .cloned();
        let bmp_b = cache
            .get_or_decode(target, theme_id, SeasonalDecorSlot::SpriteB)
            .cloned();
        drop(cache);
        self.draw_seasonal_bursts_with_bitmaps(
            target,
            bmp_a.as_ref(),
            bmp_b.as_ref(),
            theme_id.accent_shimmer_colors().0,
            &model.seasonal_bursts,
        );
    }

    fn draw_seasonal_bursts_with_bitmaps(
        &self,
        target: &ID2D1RenderTarget,
        bmp_a: Option<&ID2D1Bitmap>,
        bmp_b: Option<&ID2D1Bitmap>,
        fallback_rgb: u32,
        bursts: &[crate::ui::seasonal_decor::BurstParticle],
    ) {
        use windows::Win32::Graphics::Direct2D::D2D1_BITMAP_INTERPOLATION_MODE_LINEAR;
        for b in bursts {
            let life01 = (b.life / b.max_life.max(0.05)).clamp(0.0, 1.0);
            let alpha = (1.0 - life01 * life01).clamp(0.0, 1.0) * 0.92;
            let scale = 0.75 + 0.35 * (1.0 - life01);
            let half = b.size * scale * 0.5;
            let bmp = if b.sprite_kind == 0 { bmp_a } else { bmp_b };
            if let Some(bmp) = bmp {
                let rad = b.rot_deg.to_radians();
                let (s, c) = rad.sin_cos();
                let rot = Matrix3x2 {
                    M11: c,
                    M12: s,
                    M21: -s,
                    M22: c,
                    M31: b.x - c * b.x + s * b.y,
                    M32: b.y - s * b.x - c * b.y,
                };
                let _xf = TransformScope::new(target, rot);
                let dst = theme::rect(b.x - half, b.y - half, b.x + half, b.y + half);
                unsafe {
                    target.DrawBitmap(
                        bmp,
                        Some(&dst),
                        alpha,
                        D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                        None,
                    );
                }
            } else if let Some(br) = self.overlay_brush(fallback_rgb, alpha) {
                let ell = D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: b.x, y: b.y },
                    radiusX: half * 0.5,
                    radiusY: half * 0.5,
                };
                unsafe { target.FillEllipse(&ell, &br) };
            }
        }
    }

    /// to avoid per-frame COM/GPU allocations.
    fn overlay_brush(&self, rgb: u32, alpha: f32) -> Option<ID2D1SolidColorBrush> {
        let color = theme::to_d2d1(theme::rgb(rgb, alpha.clamp(0.0, 1.0)));
        if let Some(brush) = self.dynamic_brush.as_ref() {
            unsafe { brush.SetColor(&color) };
            return Some(brush.clone());
        }
        let target = self.target.as_ref()?;
        unsafe { target.CreateSolidColorBrush(&color, None).ok() }
    }

    fn fill_radial_bloom(
        &self,
        center_x: f32,
        center_y: f32,
        radius: f32,
        rgb: u32,
        alpha: f32,
    ) {
        let Some(target) = self.target.as_ref() else {
            return;
        };
        use windows::Win32::Graphics::Direct2D::Common::D2D1_GRADIENT_STOP;
        use windows::Win32::Graphics::Direct2D::{
            D2D1_EXTEND_MODE_CLAMP, D2D1_GAMMA_2_2, D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES,
        };
        let stops = [
            D2D1_GRADIENT_STOP {
                position: 0.0,
                color: theme::to_d2d1(theme::rgb(rgb, alpha)),
            },
            D2D1_GRADIENT_STOP {
                position: 1.0,
                color: theme::to_d2d1(theme::rgb(rgb, 0.0)),
            },
        ];
        // SAFETY: target is alive.
        unsafe {
            let Ok(stop_collection) = target.CreateGradientStopCollection(
                &stops,
                D2D1_GAMMA_2_2,
                D2D1_EXTEND_MODE_CLAMP,
            ) else {
                return;
            };
            let props = D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
                center: D2D_POINT_2F {
                    x: center_x,
                    y: center_y,
                },
                gradientOriginOffset: D2D_POINT_2F { x: 0.0, y: 0.0 },
                radiusX: radius,
                radiusY: radius,
            };
            let Ok(brush) = target.CreateRadialGradientBrush(
                &props,
                None,
                &stop_collection,
            ) else {
                return;
            };
            let ellipse = windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
                point: D2D_POINT_2F {
                    x: center_x,
                    y: center_y,
                },
                radiusX: radius,
                radiusY: radius,
            };
            let _ = target.FillEllipse(&ellipse, &brush);
        }
    }

    /// Startup layer: the design's iridescent wash, hero wordmark, subtitle, spinner and caption.
    fn draw_fluent_startup_loading(&self, layout: &Layout, model: &UiModel) {
        let Some(target) = self.target.as_ref() else {
            return;
        };
        let width = theme::width(layout.client);
        let height = theme::height(layout.client);
        let is_dark = model.theme == ThemeMode::Dark;

        // Base canvas
        if is_dark {
            self.fill_rect(layout.client, ColorToken::Canvas);
        } else if let Some(base_brush) = self.overlay_brush(0xF6F8FC, 1.0) {
            // SAFETY: target is alive.
            unsafe {
                let _ = target.FillRectangle(&layout.client, &base_brush);
            }
        } else {
            self.fill_rect(layout.client, ColorToken::Canvas);
        }

        let radius = width.max(height) * 0.65;
        if is_dark {
            // Soft deep aurora blooms in dark mode (fade to 0 opacity with no hard edges)
            self.fill_radial_bloom(width * 0.15, height * 0.12, radius, 0x223A68, 0.45);
            self.fill_radial_bloom(width * 0.88, height * 0.10, radius * 0.85, 0x482454, 0.40);
            self.fill_radial_bloom(width * 0.92, height * 0.90, radius, 0x3A2046, 0.40);
            self.fill_radial_bloom(width * 0.08, height * 0.88, radius * 0.8, 0x1E3658, 0.42);
        } else {
            // Radiant pastel mesh gradient blooms from Figma Frame 169013:3649
            self.fill_radial_bloom(width * 0.18, height * 0.12, radius, 0xDFEDFF, 0.80);
            self.fill_radial_bloom(width * 0.88, height * 0.10, radius * 0.85, 0xF6C8F2, 0.70);
            self.fill_radial_bloom(width * 0.92, height * 0.92, radius, 0xFDE7F4, 0.80);
            self.fill_radial_bloom(width * 0.08, height * 0.88, radius * 0.8, 0xDCEBFF, 0.70);
        }

        self.draw_branded_app_title(
            if model.app_title.is_empty() {
                "SuperCopy"
            } else {
                &model.app_title
            },
            FontRole::Hero,
            TextAlign::Center,
            layout.startup_title,
            model,
            true,
        );
        self.draw_string(
            crate::ui::i18n::tf("app.tagline"),
            FontRole::Subtitle,
            TextAlign::Center,
            layout.startup_subtitle,
            ColorToken::TextSecondary,
            false,
            false,
        );

        // Spinner: 64px Fluent accent ring spinner
        if !theme::is_empty(layout.startup_spinner) {
            let cx = (layout.startup_spinner.left + layout.startup_spinner.right) * 0.5;
            let cy = (layout.startup_spinner.top + layout.startup_spinner.bottom) * 0.5;
            let r = (theme::width(layout.startup_spinner)
                .min(theme::height(layout.startup_spinner))
                * 0.5
                - 4.0)
                .max(6.0);

            let track_alpha = if is_dark { 0.12 } else { 0.15 };
            let track_color = if is_dark { 0xFFFFFF } else { 0x005FB8 };
            if let Some(track) = self.overlay_brush(track_color, track_alpha) {
                let ellipse = windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: cx, y: cy },
                    radiusX: r,
                    radiusY: r,
                };
                // SAFETY: the target and brush are alive.
                unsafe {
                    let _ = target.DrawEllipse(&ellipse, &track, 3.5, None::<&ID2D1StrokeStyle>);
                }
            }
            let segments = 36;
            let sweep = std::f32::consts::PI * 1.5;
            let accent_rgb = if is_dark { 0x60CDFF } else { 0x005FB8 };
            for index in 0..segments {
                let t0 = index as f32 / segments as f32;
                let t1 = (index + 1) as f32 / segments as f32;
                let a0 = model.loading_angle + t0 * sweep;
                let a1 = model.loading_angle + t1 * sweep;
                let Some(brush) = self.overlay_brush(accent_rgb, 0.2 + 0.8 * t0) else {
                    continue;
                };
                // SAFETY: the target and brush are alive; the stroke style may be null.
                unsafe {
                    let _ = target.DrawLine(
                        D2D_POINT_2F {
                            x: cx + r * a0.cos(),
                            y: cy + r * a0.sin(),
                        },
                        D2D_POINT_2F {
                            x: cx + r * a1.cos(),
                            y: cy + r * a1.sin(),
                        },
                        &brush,
                        3.5,
                        self.round_stroke.as_ref(),
                    );
                }
            }
        }

        self.draw_string(
            "Getting things ready…",
            FontRole::Body,
            TextAlign::Center,
            layout.startup_status,
            ColorToken::TextSecondary,
            false,
            false,
        );
    }

    /// One self-drawn caption button (hamburger or one of the three window buttons).
    fn draw_caption_button(
        &self,
        rect: D2D_RECT_F,
        hit: UiHit,
        glyph: CaptionGlyph,
        model: &UiModel,
    ) {
        if theme::is_empty(rect) {
            return;
        }
        let hovered = model.hovered == hit;
        let pressed = model.pressed == hit;
        let danger = glyph == CaptionGlyph::Close;
        if hovered || pressed {
            let fill = if pressed {
                if danger {
                    ColorToken::Danger
                } else {
                    ColorToken::SurfaceSunken
                }
            } else if danger {
                ColorToken::Danger
            } else {
                ColorToken::SurfaceHover
            };
            self.fill_rect(rect, fill);
        }
        let token = if danger && (hovered || pressed) {
            ColorToken::TextOnAccent
        } else {
            ColorToken::TextPrimary
        };
        let Some(target) = self.target.as_ref() else {
            return;
        };
        let Some(brush) = self.brush(token) else {
            return;
        };
        let cx = (rect.left + rect.right) * 0.5;
        let cy = (rect.top + rect.bottom) * 0.5;
        let style = self.round_stroke.as_ref();
        // SAFETY: the target and brush are alive.
        unsafe {
            match glyph {
                CaptionGlyph::Menu => {
                    for offset in [-5.0f32, 0.0, 5.0] {
                        let _ = target.DrawLine(
                            D2D_POINT_2F { x: cx - 7.0, y: cy + offset },
                            D2D_POINT_2F { x: cx + 7.0, y: cy + offset },
                            brush,
                            1.5,
                            style,
                        );
                    }
                }
                CaptionGlyph::Overflow => {
                    for offset in [-6.0f32, 0.0, 6.0] {
                        let _ = target.FillEllipse(
                            &windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
                                point: D2D_POINT_2F {
                                    x: cx + offset,
                                    y: cy,
                                },
                                radiusX: 1.6,
                                radiusY: 1.6,
                            },
                            brush,
                        );
                    }
                }
                CaptionGlyph::Minimize => {
                    let _ = target.DrawLine(
                        D2D_POINT_2F { x: cx - 5.0, y: cy },
                        D2D_POINT_2F { x: cx + 5.0, y: cy },
                        brush,
                        1.2,
                        None::<&ID2D1StrokeStyle>,
                    );
                }
                CaptionGlyph::Maximize => {
                    let _ = target.DrawRectangle(
                        &theme::rect(cx - 5.0, cy - 5.0, cx + 5.0, cy + 5.0),
                        brush,
                        1.2,
                        None::<&ID2D1StrokeStyle>,
                    );
                }
                CaptionGlyph::Restore => {
                    // Windows 11 native Restore glyph: rounded front square (bottom-left) +
                    // clipped top-right L-frame peeking 2 DIP behind so zero lines intersect.
                    let front = D2D1_ROUNDED_RECT {
                        rect: theme::rect(cx - 5.0, cy - 3.0, cx + 3.0, cy + 5.0),
                        radiusX: 1.5,
                        radiusY: 1.5,
                    };
                    let _ = target.DrawRoundedRectangle(&front, brush, 1.15, None::<&ID2D1StrokeStyle>);
                    // Back window top-left vertical stub -> top edge -> right edge -> bottom-right stub
                    let _ = target.DrawLine(
                        D2D_POINT_2F { x: cx - 3.0, y: cy - 3.0 },
                        D2D_POINT_2F { x: cx - 3.0, y: cy - 5.0 },
                        brush,
                        1.15,
                        None::<&ID2D1StrokeStyle>,
                    );
                    let _ = target.DrawLine(
                        D2D_POINT_2F { x: cx - 3.0, y: cy - 5.0 },
                        D2D_POINT_2F { x: cx + 5.0, y: cy - 5.0 },
                        brush,
                        1.15,
                        None::<&ID2D1StrokeStyle>,
                    );
                    let _ = target.DrawLine(
                        D2D_POINT_2F { x: cx + 5.0, y: cy - 5.0 },
                        D2D_POINT_2F { x: cx + 5.0, y: cy + 3.0 },
                        brush,
                        1.15,
                        None::<&ID2D1StrokeStyle>,
                    );
                    let _ = target.DrawLine(
                        D2D_POINT_2F { x: cx + 5.0, y: cy + 3.0 },
                        D2D_POINT_2F { x: cx + 3.0, y: cy + 3.0 },
                        brush,
                        1.15,
                        None::<&ID2D1StrokeStyle>,
                    );
                }
                CaptionGlyph::Close => {
                    let _ = target.DrawLine(
                        D2D_POINT_2F { x: cx - 5.0, y: cy - 5.0 },
                        D2D_POINT_2F { x: cx + 5.0, y: cy + 5.0 },
                        brush,
                        1.2,
                        None::<&ID2D1StrokeStyle>,
                    );
                    let _ = target.DrawLine(
                        D2D_POINT_2F { x: cx + 5.0, y: cy - 5.0 },
                        D2D_POINT_2F { x: cx - 5.0, y: cy + 5.0 },
                        brush,
                        1.2,
                        None::<&ID2D1StrokeStyle>,
                    );
                }
            }
        }
        // Native Win11 titlebar caption buttons (Minimize/Maximize/Close) never paint a sticky focus ring.
    }

    fn draw_fluent_search(&self, layout: &Layout, model: &UiModel) {
        if theme::is_empty(layout.search_panel) {
            return;
        }
        let rows_to_show = model.search_hits.len().clamp(1, layout.search_rows.len());
        let panel_bottom = layout.search_rows[rows_to_show - 1].bottom + 8.0;
        let panel = theme::rect(
            layout.search_panel.left,
            layout.search_panel.top,
            layout.search_panel.right,
            panel_bottom,
        );
        self.fill_solid_round_rect(panel, theme::RADIUS_MD, ColorToken::Surface);
        self.stroke_round_rect(panel, theme::RADIUS_MD, ColorToken::BorderSubtle, 1.0);

        if model.search_hits.is_empty() {
            self.draw_string(
                crate::ui::i18n::tf("search.empty"),
                FontRole::Body,
                TextAlign::Center,
                layout.search_rows[0],
                ColorToken::TextSecondary,
                false,
                false,
            );
            return;
        }

        for (i, hit) in model.search_hits.iter().take(layout.search_rows.len()).enumerate() {
            let row = layout.search_rows[i];
            let selected = i as i32 == model.search_selected;
            let hovered = model.hovered == UiHit::SearchResult(i);
            if selected {
                self.fill_round_rect(row, theme::RADIUS_SM, ColorToken::AccentSubtle);
            } else if hovered {
                self.fill_round_rect(row, theme::RADIUS_SM, ColorToken::SurfaceSunken);
            }
            let badge = match hit.kind {
                crate::ui::search::SearchHitKind::Function => {
                    crate::ui::i18n::tf("search.group.functions")
                }
                crate::ui::search::SearchHitKind::File => {
                    crate::ui::i18n::tf("search.group.files")
                }
            };
            let badge_rect = theme::rect(row.right - 76.0, row.top, row.right - 10.0, row.bottom);
            let label_rect = theme::rect(row.left + 12.0, row.top + 2.0, badge_rect.left - 8.0, row.top + 20.0);
            let detail_rect = theme::rect(row.left + 12.0, row.top + 19.0, badge_rect.left - 8.0, row.bottom - 2.0);
            self.draw_string(
                &hit.label,
                FontRole::BodyStrong,
                TextAlign::Leading,
                label_rect,
                if selected { ColorToken::Accent } else { ColorToken::TextPrimary },
                false,
                true,
            );
            self.draw_string(
                &hit.detail,
                FontRole::Micro,
                TextAlign::Leading,
                detail_rect,
                ColorToken::TextSecondary,
                false,
                true,
            );
            self.draw_string(
                badge,
                FontRole::Micro,
                TextAlign::Trailing,
                badge_rect,
                ColorToken::TextSecondary,
                false,
                false,
            );
        }
    }

    fn draw_fluent_top_bar(&self, layout: &Layout, model: &UiModel) {
        let uses_mica = self
            .d2d_backend
            .as_ref()
            .map(|b| b.uses_composition_alpha)
            .unwrap_or(false);
        if uses_mica {
            let surface_rgb = self.palette_colors[self.active_palette].colors
                [theme::token_index(ColorToken::Surface)]
            .rgb;
            if let (Some(target), Some(br)) = (self.target.as_ref(), self.overlay_brush(surface_rgb, 0.72)) {
                unsafe { target.FillRectangle(&layout.title_bar, &br) };
            } else {
                self.fill_rect(layout.title_bar, ColorToken::Surface);
            }
        } else if let Some(target) = self.target.as_ref() {
            // Blit pre-rendered physical-pixel top-bar GPU offscreen chrome layer (rebuilt only on
            // resize, DPI change, palette switch, or device loss).
            let tb_w = theme::width(layout.title_bar);
            let tb_h = theme::height(layout.title_bar);
            let mut cache = self.gpu_cache.borrow_mut();
            let valid = cache.topbar_layer.as_ref().is_some_and(|l| {
                (l.dip_w - tb_w).abs() < 0.5
                    && (l.dip_h - tb_h).abs() < 0.5
                    && l.dpi == self.dpi
                    && l.palette_index == self.active_palette
            });
            if !valid {
                let surface_col = theme::to_d2d1(
                    self.palette_colors[self.active_palette].colors
                        [theme::token_index(ColorToken::Surface)],
                );
                let border_col = theme::to_d2d1(
                    self.palette_colors[self.active_palette].colors
                        [theme::token_index(ColorToken::BorderSubtle)],
                );
                cache.topbar_layer =
                    crate::ui::d2d_backend::GpuResourceCache::build_physical_offscreen_layer(
                        target,
                        tb_w,
                        tb_h,
                        self.dpi,
                        self.active_palette,
                        |off_rt| unsafe {
                            if let Ok(br) = off_rt.CreateSolidColorBrush(&surface_col, None) {
                                let rc = theme::rect(0.0, 0.0, tb_w, tb_h);
                                off_rt.FillRectangle(&rc, &br);
                            }
                            if let Ok(bbr) = off_rt.CreateSolidColorBrush(&border_col, None) {
                                let line = theme::rect(0.0, (tb_h - 1.0).max(0.0), tb_w, tb_h);
                                off_rt.FillRectangle(&line, &bbr);
                            }
                        },
                    );
            }
            if let Some(layer) = cache.topbar_layer.as_ref() {
                unsafe {
                    target.DrawBitmap(
                        &layer.bitmap,
                        Some(&layout.title_bar),
                        1.0,
                        windows::Win32::Graphics::Direct2D::D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                        None,
                    );
                }
            } else {
                drop(cache);
                self.fill_rect(layout.title_bar, ColorToken::Surface);
            }
        } else {
            self.fill_rect(layout.title_bar, ColorToken::Surface);
        }
        let separator = theme::rect(
            layout.title_bar.left,
            layout.title_bar.bottom - 1.0,
            layout.title_bar.right,
            layout.title_bar.bottom,
        );
        self.fill_rect(separator, ColorToken::BorderSubtle);

        let title_text = if model.app_title.is_empty() {
            "SuperCopy"
        } else {
            &model.app_title
        };
        if model.mini_mode {
            self.draw_fluent_mini_mode(layout, model);
            return;
        }
        if model.sidebar_tab != 2 {
            self.draw_caption_button(
                theme::rect(
                    layout.sidebar_hamburger.left + 4.0,
                    layout.sidebar_hamburger.top + 4.0,
                    layout.sidebar_hamburger.right - 4.0,
                    layout.sidebar_hamburger.bottom - 4.0,
                ),
                UiHit::SidebarHamburger,
                CaptionGlyph::Menu,
                model,
            );
            let title_r = if !theme::is_empty(layout.search_box) {
                layout.search_box.left - 12.0
            } else {
                layout.app_menu_button.left - 12.0
            };
            if title_r > layout.sidebar_hamburger.right + 48.0 {
                let title_rect = theme::rect(
                    layout.sidebar_hamburger.right + 8.0,
                    0.0,
                    title_r,
                    theme::K_FLUENT_TITLE_BAR_HEIGHT,
                );
                self.draw_branded_app_title(
                    title_text,
                    FontRole::BodyStrong,
                    TextAlign::Leading,
                    title_rect,
                    model,
                    false,
                );
            }
        } else {
            let title_rect = theme::rect(
                16.0,
                0.0,
                layout.app_menu_button.left - 12.0,
                theme::K_FLUENT_TITLE_BAR_HEIGHT,
            );
            self.draw_branded_app_title(
                title_text,
                FontRole::BodyStrong,
                TextAlign::Leading,
                title_rect,
                model,
                false,
            );
        }

        // Quick Theme & Holiday button + Compact Mini-Mode toggle next to `⋯`.
        if !theme::is_empty(layout.mini_mode_btn) {
            let hov = model.hovered == UiHit::MiniModeToggle;
            let active = model.mini_mode;
            if hov || active {
                self.fill_round_rect(
                    layout.mini_mode_btn,
                    theme::RADIUS_SM,
                    if active { ColorToken::AccentSubtle } else { ColorToken::SurfaceHover },
                );
            }
            if let (Some(target), Some(br)) = (
                self.target.as_ref(),
                self.brush(if active { ColorToken::Accent } else { ColorToken::TextSecondary }),
            ) {
                let cx = (layout.mini_mode_btn.left + layout.mini_mode_btn.right) * 0.5;
                let cy = (layout.mini_mode_btn.top + layout.mini_mode_btn.bottom) * 0.5;
                let outer = theme::rect(cx - 7.0, cy - 5.5, cx + 7.0, cy + 5.5);
                let inner = theme::rect(cx + 0.5, cy - 0.5, cx + 6.0, cy + 4.5);
                unsafe {
                    target.DrawRectangle(&outer, br, 1.3, None);
                    target.FillRectangle(&inner, br);
                }
            }
        }
        if !theme::is_empty(layout.quick_theme_btn) {
            let hov = model.hovered == UiHit::QuickThemeBtn;
            let active = model.theme_popover_open || model.seasonal_theme.is_some();
            if hov || model.theme_popover_open {
                self.fill_round_rect(
                    layout.quick_theme_btn,
                    theme::RADIUS_SM,
                    if model.theme_popover_open {
                        ColorToken::AccentSubtle
                    } else {
                        ColorToken::SurfaceHover
                    },
                );
            }
            // Crisp 4-point sparkle/theme glyph
            if let (Some(target), Some(br)) = (
                self.target.as_ref(),
                self.brush(if active { ColorToken::Accent } else { ColorToken::TextSecondary }),
            ) {
                let cx = (layout.quick_theme_btn.left + layout.quick_theme_btn.right) * 0.5;
                let cy = (layout.quick_theme_btn.top + layout.quick_theme_btn.bottom) * 0.5;
                let r = 6.5f32;
                unsafe {
                    target.DrawLine(
                        D2D_POINT_2F { x: cx, y: cy - r },
                        D2D_POINT_2F { x: cx, y: cy + r },
                        br,
                        1.4,
                        self.round_stroke.as_ref(),
                    );
                    target.DrawLine(
                        D2D_POINT_2F { x: cx - r, y: cy },
                        D2D_POINT_2F { x: cx + r, y: cy },
                        br,
                        1.4,
                        self.round_stroke.as_ref(),
                    );
                    let d = r * 0.48;
                    target.DrawLine(
                        D2D_POINT_2F { x: cx - d, y: cy - d },
                        D2D_POINT_2F { x: cx + d, y: cy + d },
                        br,
                        1.2,
                        self.round_stroke.as_ref(),
                    );
                    target.DrawLine(
                        D2D_POINT_2F { x: cx + d, y: cy - d },
                        D2D_POINT_2F { x: cx - d, y: cy + d },
                        br,
                        1.2,
                        self.round_stroke.as_ref(),
                    );
                }
            }
        }

        // The application menu (`⋯`): every top-level menu of the old bar is reachable here.
        self.draw_caption_button(
            layout.app_menu_button,
            UiHit::AppMenuOverflow,
            CaptionGlyph::Overflow,
            model,
        );

        // Search frame; the native EDIT that owns the text is inset inside it.
        // Paint opaque SurfaceSunken so it matches WM_CTLCOLOREDIT pixel-for-pixel (no gray box seam).
        if model.sidebar_tab != 2 && !theme::is_empty(layout.search_box) {
            let focused = model.focused == UiHit::SearchBox;
            let hovered = model.hovered == UiHit::SearchBox;
            self.fill_solid_round_rect(layout.search_box, theme::RADIUS_MD, ColorToken::SurfaceSunken);
            if !model.search_edit_visible {
                let empty = model.search_query.is_empty();
                self.draw_string(if empty { crate::ui::i18n::tf("fluent.search") } else { &model.search_query },
                    FontRole::Body, TextAlign::Leading,
                    theme::rect(layout.search_box.left + 32.0, layout.search_box.top,
                        layout.search_box.right - 10.0, layout.search_box.bottom),
                    if empty { ColorToken::TextSecondary } else { ColorToken::TextPrimary }, true, true);
            }
            self.stroke_round_rect(
                layout.search_box,
                theme::RADIUS_MD,
                if focused || hovered {
                    ColorToken::Accent
                } else {
                    ColorToken::BorderControl
                },
                1.0,
            );
            if focused {
                if let (Some(target), Some(accent_brush)) =
                    (self.target.as_ref(), self.brush(ColorToken::Accent))
                {
                    let y = layout.search_box.bottom - 1.0;
                    // SAFETY: target and brush are alive for this frame.
                    unsafe {
                        target.DrawLine(
                            D2D_POINT_2F {
                                x: layout.search_box.left + 6.0,
                                y,
                            },
                            D2D_POINT_2F {
                                x: layout.search_box.right - 6.0,
                                y,
                            },
                            accent_brush,
                            2.0,
                            self.round_stroke.as_ref(),
                        );
                    }
                }
            }
            if let (Some(target), Some(brush)) =
                (self.target.as_ref(), self.brush(ColorToken::TextSecondary))
            {
                let mc = D2D_POINT_2F {
                    x: layout.search_box.left + 16.0,
                    y: (layout.search_box.top + layout.search_box.bottom) * 0.5,
                };
                // SAFETY: the target and brush are alive.
                unsafe {
                    target.DrawEllipse(
                        &windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
                            point: mc,
                            radiusX: 4.5,
                            radiusY: 4.5,
                        },
                        brush,
                        1.4,
                        None::<&ID2D1StrokeStyle>,
                    );
                    target.DrawLine(
                        D2D_POINT_2F {
                            x: mc.x + 3.2,
                            y: mc.y + 3.2,
                        },
                        D2D_POINT_2F {
                            x: mc.x + 7.0,
                            y: mc.y + 7.0,
                        },
                        brush,
                        1.4,
                        self.round_stroke.as_ref(),
                    );
                }
            }
            if self.is_focused(UiHit::SearchBox, model) {
                // Keep keyboard focus ring cleanly inset so it never clips at the top window edge.
                let inset_rc = theme::inset(layout.search_box, 1.0);
                self.stroke_round_rect(inset_rc, theme::RADIUS_MD, ColorToken::Accent, 1.5);
            }
        }

        self.draw_caption_button(
            layout.caption_minimize,
            UiHit::CaptionMinimize,
            CaptionGlyph::Minimize,
            model,
        );
        self.draw_caption_button(
            layout.caption_maximize,
            UiHit::CaptionMaximize,
            if model.window_maximized {
                CaptionGlyph::Restore
            } else {
                CaptionGlyph::Maximize
            },
            model,
        );
        self.draw_caption_button(
            layout.caption_close,
            UiHit::CaptionClose,
            CaptionGlyph::Close,
            model,
        );
    }

    fn draw_fluent_sidebar(&self, layout: &Layout, model: &UiModel) {
        // Collapsed pane: every sidebar rectangle is empty, so there is nothing to paint.
        if theme::is_empty(layout.sidebar) {
            return;
        }
        // Pre-render static sidebar background chrome into a high-DPI physical-pixel offscreen
        // GPU texture (`dip_size * (dpi / 96.0)`) so 125%-200%+ displays stay razor-sharp.
        let sb_w = theme::width(layout.sidebar);
        let sb_h = theme::height(layout.sidebar);
        let uses_mica = self
            .d2d_backend
            .as_ref()
            .map(|b| b.uses_composition_alpha)
            .unwrap_or(false)
            || model.window_glass;
        if let Some(target) = self.target.as_ref() {
            if self.liquid_glass.draw_panel(target, layout.sidebar, self.dpi) {
                self.fill_rect(
                    theme::rect(
                        layout.sidebar.right - 1.0,
                        layout.sidebar.top,
                        layout.sidebar.right,
                        layout.sidebar.bottom,
                    ),
                    ColorToken::BorderSubtle,
                );
            } else {
                let needs_rebuild = {
                    let cache = self.gpu_cache.borrow();
                    match cache.sidebar_layer.as_ref() {
                        Some(layer) => {
                            (layer.dip_w - sb_w).abs() > 0.5
                                || (layer.dip_h - sb_h).abs() > 0.5
                                || layer.dpi != self.dpi
                                || layer.palette_index != self.active_palette
                        }
                        None => true,
                    }
                };
                if needs_rebuild {
                    let bg_rgb = self.palette_colors[self.active_palette].colors
                        [theme::token_index(ColorToken::SidebarBackground)]
                    .rgb;
                    let border_rgb = self.palette_colors[self.active_palette].colors
                        [theme::token_index(ColorToken::BorderSubtle)]
                    .rgb;
                    let is_sys_backdrop = matches!(
                        model.backdrop_material.as_str(),
                        "mica" | "mica_alt" | "acrylic"
                    );
                    let alpha = if is_sys_backdrop {
                        (0.20 + 0.52 * model.glass_params.surface_alpha.clamp(0.0, 1.0))
                            .clamp(0.18, 0.72)
                    } else if uses_mica {
                        0.68
                    } else {
                        1.0
                    };
                    let built = crate::ui::d2d_backend::GpuResourceCache::build_physical_offscreen_layer(
                        target,
                        sb_w,
                        sb_h,
                        self.dpi,
                        self.active_palette,
                        |off_rt| unsafe {
                            let bg_col = theme::to_d2d1(theme::rgb(bg_rgb, alpha));
                            if let Ok(br) = off_rt.CreateSolidColorBrush(&bg_col, None) {
                                off_rt.FillRectangle(&theme::rect(0.0, 0.0, sb_w, sb_h), &br);
                            }
                            let bd_col = theme::to_d2d1(theme::rgb(border_rgb, 0.85));
                            if let Ok(bd) = off_rt.CreateSolidColorBrush(&bd_col, None) {
                                off_rt.FillRectangle(&theme::rect(sb_w - 1.0, 0.0, sb_w, sb_h), &bd);
                            }
                        },
                    );
                    self.gpu_cache.borrow_mut().sidebar_layer = built;
                }
                if let Some(layer) = self.gpu_cache.borrow().sidebar_layer.as_ref() {
                    unsafe {
                        target.DrawBitmap(
                            &layer.bitmap,
                            Some(&layout.sidebar),
                            1.0,
                            D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                            None,
                        );
                    }
                } else {
                    self.fill_rect(layout.sidebar, ColorToken::SurfaceSunken);
                }
            }
        } else {
            self.fill_rect(layout.sidebar, ColorToken::SurfaceSunken);
        }

        self.draw_string(
            crate::ui::i18n::tf("fluent.workspace"),
            FontRole::Micro,
            TextAlign::Leading,
            layout.sidebar_workspace_label,
            ColorToken::TextSecondary,
            false,
            false,
        );

        for (_nav_idx, (rect, hit, label, active, icon_idx)) in [
            (
                layout.sidebar_nav_home,
                UiHit::SidebarNavHome,
                crate::ui::i18n::tf("fluent.nav.home"),
                model.sidebar_tab == 6,
                5usize,
            ),
            (
                layout.sidebar_nav_transfers,
                UiHit::SidebarNavTransfers,
                crate::ui::i18n::tf("fluent.nav.transfers"),
                model.sidebar_tab == 0,
                0usize,
            ),
            (
                layout.sidebar_nav_history,
                UiHit::SidebarNavHistory,
                crate::ui::i18n::tf("fluent.nav.history"),
                model.sidebar_tab == 1,
                1usize,
            ),
            (
                layout.sidebar_nav_sites,
                UiHit::SidebarNavSites,
                crate::ui::i18n::tf("fluent.nav.sites"),
                model.sidebar_tab == 4,
                3usize,
            ),
            (
                layout.sidebar_nav_lan,
                UiHit::SidebarNavLan,
                crate::ui::i18n::tf("fluent.nav.lan"),
                model.sidebar_tab == 5,
                4usize,
            ),
            (
                layout.sidebar_nav_jobs,
                UiHit::SidebarNavJobs,
                crate::ui::i18n::tf("fluent.nav.jobs"),
                model.sidebar_tab == 7,
                6usize,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            if theme::is_empty(rect) {
                continue;
            }
            let drag_drop_hit = model.browser_drag_active
                && ((hit == UiHit::SidebarNavTransfers && model.browser_drag_target_tab == Some(0))
                    || (hit == UiHit::SidebarNavLan && model.browser_drag_target_tab == Some(5)));
            if drag_drop_hit {
                self.fill_glass_accent_round_rect(rect, theme::RADIUS_SM, true);
                self.stroke_round_rect(rect, theme::RADIUS_SM, ColorToken::Accent, 1.5);
            } else if active {
                self.fill_round_rect(rect, theme::RADIUS_SM, ColorToken::SurfaceHover);
            } else if model.hovered == hit {
                self.fill_round_rect(rect, theme::RADIUS_SM, ColorToken::Surface);
            }
            if active || model.hovered == hit {
                self.draw_fluent_reveal_glow(rect, theme::RADIUS_SM, model, 0.14);
            }
            if active {
                let pill_cy = if model.nav_pill_y > 0.0 && !model.reduced_motion {
                    model.nav_pill_y
                } else {
                    (rect.top + rect.bottom) * 0.5
                };
                let half_h = ((rect.bottom - rect.top) * 0.5 - 7.0).max(6.0);
                let pill = theme::rect(rect.left + 3.0, pill_cy - half_h, rect.left + 6.0, pill_cy + half_h);
                self.fill_round_rect(pill, 1.5, ColorToken::Accent);
            }
            let icon_cy = (rect.top + rect.bottom) * 0.5;
            let icon_rc = theme::rect(rect.left + 13.0, icon_cy - 7.0, rect.left + 27.0, icon_cy + 7.0);
            let icon_color = if active {
                ColorToken::Accent
            } else {
                ColorToken::TextSecondary
            };
            self.draw_fluent_nav_icon(icon_rc, icon_idx, icon_color);

            let show_badge = hit == UiHit::SidebarNavTransfers
                && (model.running || model.active_count > 0);
            let text_right = if show_badge { rect.right - 36.0 } else { rect.right - 8.0 };
            self.draw_string(
                label,
                if active {
                    FontRole::BodyStrong
                } else {
                    FontRole::Body
                },
                TextAlign::Leading,
                theme::rect(rect.left + 36.0, rect.top, text_right, rect.bottom),
                if active {
                    ColorToken::TextPrimary
                } else {
                    ColorToken::TextSecondary
                },
                true,
                false,
            );
            if show_badge {
                let badge_rc = theme::rect(
                    rect.right - 32.0,
                    icon_cy - 9.0,
                    rect.right - 8.0,
                    icon_cy + 9.0,
                );
                self.fill_round_rect(badge_rc, 9.0, ColorToken::Accent);
                let count_str = model.active_count.max(1).to_string();
                self.draw_string(
                    &count_str,
                    FontRole::Micro,
                    TextAlign::Center,
                    badge_rc,
                    ColorToken::TextOnAccent,
                    false,
                    false,
                );
            }
            if self.is_focused(hit, model) {
                self.draw_focus_ring(theme::inset(rect, 2.0), theme::RADIUS_SM);
            }
        }

        // Indented sidebar sub-items: `└ New Transfer` under Transfers and `└ <Peer>` under LAN.
        if model.sidebar_transfers_sub_visible && !theme::is_empty(layout.sidebar_nav_transfers_sub) {
            let rect = layout.sidebar_nav_transfers_sub;
            let active = model.sidebar_tab == 0 && model.composer_open;
            let hovered = model.hovered == UiHit::SidebarNavTransfersSub;
            if active {
                self.fill_round_rect(rect, theme::RADIUS_SM, ColorToken::SurfaceHover);
            } else if hovered {
                self.fill_round_rect(rect, theme::RADIUS_SM, ColorToken::Surface);
            }
            if active || hovered {
                self.draw_fluent_reveal_glow(rect, theme::RADIUS_SM, model, 0.12);
            }
            if active {
                let cy = (rect.top + rect.bottom) * 0.5;
                let pill = theme::rect(rect.left + 3.0, cy - 6.0, rect.left + 6.0, cy + 6.0);
                self.fill_round_rect(pill, 1.5, ColorToken::Accent);
            }
            let label = format!("└ {}", crate::ui::i18n::tf("fluent.composer.title"));
            self.draw_string(
                &label,
                if active { FontRole::CaptionStrong } else { FontRole::Caption },
                TextAlign::Leading,
                theme::rect(rect.left + 12.0, rect.top, rect.right - 8.0, rect.bottom),
                if active { ColorToken::Accent } else { ColorToken::TextSecondary },
                true,
                false,
            );
        }

        if !model.sidebar_lan_sub_label.is_empty() && !theme::is_empty(layout.sidebar_nav_lan_sub) {
            let rect = layout.sidebar_nav_lan_sub;
            let active = model.sidebar_tab == 5 && model.lan_peer_drop_page_open;
            let hovered = model.hovered == UiHit::SidebarNavLanSub;
            if active {
                self.fill_round_rect(rect, theme::RADIUS_SM, ColorToken::SurfaceHover);
            } else if hovered {
                self.fill_round_rect(rect, theme::RADIUS_SM, ColorToken::Surface);
            }
            if active || hovered {
                self.draw_fluent_reveal_glow(rect, theme::RADIUS_SM, model, 0.12);
            }
            if active {
                let cy = (rect.top + rect.bottom) * 0.5;
                let pill = theme::rect(rect.left + 3.0, cy - 6.0, rect.left + 6.0, cy + 6.0);
                self.fill_round_rect(pill, 1.5, ColorToken::Accent);
            }
            let label = format!("└ {}", model.sidebar_lan_sub_label);
            self.draw_string(
                &label,
                if active { FontRole::CaptionStrong } else { FontRole::Caption },
                TextAlign::Leading,
                theme::rect(rect.left + 12.0, rect.top, rect.right - 8.0, rect.bottom),
                if active { ColorToken::Accent } else { ColorToken::TextSecondary },
                true,
                false,
            );
        }

        self.draw_string(
            crate::ui::i18n::tf("fluent.devices"),
            FontRole::Micro,
            TextAlign::Leading,
            layout.sidebar_devices_label,
            ColorToken::TextSecondary,
            false,
            false,
        );

        // Scrollable unlimited real volumes inside `sidebar_devices_viewport`.
        let vp = layout.sidebar_devices_viewport;
        let row_h = 40.0f32;
        let row_gap = 3.0f32;
        let step_h = row_h + row_gap;
        let visible_cap = if !theme::is_empty(vp) {
            ((theme::height(vp) + row_gap) / step_h).floor().max(1.0) as usize
        } else {
            2
        };
        let total_devs = model.devices.len();
        let max_scroll = total_devs.saturating_sub(visible_cap);
        let scroll = model.sidebar_devices_scroll.min(max_scroll);
        let needs_sb = total_devs > visible_cap && !theme::is_empty(layout.sidebar_devices_scrollbar);
        let row_r = if needs_sb { vp.right - 7.0 } else { vp.right };

        for vis_i in 0..visible_cap {
            let dev_idx = scroll + vis_i;
            let Some(device) = model.devices.get(dev_idx) else {
                break;
            };
            let rt = vp.top + (vis_i as f32) * step_h;
            let rb = rt + row_h;
            if rb > vp.bottom + 1.0 {
                break;
            }
            let rect = theme::rect(vp.left, rt, row_r, rb);
            let hit = UiHit::SidebarDeviceIdx(dev_idx);
            let legacy_hit = if dev_idx == 0 {
                UiHit::SidebarDevicePc
            } else if dev_idx == 1 {
                UiHit::SidebarDeviceT7
            } else {
                hit
            };
            let hovered = model.hovered == hit || model.hovered == legacy_hit;
            if device.selected || hovered {
                self.fill_round_rect(
                    rect,
                    theme::RADIUS_SM,
                    if device.selected {
                        ColorToken::SurfaceHover
                    } else {
                        ColorToken::Surface
                    },
                );
                self.draw_fluent_reveal_glow(rect, theme::RADIUS_SM, model, 0.12);
            }
            let drv_icon_rc = theme::rect(rect.left + 10.0, rect.top + 8.0, rect.left + 24.0, rect.top + 22.0);
            self.draw_fluent_drive_icon(
                drv_icon_rc,
                if device.selected {
                    ColorToken::Accent
                } else {
                    ColorToken::TextSecondary
                },
            );
            self.draw_string(
                &device.title,
                FontRole::BodyStrong,
                TextAlign::Leading,
                theme::rect(rect.left + 30.0, rect.top + 3.0, rect.right - 8.0, rect.top + 22.0),
                ColorToken::TextPrimary,
                true,
                true,
            );
            let sub_text = if device.capacity_text.is_empty() {
                &device.subtitle
            } else {
                &device.capacity_text
            };
            self.draw_string(
                sub_text,
                FontRole::Micro,
                TextAlign::Leading,
                theme::rect(rect.left + 30.0, rect.top + 21.0, rect.right - 8.0, rect.bottom - 7.0),
                ColorToken::TextSecondary,
                true,
                true,
            );
            if device.has_capacity {
                let bar_rc = theme::rect(rect.left + 14.0, rect.bottom - 5.0, rect.right - 10.0, rect.bottom - 2.0);
                // 3-tier drive health color ramp: <80% Accent, 80..92% Warning amber, >=92% Danger red
                let bar_fill = if device.used01 >= 0.92 {
                    ColorToken::Danger
                } else if device.used01 >= 0.80 {
                    ColorToken::Warning
                } else {
                    ColorToken::Accent
                };
                self.draw_progress_bar(bar_rc, device.used01, bar_fill);
            }
            if self.is_focused(hit, model) || self.is_focused(legacy_hit, model) {
                self.draw_focus_ring(theme::inset(rect, 2.0), theme::RADIUS_SM);
            }
        }
        if needs_sb {
            let sb = layout.sidebar_devices_scrollbar;
            let track_h = theme::height(sb).max(1.0);
            let thumb_h = (track_h * (visible_cap as f32 / total_devs as f32)).clamp(16.0, track_h);
            let ratio = if max_scroll > 0 { scroll as f32 / max_scroll as f32 } else { 0.0 };
            let ty = sb.top + (track_h - thumb_h) * ratio;
            self.fill_round_rect(theme::rect(sb.left, ty, sb.right, ty + thumb_h), 2.0, ColorToken::BorderControl);
        }

        if !theme::is_empty(layout.sidebar_mounts_label) {
            self.draw_string(
                crate::ui::i18n::tf("mount.section"),
                FontRole::Micro,
                TextAlign::Leading,
                layout.sidebar_mounts_label,
                ColorToken::TextSecondary,
                false,
                false,
            );
            for (rect, hit, label) in [
                (
                    layout.sidebar_add_mount,
                    UiHit::SidebarAddMount,
                    crate::ui::i18n::tf("mount.add"),
                ),
                (
                    layout.sidebar_manage_sites,
                    UiHit::SidebarManageSites,
                    crate::ui::i18n::tf("mount.manage"),
                ),
            ] {
                if theme::is_empty(rect) {
                    continue;
                }
                if model.hovered == hit {
                    self.fill_round_rect(rect, theme::RADIUS_SM, ColorToken::SurfaceHover);
                }
                self.draw_string(
                    label,
                    FontRole::Micro,
                    TextAlign::Center,
                    rect,
                    ColorToken::Accent,
                    false,
                    true,
                );
                if self.is_focused(hit, model) {
                    self.draw_focus_ring(rect, theme::RADIUS_SM);
                }
            }
            for (slot, rect) in layout.sidebar_mount_rows.iter().enumerate() {
                if theme::is_empty(*rect) {
                    continue;
                }
                let idx = model.mount_scroll + slot;
                let Some(mount) = model.mounts.get(idx) else {
                    break;
                };
                let hit = UiHit::SidebarMount(idx);
                let action_hit = UiHit::SidebarMountAction(idx);
                let disabled = mount.disabled_reason.is_some();
                let row_hovered = !disabled && (model.hovered == hit || model.hovered == action_hit);
                if mount.selected || row_hovered {
                    self.fill_round_rect(
                        *rect,
                        theme::RADIUS_SM,
                        if mount.selected {
                            ColorToken::SurfaceHover
                        } else {
                            ColorToken::Surface
                        },
                    );
                }
                // Connection status dot (green / amber / gray)
                let dot_token = match mount.status {
                    crate::ui::mounts::MountStatus::Connected => ColorToken::Success,
                    crate::ui::mounts::MountStatus::Connecting => ColorToken::Warning,
                    crate::ui::mounts::MountStatus::Disconnected => ColorToken::TextDisabled,
                };
                if let (Some(target), Some(dot_brush)) = (self.target.as_ref(), self.brush(dot_token)) {
                    let dot_cy = (rect.top + rect.bottom) * 0.5;
                    // SAFETY: target and brush are live for this frame.
                    unsafe {
                        let _ = target.FillEllipse(
                            &windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
                                point: D2D_POINT_2F {
                                    x: rect.left + 12.0,
                                    y: dot_cy,
                                },
                                radiusX: 3.5,
                                radiusY: 3.5,
                            },
                            dot_brush,
                        );
                    }
                }

                let action_rc = layout.sidebar_mount_actions[slot];
                let show_action = row_hovered && !theme::is_empty(action_rc);
                let right_edge = if show_action {
                    action_rc.left - 4.0
                } else {
                    rect.right - 46.0
                };
                self.draw_string(
                    &mount.title,
                    FontRole::BodyStrong,
                    TextAlign::Leading,
                    theme::rect(rect.left + 22.0, rect.top + 2.0, right_edge, rect.top + 20.0),
                    if disabled { ColorToken::TextSecondary } else { ColorToken::TextPrimary },
                    true,
                    true,
                );
                self.draw_string(
                    &mount.subtitle,
                    FontRole::Micro,
                    TextAlign::Leading,
                    theme::rect(rect.left + 22.0, rect.top + 20.0, right_edge, rect.bottom - 2.0),
                    ColorToken::TextSecondary,
                    true,
                    true,
                );
                if show_action {
                    let action_bg = if model.hovered == action_hit {
                        ColorToken::SurfaceHover
                    } else {
                        ColorToken::SurfaceRaised
                    };
                    self.fill_round_rect(action_rc, theme::RADIUS_SM, action_bg);
                    self.stroke_round_rect(action_rc, theme::RADIUS_SM, ColorToken::BorderSubtle, 1.0);
                    let is_disc = mount.status != crate::ui::mounts::MountStatus::Disconnected;
                    self.draw_fluent_mount_action_glyph(
                        action_rc,
                        is_disc,
                        if is_disc { ColorToken::Danger } else { ColorToken::Accent },
                    );
                } else {
                    let badge_rc = theme::rect(rect.right - 44.0, rect.top + 6.0, rect.right - 6.0, rect.bottom - 6.0);
                    self.draw_string(
                        &mount.badge,
                        FontRole::Micro,
                        TextAlign::Trailing,
                        badge_rc,
                        if disabled { ColorToken::TextSecondary } else { ColorToken::Accent },
                        false,
                        false,
                    );
                }
                if self.is_focused(hit, model) {
                    self.draw_focus_ring(*rect, theme::RADIUS_SM);
                }
            }
        }

        if !theme::is_empty(layout.sidebar_settings) {
            let rect = layout.sidebar_settings;
            let active = model.sidebar_tab == 2;
            if active {
                self.fill_round_rect(rect, theme::RADIUS_SM, ColorToken::SurfaceHover);
            } else if model.hovered == UiHit::SidebarSettings {
                self.fill_round_rect(rect, theme::RADIUS_SM, ColorToken::Surface);
            }
            if active {
                let pill = theme::rect(rect.left + 3.0, rect.top + 9.0, rect.left + 6.0, rect.bottom - 9.0);
                self.fill_round_rect(pill, 1.5, ColorToken::Accent);
            }
            let icon_cy = (rect.top + rect.bottom) * 0.5;
            let icon_rc = theme::rect(rect.left + 13.0, icon_cy - 7.0, rect.left + 27.0, icon_cy + 7.0);
            self.draw_fluent_nav_icon(
                icon_rc,
                2,
                if active { ColorToken::Accent } else { ColorToken::TextSecondary },
            );
            self.draw_string(
                crate::ui::i18n::tf("fluent.nav.settings"),
                if active {
                    FontRole::BodyStrong
                } else {
                    FontRole::Body
                },
                TextAlign::Leading,
                theme::rect(rect.left + 36.0, rect.top, rect.right - 8.0, rect.bottom),
                if active {
                    ColorToken::TextPrimary
                } else {
                    ColorToken::TextSecondary
                },
                true,
                false,
            );
            if self.is_focused(UiHit::SidebarSettings, model) {
                self.draw_focus_ring(theme::inset(rect, 2.0), theme::RADIUS_SM);
            }
        }
    }

    /// "What would you like to do?" Home page: four large choice cards + a mount button.
    fn draw_fluent_home(&self, layout: &Layout, model: &UiModel) {
        use crate::ui::i18n::tf;
        self.draw_string_fit(
            tf("home.title"),
            FontRole::PageTitle,
            TextAlign::Leading,
            theme::rect(
                layout.content_title.left,
                layout.content_title.top,
                layout.content_subtitle.right,
                layout.content_title.bottom,
            ),
            ColorToken::TextPrimary,
            FitMode::Shrink,
        );
        self.draw_string(
            tf("home.subtitle"),
            FontRole::Body,
            TextAlign::Leading,
            layout.content_subtitle,
            ColorToken::TextSecondary,
            true,
            false,
        );
        // Customize Theme quick button in Home header
        if !theme::is_empty(layout.home_customize_theme_btn) {
            self.draw_button(
                layout.home_customize_theme_btn,
                tf("home.customize_theme"),
                ButtonKind::Secondary,
                self.state_for(UiHit::HomeCustomizeTheme, true, model),
                self.is_focused(UiHit::HomeCustomizeTheme, model),
                true,
                false,
            );
        }
        // 3 Live KPI Stat Cards
        let stat_items = [
            (tf("home.stats.transfers"), model.home_stats_today.to_string()),
            (tf("home.stats.total_bytes"), model.home_stats_bytes_text.clone()),
            (tf("home.stats.peak_speed"), model.home_stats_peak_text.clone()),
        ];
        for (i, rc) in layout.home_stats_rects.iter().enumerate() {
            if theme::is_empty(*rc) {
                continue;
            }
            self.fill_round_rect(*rc, theme::RADIUS_MD, ColorToken::Surface);
            self.stroke_round_rect(*rc, theme::RADIUS_MD, ColorToken::BorderSubtle, 1.0);
            self.draw_string(
                stat_items[i].0,
                FontRole::Micro,
                TextAlign::Leading,
                theme::rect(rc.left + 12.0, rc.top + 6.0, rc.right - 12.0, rc.top + 22.0),
                ColorToken::TextSecondary,
                true,
                false,
            );
            self.draw_string(
                &stat_items[i].1,
                FontRole::Subtitle,
                TextAlign::Leading,
                theme::rect(rc.left + 12.0, rc.top + 22.0, rc.right - 12.0, rc.bottom - 6.0),
                ColorToken::Accent,
                true,
                false,
            );
        }
        let cards = [
            ("home.card.local_title", "home.card.local_desc", 0usize),
            ("home.card.lan_title", "home.card.lan_desc", 4),
            ("home.card.share_title", "home.card.share_desc", 3),
            ("home.card.receive_title", "home.card.receive_desc", 1),
        ];
        for (index, card) in layout.home_cards.iter().enumerate() {
            if theme::is_empty(*card) {
                continue;
            }
            let hovered = model.hovered == UiHit::HomeCard(index as u8);
            self.fill_round_rect(
                *card,
                theme::RADIUS_LG,
                if hovered {
                    ColorToken::SurfaceHover
                } else {
                    ColorToken::Surface
                },
            );
            self.stroke_round_rect(
                *card,
                theme::RADIUS_LG,
                if hovered {
                    ColorToken::Accent
                } else {
                    ColorToken::BorderSubtle
                },
                1.0,
            );
            let icon_bg = theme::rect(
                card.left + 16.0,
                card.top + 16.0,
                card.left + 44.0,
                card.top + 44.0,
            );
            self.fill_round_rect(icon_bg, 14.0, ColorToken::AccentSubtle);
            self.draw_fluent_nav_icon(
                theme::rect(
                    icon_bg.left + 6.0,
                    icon_bg.top + 6.0,
                    icon_bg.right - 6.0,
                    icon_bg.bottom - 6.0,
                ),
                cards[index].2,
                ColorToken::Accent,
            );
            self.draw_string_fit(
                tf(cards[index].0),
                FontRole::BodyStrong,
                TextAlign::Leading,
                theme::rect(
                    card.left + 54.0,
                    card.top + 14.0,
                    card.right - 14.0,
                    card.top + 38.0,
                ),
                ColorToken::TextPrimary,
                FitMode::Shrink,
            );
            self.draw_string_fit(
                tf(cards[index].1),
                FontRole::Caption,
                TextAlign::Leading,
                theme::rect(
                    card.left + 54.0,
                    card.top + 40.0,
                    card.right - 14.0,
                    card.bottom - 10.0,
                ),
                ColorToken::TextSecondary,
                FitMode::Wrap,
            );
        }
        if !theme::is_empty(layout.home_receive_btn) {
            self.draw_button(
                layout.home_receive_btn,
                tf("home.mount_btn"),
                ButtonKind::Secondary,
                self.state_for(UiHit::HomeReceive, true, model),
                self.is_focused(UiHit::HomeReceive, model),
                true,
                false,
            );
        }
        // Recent Transfers quick list (up to 4 rows) with 1-click Open Folder
        for (i, row_rc) in layout.home_recent_rows.iter().enumerate() {
            if theme::is_empty(*row_rc) {
                break;
            }
            let Some(rec) = model.history_rows.get(i) else {
                break;
            };
            self.fill_round_rect(*row_rc, theme::RADIUS_SM, ColorToken::Surface);
            self.stroke_round_rect(*row_rc, theme::RADIUS_SM, ColorToken::BorderSubtle, 1.0);
            self.draw_string(
                &rec.name,
                FontRole::CaptionStrong,
                TextAlign::Leading,
                theme::rect(row_rc.left + 12.0, row_rc.top + 4.0, row_rc.right - 180.0, row_rc.bottom - 4.0),
                ColorToken::TextPrimary,
                true,
                false,
            );
            self.draw_string(
                &rec.size_text,
                FontRole::Micro,
                TextAlign::Trailing,
                theme::rect(row_rc.right - 176.0, row_rc.top + 4.0, row_rc.right - 100.0, row_rc.bottom - 4.0),
                ColorToken::TextSecondary,
                true,
                false,
            );
            if !theme::is_empty(layout.home_recent_open[i]) {
                self.draw_button(
                    layout.home_recent_open[i],
                    tf("home.open_folder"),
                    ButtonKind::Secondary,
                    self.state_for(UiHit::HomeRecentOpen(i), !rec.target_path.is_empty(), model),
                    false,
                    true,
                    false,
                );
            }
        }
    }

    /// Job Management page: saved jobs, their schedule state, and Run/Edit/Delete actions.
    fn draw_fluent_jobs(&self, layout: &Layout, model: &UiModel) {
        use crate::ui::i18n::tf;
        self.draw_string_fit(
            tf("jobs.title"),
            FontRole::PageTitle,
            TextAlign::Leading,
            theme::rect(
                layout.content_title.left,
                layout.content_title.top,
                layout.content_subtitle.right,
                layout.content_title.bottom,
            ),
            ColorToken::TextPrimary,
            FitMode::Shrink,
        );
        self.draw_string(
            tf("jobs.subtitle"),
            FontRole::Body,
            TextAlign::Leading,
            layout.content_subtitle,
            ColorToken::TextSecondary,
            true,
            false,
        );
        if !theme::is_empty(layout.jobs_list) {
            self.fill_round_rect(layout.jobs_list, theme::RADIUS_LG, ColorToken::Surface);
            self.stroke_round_rect(
                layout.jobs_list,
                theme::RADIUS_LG,
                ColorToken::BorderSubtle,
                1.0,
            );
            if model.jobs.is_empty() {
                self.draw_string_fit(
                    tf("jobs.empty"),
                    FontRole::Body,
                    TextAlign::Center,
                    theme::rect(
                        layout.jobs_list.left + 32.0,
                        layout.jobs_list.top + 40.0,
                        layout.jobs_list.right - 32.0,
                        layout.jobs_list.top + 150.0,
                    ),
                    ColorToken::TextSecondary,
                    FitMode::Wrap,
                );
            } else {
                for (index, job) in model.jobs.iter().take(12).enumerate() {
                    let top =
                        layout.jobs_list.top + 8.0 + index as f32 * layout.jobs_row_height;
                    // Never paint rows over the action buttons in a short window.
                    if top + layout.jobs_row_height - 4.0 > layout.jobs_list.bottom - 6.0 {
                        break;
                    }
                    let row = theme::rect(
                        layout.jobs_list.left + 8.0,
                        top,
                        layout.jobs_list.right - 8.0,
                        top + layout.jobs_row_height - 4.0,
                    );
                    let selected = index == model.jobs_selected;
                    let hovered = model.hovered == UiHit::JobRow(index as u8);
                    if selected || hovered {
                        self.fill_round_rect(
                            row,
                            theme::RADIUS_SM,
                            if selected {
                                ColorToken::AccentSubtle
                            } else {
                                ColorToken::SurfaceHover
                            },
                        );
                    }
                    if selected {
                        self.fill_round_rect(
                            theme::rect(
                                row.left + 2.0,
                                row.top + 8.0,
                                row.left + 5.0,
                                row.bottom - 8.0,
                            ),
                            1.5,
                            ColorToken::Accent,
                        );
                    }
                    self.draw_string_fit(
                        &job.name,
                        FontRole::BodyStrong,
                        TextAlign::Leading,
                        theme::rect(row.left + 14.0, row.top + 5.0, row.right - 160.0, row.top + 24.0),
                        ColorToken::TextPrimary,
                        FitMode::Shrink,
                    );
                    self.draw_string(
                        &job.detail,
                        FontRole::Caption,
                        TextAlign::Leading,
                        theme::rect(row.left + 14.0, row.top + 24.0, row.right - 160.0, row.top + 40.0),
                        ColorToken::TextSecondary,
                        true,
                        false,
                    );
                    self.draw_string(
                        &job.schedule,
                        FontRole::Caption,
                        TextAlign::Trailing,
                        theme::rect(row.right - 156.0, row.top + 5.0, row.right - 12.0, row.top + 24.0),
                        if job.running {
                            ColorToken::Success
                        } else {
                            ColorToken::TextSecondary
                        },
                        true,
                        false,
                    );
                }
            }
        }
        let has_jobs = !model.jobs.is_empty();
        for (rect, hit, key, kind, danger) in [
            (
                layout.jobs_new_btn,
                UiHit::JobsNew,
                "jobs.new",
                ButtonKind::Primary,
                false,
            ),
            (
                layout.jobs_run_btn,
                UiHit::JobsRun,
                "jobs.run",
                ButtonKind::Secondary,
                false,
            ),
            (
                layout.jobs_edit_btn,
                UiHit::JobsEdit,
                "jobs.edit",
                ButtonKind::Secondary,
                false,
            ),
            (
                layout.jobs_delete_btn,
                UiHit::JobsDelete,
                "jobs.delete",
                ButtonKind::Secondary,
                true,
            ),
        ] {
            if !theme::is_empty(rect) {
                let enabled = has_jobs || hit == UiHit::JobsNew || hit == UiHit::JobsEdit;
                self.draw_button(
                    rect,
                    tf(key),
                    kind,
                    self.state_for(hit, enabled, model),
                    self.is_focused(hit, model),
                    enabled,
                    danger,
                );
            }
        }
    }

    fn draw_fluent_transfers(&self, layout: &Layout, model: &UiModel) {
        self.draw_string(
            crate::ui::i18n::tf("fluent.nav.transfers"),
            FontRole::PageTitle,
            TextAlign::Leading,
            layout.content_title,
            ColorToken::TextPrimary,
            false,
            false,
        );
        self.draw_string(
            crate::ui::i18n::tf("fluent.transfers.subtitle"),
            FontRole::Body,
            TextAlign::Leading,
            layout.content_subtitle,
            ColorToken::TextSecondary,
            false,
            false,
        );

        // "+ New transfer": the only way in to the composer.
        if !theme::is_empty(layout.new_transfer_btn) {
            let pressed = model.pressed == UiHit::NewTransfer;
            let hovered = model.hovered == UiHit::NewTransfer;
            let _press_scope = if pressed && !model.reduced_motion {
                let cx = (layout.new_transfer_btn.left + layout.new_transfer_btn.right) * 0.5;
                let cy = (layout.new_transfer_btn.top + layout.new_transfer_btn.bottom) * 0.5;
                let scale = Matrix3x2 {
                    M11: 0.97,
                    M12: 0.0,
                    M21: 0.0,
                    M22: 0.97,
                    M31: cx * 0.03,
                    M32: cy * 0.03,
                };
                self.target.as_ref().map(|t| TransformScope::new(t, scale))
            } else {
                None
            };
            let empty_state = !model.active_visible;
            let (fill_tok, text_tok) = if empty_state {
                let bg = if pressed {
                    ColorToken::SurfaceSunken
                } else if hovered {
                    ColorToken::SurfaceHover
                } else {
                    ColorToken::Surface
                };
                (bg, ColorToken::TextPrimary)
            } else {
                let bg = if pressed {
                    ColorToken::AccentPressed
                } else if hovered {
                    ColorToken::AccentHover
                } else {
                    ColorToken::Accent
                };
                (bg, ColorToken::TextOnAccent)
            };
            self.fill_round_rect(layout.new_transfer_btn, theme::RADIUS_SM, fill_tok);
            if empty_state {
                self.stroke_round_rect(
                    layout.new_transfer_btn,
                    theme::RADIUS_SM,
                    ColorToken::BorderControl,
                    theme::STROKE_CONTROL,
                );
            }
            if hovered {
                self.draw_fluent_reveal_glow(layout.new_transfer_btn, theme::RADIUS_SM, model, 0.22);
            }
            self.draw_string(
                &format!("+ {}", crate::ui::i18n::tf("fluent.new_transfer")),
                FontRole::BodyStrong,
                TextAlign::Center,
                layout.new_transfer_btn,
                text_tok,
                false,
                false,
            );
            if self.is_focused(UiHit::NewTransfer, model) {
                self.draw_focus_ring(layout.new_transfer_btn, theme::RADIUS_SM);
            }
        }

        if !model.active_visible {
            self.draw_fluent_empty(layout, model);
        } else {
            self.draw_fluent_active_card(layout, model);
        }
        self.draw_fluent_queue(layout, model);
    }

    fn draw_fluent_empty(&self, layout: &Layout, model: &UiModel) {
        if theme::is_empty(layout.fluent_empty_zone) {
            return;
        }
        let zone = layout.fluent_empty_zone;
        let drop_hot = model.empty_drop_hover;
        if drop_hot {
            self.fill_glass_accent_round_rect(zone, theme::RADIUS_LG, true);
        } else {
            self.fill_round_rect(zone, theme::RADIUS_LG, ColorToken::Surface);
        }
        self.stroke_round_rect(
            zone,
            theme::RADIUS_LG,
            if drop_hot {
                ColorToken::Accent
            } else {
                ColorToken::BorderSubtle
            },
            if drop_hot { 1.5 } else { theme::STROKE_CONTROL },
        );
        // Inner animated dashed dropzone frame (pulses smoothly on drag-hover)
        if let (Some(target), Some(dashed)) = (self.target.as_ref(), self.dashed_stroke.as_ref()) {
            let inset_rc = theme::inset(zone, 10.0);
            let accent_rgb = self.palette_colors[self.active_palette].colors
                [theme::token_index(ColorToken::Accent)]
            .rgb;
            let border_rgb = self.palette_colors[self.active_palette].colors
                [theme::token_index(ColorToken::BorderControl)]
            .rgb;
            let pulse = if drop_hot && !model.reduced_motion {
                0.55 + 0.35 * (model.seasonal_anim_phase * 4.5).sin().abs()
            } else if drop_hot {
                0.85
            } else {
                0.30
            };
            if let Some(br) = self.overlay_brush(if drop_hot { accent_rgb } else { border_rgb }, pulse) {
                let rr = windows::Win32::Graphics::Direct2D::D2D1_ROUNDED_RECT {
                    rect: inset_rc,
                    radiusX: theme::RADIUS_MD,
                    radiusY: theme::RADIUS_MD,
                };
                unsafe {
                    target.DrawRoundedRectangle(&rr, &br, if drop_hot { 1.8 } else { 1.1 }, Some(dashed));
                }
            }
        }
        let center_y = (zone.top + zone.bottom) * 0.5;
        // Optional Nano Banana seasonal centerpiece illustration above empty-state title
        // Interactive: click -> strike squish + shockwave -> morph into rolling ActionOrb -> rebound & pop back!
        let art_theme = model.seasonal_theme.or(model.title_accessory_theme);
        if model.seasonal_decorations_enabled {
            if let (Some(target), Some(th)) = (self.target.as_ref(), art_theme) {
                let base_rc = if !theme::is_empty(layout.fluent_empty_centerpiece) {
                    layout.fluent_empty_centerpiece
                } else {
                    let avail_top = (center_y - 54.0) - (zone.top + 18.0);
                    if avail_top >= 64.0 {
                        let sz = avail_top.min(118.0);
                        let cx = (zone.left + zone.right) * 0.5;
                        let top = center_y - 52.0 - sz;
                        theme::rect(cx - sz * 0.5, top, cx + sz * 0.5, top + sz)
                    } else {
                        theme::EMPTY_RECT
                    }
                };
                if !theme::is_empty(base_rc) {
                    let pose = model.centerpiece_pose;
                    let sz = theme::width(base_rc);
                    let bob = if model.reduced_motion || pose.active {
                        0.0
                    } else {
                        (model.seasonal_anim_phase * 1.4).sin() * 3.0
                    };
                    let hover_boost = if !pose.active
                        && model.hovered == UiHit::EmptySeasonalCenterpiece
                        && !model.reduced_motion
                    {
                        1.05
                    } else {
                        1.0
                    };
                    let piv_x = (base_rc.left + base_rc.right) * 0.5 + pose.offset_x;
                    let piv_y = (base_rc.top + base_rc.bottom) * 0.5 + bob + pose.offset_y;

                    // Soft elliptical ground shadow tracking horizontal roll position
                    let shadow_w = sz * 0.34 * (1.0 - (pose.offset_y.abs() / 60.0).min(0.28));
                    let shadow_y = base_rc.bottom + 2.0;
                    if let Some(sh_br) = self.overlay_brush(0x000000, if pose.active { 0.24 } else { 0.16 }) {
                        let ell = D2D1_ELLIPSE {
                            point: D2D_POINT_2F { x: piv_x, y: shadow_y },
                            radiusX: shadow_w,
                            radiusY: 5.5,
                        };
                        unsafe {
                            target.FillEllipse(&ell, &sh_br);
                        }
                    }

                    // Strike shockwave spark ring on click impact
                    if let Some(rp) = pose.impact_ring_progress {
                        let ring_r = sz * (0.34 + rp * 0.58);
                        let ring_alpha = (1.0 - rp).powi(2) * 0.72;
                        let accent_rgb = self.palette_colors[self.active_palette].colors
                            [theme::token_index(ColorToken::Accent)]
                        .rgb;
                        if let Some(rbr) = self.overlay_brush(accent_rgb, ring_alpha) {
                            let ell = D2D1_ELLIPSE {
                                point: D2D_POINT_2F { x: piv_x, y: piv_y },
                                radiusX: ring_r,
                                radiusY: ring_r,
                            };
                            unsafe {
                                target.DrawEllipse(&ell, &rbr, 2.2 * (1.0 - rp * 0.6), None);
                            }
                        }
                    }

                    let mut cache = self.seasonal_cache.borrow_mut();
                    let mascot_bmp = if pose.mascot_alpha > 0.01 {
                        cache
                            .get_or_decode(
                                target,
                                th,
                                crate::ui::seasonal_decor::SeasonalDecorSlot::Centerpiece,
                            )
                            .cloned()
                    } else {
                        None
                    };
                    let orb_bmp = if pose.orb_alpha > 0.01 {
                        cache
                            .get_or_decode(
                                target,
                                th,
                                crate::ui::seasonal_decor::SeasonalDecorSlot::ActionOrb,
                            )
                            .cloned()
                    } else {
                        None
                    };
                    drop(cache);

                    let base_opacity = if drop_hot { 1.0 } else { 0.94 };
                    let sx = pose.scale_x * hover_boost;
                    let sy = pose.scale_y * hover_boost;
                    let rad = pose.rotation_deg.to_radians();
                    let (sin_r, cos_r) = rad.sin_cos();
                    let m11 = sx * cos_r;
                    let m12 = sx * sin_r;
                    let m21 = -sy * sin_r;
                    let m22 = sy * cos_r;
                    let half = sz * 0.5;
                    let local_dst = theme::rect(-half, -half, half, half);

                    let xform = Matrix3x2 {
                        M11: m11,
                        M12: m12,
                        M21: m21,
                        M22: m22,
                        M31: piv_x,
                        M32: piv_y,
                    };
                    let _xf = TransformScope::new(target, xform);
                    unsafe {
                        if let Some(bmp) = mascot_bmp.as_ref() {
                            target.DrawBitmap(
                                bmp,
                                Some(&local_dst),
                                base_opacity * pose.mascot_alpha,
                                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                                None,
                            );
                        }
                        if let Some(bmp) = orb_bmp.as_ref() {
                            target.DrawBitmap(
                                bmp,
                                Some(&local_dst),
                                base_opacity * pose.orb_alpha,
                                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                                None,
                            );
                        }
                    }
                }
            }
        }
        self.draw_string(
            crate::ui::i18n::tf("fluent.empty.title"),
            FontRole::Subtitle,
            TextAlign::Center,
            theme::rect(zone.left + 24.0, center_y - 48.0, zone.right - 24.0, center_y - 18.0),
            ColorToken::TextPrimary,
            false,
            false,
        );
        self.draw_string(
            crate::ui::i18n::tf("fluent.empty.body"),
            FontRole::Body,
            TextAlign::Center,
            theme::rect(zone.left + 24.0, center_y - 16.0, zone.right - 24.0, center_y + 12.0),
            ColorToken::TextSecondary,
            false,
            false,
        );
        for (rect, hit, label) in [
            (
                layout.fluent_empty_add_files,
                UiHit::EmptyAddFiles,
                crate::ui::i18n::tf("fluent.empty.add_files"),
            ),
            (
                layout.fluent_empty_add_folder,
                UiHit::EmptyAddFolder,
                crate::ui::i18n::tf("fluent.empty.add_folder"),
            ),
            (
                layout.fluent_empty_add_remote,
                UiHit::EmptyAddRemote,
                crate::ui::i18n::tf("fluent.empty.add_remote"),
            ),
            (
                layout.fluent_empty_share_code,
                UiHit::EmptyShareCode,
                crate::ui::i18n::tf("fluent.enter_share_code"),
            ),
        ] {
            if !theme::is_empty(rect) {
                self.draw_button(
                    rect,
                    label,
                    ButtonKind::Secondary,
                    self.state_for(hit, true, model),
                    self.is_focused(hit, model),
                    true,
                    false,
                );
            }
        }
        // Quick Recent / Pinned Destination chips
        for (i, chip_path) in model.recent_dest_chips.iter().take(3).enumerate() {
            let chip_rc = layout.empty_recent_chips[i];
            if theme::is_empty(chip_rc) {
                continue;
            }
            let hit = UiHit::EmptyRecentDest(i);
            let hovered = model.hovered == hit;
            self.fill_round_rect(
                chip_rc,
                13.0,
                if hovered { ColorToken::AccentSubtle } else { ColorToken::SurfaceSunken },
            );
            self.stroke_round_rect(
                chip_rc,
                13.0,
                if hovered { ColorToken::Accent } else { ColorToken::BorderSubtle },
                1.0,
            );
            let label = format!("📁 {}", middle_truncate_preserving_ext(chip_path, 22));
            self.draw_string(
                &label,
                FontRole::Micro,
                TextAlign::Center,
                theme::inset(chip_rc, 4.0),
                if hovered { ColorToken::Accent } else { ColorToken::TextSecondary },
                true,
                false,
            );
        }
        // One-click Clipboard Quick-Paste pill when Windows clipboard holds copied files
        if model.empty_clipboard_count > 0 && !theme::is_empty(layout.fluent_empty_paste_clipboard) {
            let pill = layout.fluent_empty_paste_clipboard;
            let hovered = model.hovered == UiHit::EmptyPasteClipboard;
            self.fill_round_rect(
                pill,
                15.0,
                if hovered { ColorToken::Accent } else { ColorToken::AccentSubtle },
            );
            self.stroke_round_rect(pill, 15.0, ColorToken::Accent, 1.1);
            let count_s = model.empty_clipboard_count.to_string();
            let text = crate::ui::i18n::fill_template(
                crate::ui::i18n::t("empty.paste_clipboard"),
                &[&count_s],
            );
            self.draw_string(
                &text,
                FontRole::Caption,
                TextAlign::Center,
                theme::inset(pill, 6.0),
                if hovered { ColorToken::TextOnAccent } else { ColorToken::Accent },
                true,
                false,
            );
        }
    }

    fn draw_fluent_active_card(&self, layout: &Layout, model: &UiModel) {
        if theme::is_empty(layout.active_card) {
            return;
        }
        let is_failed = model.active_status.is_failed() || model.failed;
        self.fill_round_rect(layout.active_card, theme::RADIUS_LG, ColorToken::Surface);
        self.draw_fluent_reveal_glow(layout.active_card, theme::RADIUS_LG, model, 0.10);
        self.stroke_round_rect(
            layout.active_card,
            theme::RADIUS_LG,
            if is_failed {
                ColorToken::Danger
            } else {
                ColorToken::BorderSubtle
            },
            if is_failed { 1.5 } else { theme::STROKE_CONTROL },
        );
        // Live transfer GPU breathing Accent halo rim (Direct2D sine wave synced to transfer_anim_phase)
        if model.running && !model.paused && !is_failed && !model.reduced_motion {
            if let Some(target) = self.target.as_ref() {
                let pulse = 0.5 + 0.5 * (model.transfer_anim_phase * std::f32::consts::TAU).sin();
                let alpha = 0.18 + 0.34 * pulse;
                let accent_rgb = self.palette_colors[self.active_palette].colors
                    [theme::token_index(ColorToken::Accent)]
                .rgb;
                if let Some(glow_brush) = self.overlay_brush(accent_rgb, alpha) {
                    let rr = windows::Win32::Graphics::Direct2D::D2D1_ROUNDED_RECT {
                        rect: layout.active_card,
                        radiusX: theme::RADIUS_LG,
                        radiusY: theme::RADIUS_LG,
                    };
                    unsafe {
                        target.DrawRoundedRectangle(&rr, &glow_brush, 1.8, None);
                    }
                }
            }
        }
        if is_failed {
            self.fill_round_rect(
                theme::rect(
                    layout.active_card.left + 1.0,
                    layout.active_card.top + 10.0,
                    layout.active_card.left + 5.0,
                    layout.active_card.bottom - 10.0,
                ),
                2.0,
                ColorToken::Danger,
            );
        }

        if !self.draw_shell_icon_if_enabled(
            layout.active_card_icon,
            &model.active_name,
            if model.active_source_path.is_empty() {
                None
            } else {
                Some(model.active_source_path.as_str())
            },
            model.active_is_dir,
            true,
            model.use_windows_file_icons,
        ) {
            if model.active_is_dir {
                self.draw_fluent_folder_icon(layout.active_card_icon);
            } else {
                self.draw_fluent_file_icon(layout.active_card_icon, &model.active_name);
            }
        }
        let retry_visible = !model.running && is_failed && model.active_failed_count > 0 && !theme::is_empty(layout.active_card_retry_failed);
        let mut title_rc = layout.active_card_title;
        let mut subtitle_rc = layout.active_card_subtitle;
        if retry_visible {
            let safe_r = (layout.active_card_retry_failed.left - 12.0).max(title_rc.left + 80.0);
            title_rc.right = title_rc.right.min(safe_r);
            subtitle_rc.right = subtitle_rc.right.min(safe_r);
        }
        let max_chars = ((theme::width(title_rc) / 8.5).floor() as usize).max(12);
        let display_active_name = middle_truncate_preserving_ext(&model.active_name, max_chars);
        self.draw_string(
            &display_active_name,
            FontRole::Subtitle,
            TextAlign::Leading,
            title_rc,
            ColorToken::TextPrimary,
            true,
            false,
        );
        self.draw_string(
            &model.active_items_text,
            FontRole::Caption,
            TextAlign::Leading,
            subtitle_rc,
            if is_failed {
                ColorToken::Danger
            } else {
                ColorToken::TextSecondary
            },
            true,
            false,
        );

        // Start / Pause / Resume. When idle with queued items, acts as primary Start Transfer button.
        if !theme::is_empty(layout.active_card_pause) {
            let can_start_idle = !model.running && !is_failed && model.item_count > 0;
            let live = model.running || can_start_idle;
            let hovered = live && model.hovered == UiHit::ActivePause;
            if can_start_idle {
                let (btn_label, btn_kind) = if model.is_delete {
                    let s = crate::ui::i18n::t("ui.delete");
                    (if s.is_empty() { "Delete" } else { s }, ButtonKind::Danger)
                } else if model.is_verify {
                    let s = crate::ui::i18n::t("ui.verify_action");
                    (if s.is_empty() { "Verify" } else { s }, ButtonKind::Primary)
                } else if model.is_sync {
                    let s = crate::ui::i18n::t("ui.sync_action");
                    (if s.is_empty() { "Sync" } else { s }, ButtonKind::Primary)
                } else if model.is_move_mode {
                    (crate::ui::i18n::tf("fluent.composer.start_move"), ButtonKind::Primary)
                } else {
                    (crate::ui::i18n::t("ui.start"), ButtonKind::Primary)
                };
                self.draw_button(
                    layout.active_card_pause,
                    btn_label,
                    btn_kind,
                    self.state_for(UiHit::ActivePause, true, model),
                    self.is_focused(UiHit::ActivePause, model),
                    true,
                    false,
                );
            } else {
                self.fill_round_rect(
                    layout.active_card_pause,
                    theme::RADIUS_SM,
                    if hovered {
                        ColorToken::SurfaceHover
                    } else {
                        ColorToken::Surface
                    },
                );
                self.stroke_round_rect(
                    layout.active_card_pause,
                    theme::RADIUS_SM,
                    if live {
                        ColorToken::BorderControl
                    } else {
                        ColorToken::BorderSubtle
                    },
                    theme::STROKE_CONTROL,
                );
                self.draw_string(
                    if model.paused {
                        crate::ui::i18n::t("ui.resume")
                    } else {
                        crate::ui::i18n::t("ui.pause")
                    },
                    FontRole::Body,
                    TextAlign::Center,
                    layout.active_card_pause,
                    if live {
                        ColorToken::TextPrimary
                    } else {
                        ColorToken::TextDisabled
                    },
                    false,
                    false,
                );
                if live && self.is_focused(UiHit::ActivePause, model) {
                    self.draw_focus_ring(layout.active_card_pause, theme::RADIUS_SM);
                }
            }
        }

        // Fold-out speed graph toggle button (`▾` / `▸`).
        if !theme::is_empty(layout.active_card_graph_toggle) {
            let gt = layout.active_card_graph_toggle;
            let hovered = model.hovered == UiHit::ActiveGraphToggle;
            self.fill_round_rect(
                gt,
                theme::RADIUS_SM,
                if hovered {
                    ColorToken::SurfaceHover
                } else {
                    ColorToken::Surface
                },
            );
            self.stroke_round_rect(
                gt,
                theme::RADIUS_SM,
                if model.active_graph_expanded {
                    ColorToken::Accent
                } else {
                    ColorToken::BorderControl
                },
                theme::STROKE_CONTROL,
            );
            self.draw_string(
                if model.active_graph_expanded { "▾" } else { "▸" },
                FontRole::BodyStrong,
                TextAlign::Center,
                gt,
                if model.active_graph_expanded {
                    ColorToken::Accent
                } else {
                    ColorToken::TextPrimary
                },
                false,
                true,
            );
        }

        // Cancel (always active when an active card is visible: cancels while running, clears when idle).
        if !theme::is_empty(layout.active_card_cancel) {
            let live = model.running || model.active_visible;
            let hovered = live && model.hovered == UiHit::ActiveCancel;
            self.fill_round_rect(
                layout.active_card_cancel,
                theme::RADIUS_SM,
                if hovered {
                    ColorToken::SurfaceHover
                } else {
                    ColorToken::Surface
                },
            );
            self.stroke_round_rect(
                layout.active_card_cancel,
                theme::RADIUS_SM,
                if live {
                    ColorToken::BorderControl
                } else {
                    ColorToken::BorderSubtle
                },
                theme::STROKE_CONTROL,
            );
            if let (Some(target), Some(brush)) = (
                self.target.as_ref(),
                self.brush(if live {
                    ColorToken::TextPrimary
                } else {
                    ColorToken::TextDisabled
                }),
            ) {
                let cx = (layout.active_card_cancel.left + layout.active_card_cancel.right) * 0.5;
                let cy = (layout.active_card_cancel.top + layout.active_card_cancel.bottom) * 0.5;
                // SAFETY: the target and brush are alive.
                unsafe {
                    let _ = target.DrawLine(
                        D2D_POINT_2F { x: cx - 4.5, y: cy - 4.5 },
                        D2D_POINT_2F { x: cx + 4.5, y: cy + 4.5 },
                        brush,
                        1.4,
                        self.round_stroke.as_ref(),
                    );
                    let _ = target.DrawLine(
                        D2D_POINT_2F { x: cx + 4.5, y: cy - 4.5 },
                        D2D_POINT_2F { x: cx - 4.5, y: cy + 4.5 },
                        brush,
                        1.4,
                        self.round_stroke.as_ref(),
                    );
                }
            }
            if self.is_focused(UiHit::ActiveCancel, model) {
                self.draw_focus_ring(layout.active_card_cancel, theme::RADIUS_SM);
            }
        }
        if !model.running
            && model.active_failed_count > 0
            && !theme::is_empty(layout.active_card_retry_failed)
        {
            let retry_hovered = model.hovered == UiHit::ActiveRetryFailed;
            self.fill_round_rect(
                layout.active_card_retry_failed,
                theme::RADIUS_SM,
                if retry_hovered {
                    ColorToken::SurfaceHover
                } else {
                    ColorToken::AccentSubtle
                },
            );
            self.stroke_round_rect(
                layout.active_card_retry_failed,
                theme::RADIUS_SM,
                ColorToken::Accent,
                theme::STROKE_CONTROL,
            );
            let retry_label = format!(
                "{} ({})",
                crate::ui::i18n::tf("fluent.action.retry_failed"),
                model.active_failed_count
            );
            self.draw_string(
                &retry_label,
                FontRole::Caption,
                TextAlign::Center,
                layout.active_card_retry_failed,
                ColorToken::Accent,
                true,
                false,
            );
            if self.is_focused(UiHit::ActiveRetryFailed, model) {
                self.draw_focus_ring(layout.active_card_retry_failed, theme::RADIUS_SM);
            }
        }

        let paths = if model.active_dest_path.trim().is_empty() {
            model.active_source_path.clone()
        } else {
            format!("{}  →  {}", model.active_source_path, model.active_dest_path)
        };
        self.draw_string(
            &paths,
            FontRole::Body,
            TextAlign::Leading,
            layout.active_card_paths,
            ColorToken::TextPrimary,
            true,
            false,
        );

        self.draw_string(
            &format!("{}%", model.active_percent.clamp(0, 100)),
            FontRole::Percent,
            TextAlign::Leading,
            layout.active_card_percent,
            ColorToken::TextPrimary,
            false,
            false,
        );
        self.draw_string(
            &model.active_detail_text,
            FontRole::Body,
            TextAlign::Leading,
            layout.active_card_progress_text,
            ColorToken::TextSecondary,
            true,
            false,
        );
        self.draw_string(
            &model.active_eta_text,
            FontRole::Body,
            TextAlign::Trailing,
            layout.active_card_eta,
            ColorToken::TextSecondary,
            true,
            false,
        );

        self.draw_progress_bar(
            layout.active_card_progress_bar,
            model.progress01,
            if model.failed {
                ColorToken::Danger
            } else if model.paused {
                ColorToken::Warning
            } else {
                ColorToken::Accent
            },
        );
        // Smooth amber tint when paused (cached GPU solid brush, zero allocation).
        if model.paused && model.progress01 > 0.01 {
            if let (Some(target), Some(amber)) = (
                self.target.as_ref(),
                self.gpu_cache.borrow().pause_amber_brush.as_ref(),
            ) {
                let track = layout.active_card_progress_bar;
                let fill_w = theme::width(track) * theme::clamp01(model.progress01);
                let fill_rc = theme::rect(track.left, track.top, track.left + fill_w, track.bottom);
                let radius = theme::RADIUS_SM.min(theme::height(track) * 0.5);
                let rr = D2D1_ROUNDED_RECT {
                    rect: fill_rc,
                    radiusX: radius,
                    radiusY: radius,
                };
                unsafe {
                    amber.SetOpacity(0.85);
                    target.FillRoundedRectangle(&rr, amber);
                }
            }
        }
        if model.running && !model.paused && !model.reduced_motion {
            self.draw_progress_shimmer(
                layout.active_card_progress_bar,
                model.progress01,
                model.transfer_anim_phase,
            );
        }
        // Subtle green glow flash on transfer completion (zero allocation).
        if !model.running && !model.failed && model.completion_flash_t > 0.01 {
            if let (Some(target), Some(green)) = (
                self.target.as_ref(),
                self.gpu_cache.borrow().complete_green_brush.as_ref(),
            ) {
                let track = layout.active_card_progress_bar;
                let radius = theme::RADIUS_SM.min(theme::height(track) * 0.5);
                let glow_rc = theme::inset(track, -2.0);
                let rr = D2D1_ROUNDED_RECT {
                    rect: glow_rc,
                    radiusX: radius + 2.0,
                    radiusY: radius + 2.0,
                };
                unsafe {
                    green.SetOpacity((model.completion_flash_t * 0.55).clamp(0.0, 0.55));
                    target.FillRoundedRectangle(&rr, green);
                }
            }
        }
        if !theme::is_empty(layout.active_card_fly_stage) {
            let is_completed = !model.running && !model.failed && model.progress01 >= 0.999;
            if model.running {
                self.draw_fluent_flying_file_animation(
                    layout.active_card_fly_stage,
                    model.transfer_anim_phase,
                    model.paused,
                );
            } else if is_completed {
                self.draw_fluent_completed_folders(layout.active_card_fly_stage);
            }
        }

        let is_failed = model.active_status.is_failed() || model.failed;
        if is_failed
            && !model.active_error_reason.is_empty()
            && !theme::is_empty(layout.active_card_error_banner)
        {
            let banner = layout.active_card_error_banner;
            self.fill_round_rect(banner, theme::RADIUS_SM, ColorToken::SurfaceSunken);
            self.stroke_round_rect(banner, theme::RADIUS_SM, ColorToken::Danger, 1.0);
            let has_hint = !model.active_error_hint.is_empty()
                && !theme::is_empty(layout.active_card_error_toggle);
            let text_right = if has_hint {
                layout.active_card_error_toggle.left - 8.0
            } else {
                banner.right - 10.0
            };
            let line1_bottom = if has_hint && model.active_error_expanded {
                banner.top + 28.0
            } else {
                banner.bottom - 4.0
            };
            self.draw_string(
                &model.active_error_reason,
                FontRole::Caption,
                TextAlign::Leading,
                theme::rect(banner.left + 10.0, banner.top + 4.0, text_right, line1_bottom),
                ColorToken::Danger,
                true,
                false,
            );
            if has_hint {
                let tgl = layout.active_card_error_toggle;
                let hovered = model.hovered == UiHit::ActiveErrorToggle;
                self.fill_round_rect(
                    tgl,
                    theme::RADIUS_SM,
                    if hovered {
                        ColorToken::SurfaceHover
                    } else {
                        ColorToken::Surface
                    },
                );
                self.stroke_round_rect(tgl, theme::RADIUS_SM, ColorToken::BorderSubtle, 1.0);
                let toggle_lbl = if model.active_error_expanded {
                    crate::ui::i18n::tf("fluent.active.hint_collapse")
                } else {
                    crate::ui::i18n::tf("fluent.active.hint_expand")
                };
                self.draw_string(
                    toggle_lbl,
                    FontRole::Micro,
                    TextAlign::Center,
                    tgl,
                    ColorToken::Accent,
                    true,
                    false,
                );
                if self.is_focused(UiHit::ActiveErrorToggle, model) {
                    self.draw_focus_ring(tgl, theme::RADIUS_SM);
                }
                if model.active_error_expanded && banner.bottom > banner.top + 34.0 {
                    self.draw_string(
                        &model.active_error_hint,
                        FontRole::Caption,
                        TextAlign::Leading,
                        theme::rect(
                            banner.left + 10.0,
                            banner.top + 30.0,
                            banner.right - 10.0,
                            banner.bottom - 4.0,
                        ),
                        ColorToken::TextSecondary,
                        true,
                        false,
                    );
                }
            }
        } else if model.active_graph_expanded {
            self.draw_fluent_speed_chart(layout.active_card_chart, &model.speed_samples, model);
        }

        let current_col_label = if model.active_current_label.is_empty() {
            crate::ui::i18n::tf("fluent.stat.current")
        } else {
            model.active_current_label.as_str()
        };
        for (rect, label, value, is_current_col) in [
            (
                layout.active_card_stats_col1,
                if model.active_status.is_terminal() { crate::ui::i18n::t("lan.work.time") } else { crate::ui::i18n::tf("fluent.stat.speed") },
                &model.active_speed_text,
                false,
            ),
            (
                layout.active_card_stats_col2,
                if matches!(model.active_status, crate::core::types::JobStatus::Completed) { crate::ui::i18n::t("ui.item_state.skipped") } else { crate::ui::i18n::tf("fluent.stat.remaining") },
                &model.active_remaining_text,
                false,
            ),
            (
                layout.active_card_stats_col3,
                current_col_label,
                &model.active_file_text,
                true,
            ),
        ] {
            if theme::is_empty(rect) {
                continue;
            }
            let display_val = if value.trim().is_empty() {
                "\u{2014}"
            } else {
                value.as_str()
            };
            self.draw_string(
                label,
                FontRole::Caption,
                TextAlign::Leading,
                theme::rect(rect.left, rect.top, rect.right, rect.top + 18.0),
                ColorToken::TextSecondary,
                false,
                false,
            );
            self.draw_string(
                display_val,
                FontRole::BodyStrong,
                TextAlign::Leading,
                theme::rect(rect.left, rect.top + 18.0, rect.right, rect.bottom),
                if is_failed && is_current_col {
                    ColorToken::Danger
                } else {
                    ColorToken::TextPrimary
                },
                true,
                false,
            );
        }
    }

    fn draw_fluent_queue(&self, layout: &Layout, model: &UiModel) {
        if model.queue_rows.is_empty() || theme::is_empty(layout.queue_header) {
            return;
        }
        let max_slots = layout.queue_rows_visible.max(0) as usize;
        let total = model.queue_rows.len();
        let max_scroll = total.saturating_sub(max_slots);
        let scroll = model.queue_scroll.min(max_scroll);
        let visible = total.saturating_sub(scroll).min(max_slots);

        self.draw_string(
            &format!(
                "{} {}",
                crate::ui::i18n::tf("fluent.queue"),
                total
            ),
            FontRole::Subtitle,
            TextAlign::Leading,
            layout.queue_header,
            ColorToken::TextPrimary,
            false,
            false,
        );
        let hint_txt = if total > max_slots && max_slots > 0 {
            format!(
                "{}–{} / {} · {}",
                scroll + 1,
                scroll + visible,
                total,
                crate::ui::i18n::tf("fluent.queue.hint")
            )
        } else {
            crate::ui::i18n::tf("fluent.queue.hint").to_owned()
        };
        self.draw_string(
            &hint_txt,
            FontRole::Caption,
            TextAlign::Trailing,
            layout.queue_header,
            ColorToken::TextSecondary,
            false,
            false,
        );

        if theme::is_empty(layout.queue_card) {
            return;
        }
        self.fill_round_rect(layout.queue_card, theme::RADIUS_LG, ColorToken::Surface);
        self.stroke_round_rect(
            layout.queue_card,
            theme::RADIUS_LG,
            ColorToken::BorderSubtle,
            theme::STROKE_CONTROL,
        );
        // Clip to the card so a row that does not fit can never bleed into the footer.
        let Some(target) = self.target.as_ref() else {
            return;
        };
        let _clip = AxisClip::new(target, layout.queue_card);

        let row_rects = [layout.queue_row_0, layout.queue_row_1, layout.queue_row_2];
        let cancel_rects = [layout.queue_cancel_0, layout.queue_cancel_1, layout.queue_cancel_2];
        let cancel_hits = [UiHit::QueueCancel0, UiHit::QueueCancel1, UiHit::QueueCancel2];
        if let Some(backend) = self.d2d_backend.as_ref() {
            backend.begin_icon_batch();
        }
        for index in 0..visible {
            let row = &model.queue_rows[scroll + index];
            if index > 0 {
                let divider = theme::rect(
                    row_rects[index].left,
                    row_rects[index].top,
                    row_rects[index].right,
                    row_rects[index].top + 1.0,
                );
                self.fill_rect(divider, ColorToken::BorderSubtle);
            }
            self.draw_fluent_queue_row(
                row_rects[index],
                cancel_rects[index],
                cancel_hits[index],
                layout.queue_promote_btns[index],
                UiHit::QueuePromote(index),
                index > 0 || scroll > 0,
                row,
                model,
            );
        }
        if let Some(backend) = self.d2d_backend.as_ref() {
            backend.flush_icon_batch();
        }

        // Fluent Scrollbar when queue exceeds visible slots
        if total > max_slots && max_slots > 0 && !theme::is_empty(layout.queue_scrollbar) {
            let track = layout.queue_scrollbar;
            self.fill_round_rect(track, 3.0, ColorToken::SurfaceSunken);
            let track_h = theme::height(track).max(12.0);
            let thumb_h = ((max_slots as f32 / total as f32) * track_h).clamp(24.0, track_h);
            let travel = (track_h - thumb_h).max(0.0);
            let frac = if max_scroll > 0 {
                scroll as f32 / max_scroll as f32
            } else {
                0.0
            };
            let thumb_top = track.top + travel * frac;
            self.fill_round_rect(
                theme::rect(track.left, thumb_top, track.right, thumb_top + thumb_h),
                3.0,
                ColorToken::TextTertiary,
            );
        }
    }

    fn draw_fluent_queue_row(
        &self,
        row: D2D_RECT_F,
        cancel_rect: D2D_RECT_F,
        cancel_hit: UiHit,
        promote_rect: D2D_RECT_F,
        promote_hit: UiHit,
        can_promote: bool,
        data: &FluentQueueRow,
        model: &UiModel,
    ) {
        let icon = theme::rect(row.left + 20.0, row.top + 14.0, row.left + 48.0, row.top + 42.0);
        if !self.draw_shell_icon_if_enabled(
            icon,
            &data.name,
            if data.source_path.is_empty() {
                None
            } else {
                Some(data.source_path.as_str())
            },
            data.is_dir,
            true,
            model.use_windows_file_icons,
        ) {
            if data.is_dir {
                self.draw_fluent_folder_icon(icon);
            } else {
                self.draw_fluent_file_icon(icon, &data.name);
            }
        }
        let max_chars = (((theme::width(row) - 358.0) / 7.5).floor() as usize).max(16);
        let display_name = middle_truncate_preserving_ext(&data.name, max_chars);
        self.draw_string(
            &display_name,
            FontRole::BodyStrong,
            TextAlign::Leading,
            theme::rect(row.left + 58.0, row.top + 8.0, row.right - 300.0, row.top + 30.0),
            ColorToken::TextPrimary,
            true,
            false,
        );
        self.draw_string(
            &data.detail,
            FontRole::Caption,
            TextAlign::Leading,
            theme::rect(row.left + 58.0, row.top + 30.0, row.right - 300.0, row.top + 50.0),
            ColorToken::TextSecondary,
            true,
            false,
        );
        let size_right = if data.verified {
            row.right - 230.0
        } else {
            row.right - 170.0
        };
        self.draw_string(
            &data.size_text,
            FontRole::Body,
            TextAlign::Trailing,
            theme::rect(size_right - 110.0, row.top + 16.0, size_right, row.top + 42.0),
            ColorToken::TextPrimary,
            false,
            false,
        );
        if data.verified {
            let badge = theme::rect(row.right - 222.0, row.top + 18.0, row.right - 164.0, row.top + 40.0);
            self.fill_round_rect(badge, theme::RADIUS_SM, ColorToken::AccentSubtle);
            self.stroke_round_rect(badge, theme::RADIUS_SM, ColorToken::Accent, 1.0);
            self.draw_string(
                crate::ui::i18n::tf("fluent.badge.verified"),
                FontRole::Caption,
                TextAlign::Center,
                badge,
                ColorToken::Accent,
                false,
                false,
            );
        }
        self.draw_string(
            &data.status,
            FontRole::Body,
            TextAlign::Trailing,
            theme::rect(row.right - 168.0, row.top + 16.0, row.right - 84.0, row.top + 42.0),
            ColorToken::TextSecondary,
            false,
            false,
        );

        // Promote-to-Next (`↑`) button
        if can_promote && !theme::is_empty(promote_rect) {
            let hov = model.hovered == promote_hit;
            if hov {
                self.fill_round_rect(promote_rect, theme::RADIUS_SM, ColorToken::AccentSubtle);
            }
            if let (Some(target), Some(brush)) = (
                self.target.as_ref(),
                self.brush(if hov { ColorToken::Accent } else { ColorToken::TextSecondary }),
            ) {
                let cx = (promote_rect.left + promote_rect.right) * 0.5;
                let cy = (promote_rect.top + promote_rect.bottom) * 0.5;
                unsafe {
                    target.DrawLine(
                        D2D_POINT_2F { x: cx, y: cy + 4.5 },
                        D2D_POINT_2F { x: cx, y: cy - 4.5 },
                        brush,
                        1.4,
                        self.round_stroke.as_ref(),
                    );
                    target.DrawLine(
                        D2D_POINT_2F { x: cx - 3.5, y: cy - 1.0 },
                        D2D_POINT_2F { x: cx, y: cy - 4.5 },
                        brush,
                        1.4,
                        self.round_stroke.as_ref(),
                    );
                    target.DrawLine(
                        D2D_POINT_2F { x: cx + 3.5, y: cy - 1.0 },
                        D2D_POINT_2F { x: cx, y: cy - 4.5 },
                        brush,
                        1.4,
                        self.round_stroke.as_ref(),
                    );
                }
            }
        }

        if model.hovered == cancel_hit {
            self.fill_round_rect(cancel_rect, theme::RADIUS_SM, ColorToken::SurfaceHover);
        }
        if let (Some(target), Some(brush)) = (self.target.as_ref(), self.brush(ColorToken::TextSecondary))
        {
            let cx = (cancel_rect.left + cancel_rect.right) * 0.5;
            let cy = (cancel_rect.top + cancel_rect.bottom) * 0.5;
            // SAFETY: the target and brush are alive.
            unsafe {
                let _ = target.DrawLine(
                    D2D_POINT_2F { x: cx - 4.0, y: cy - 4.0 },
                    D2D_POINT_2F { x: cx + 4.0, y: cy + 4.0 },
                    brush,
                    1.3,
                    self.round_stroke.as_ref(),
                );
                let _ = target.DrawLine(
                    D2D_POINT_2F { x: cx + 4.0, y: cy - 4.0 },
                    D2D_POINT_2F { x: cx - 4.0, y: cy + 4.0 },
                    brush,
                    1.3,
                    self.round_stroke.as_ref(),
                );
            }
        }
        if self.is_focused(cancel_hit, model) {
            self.draw_focus_ring(cancel_rect, theme::RADIUS_SM);
        }
    }

    fn draw_fluent_browser(&self, layout: &Layout, model: &UiModel) {
        let active_idx = if model.browser_dual_pane && model.browser_panes[1].is_active {
            1
        } else {
            0
        };
        let active_pane = &model.browser_panes[active_idx];
        if !model.browser_dual_pane {
            let header_title = if !active_pane.title.is_empty() {
                &active_pane.title
            } else if !model.browser_title.is_empty() {
                &model.browser_title
            } else {
                crate::ui::i18n::tf("browser.title")
            };
            let header_subtitle = if !active_pane.subtitle.is_empty() {
                &active_pane.subtitle
            } else {
                &model.browser_subtitle
            };

            self.draw_string(
                header_title,
                FontRole::Display,
                TextAlign::Leading,
                layout.content_title,
                ColorToken::TextPrimary,
                false,
                true,
            );
            self.draw_string(
                header_subtitle,
                FontRole::Body,
                TextAlign::Leading,
                layout.content_subtitle,
                ColorToken::TextSecondary,
                false,
                true,
            );
        }

        let pane_path = if !active_pane.path.is_empty() {
            &active_pane.path
        } else {
            &model.browser_path
        };
        let sel_count = active_pane.selected_set.len().max(usize::from(
            active_pane.selected >= 0 && (active_pane.selected as usize) < active_pane.entries.len(),
        ));
        let has_selection = sel_count > 0;
        let disabled = active_pane.disabled_reason.is_some();
        let other_pane = &model.browser_panes[1 - active_idx];
        let other_ready = model.browser_dual_pane
            && other_pane.disabled_reason.is_none()
            && !other_pane.path.trim().is_empty();

        if model.browser_dual_pane {
            let copy_base = if active_idx == 0 {
                crate::ui::i18n::tf("browser.dual.copy_right")
            } else {
                crate::ui::i18n::tf("browser.dual.copy_left")
            };
            let copy_lbl = if sel_count > 0 {
                format!("{} ({})", copy_base, sel_count)
            } else {
                copy_base.to_owned()
            };
            let move_lbl = if active_idx == 0 {
                crate::ui::i18n::tf("browser.dual.move_right")
            } else {
                crate::ui::i18n::tf("browser.dual.move_left")
            };
            let swap_lbl = crate::ui::i18n::tf("browser.dual.swap");
            for (rect, hit, label, enabled, primary) in [
                (
                    layout.browser_dual_copy,
                    UiHit::BrowserDualCopy,
                    copy_lbl.as_str(),
                    !model.running && !disabled && other_ready && (has_selection || !pane_path.is_empty()),
                    true,
                ),
                (
                    layout.browser_dual_move,
                    UiHit::BrowserDualMove,
                    move_lbl,
                    !model.running && !disabled && other_ready && (has_selection || !pane_path.is_empty()),
                    false,
                ),
                (
                    layout.browser_dual_swap,
                    UiHit::BrowserDualSwap,
                    swap_lbl,
                    true,
                    false,
                ),
            ] {
                if theme::is_empty(rect) {
                    continue;
                }
                let bg = if !enabled {
                    ColorToken::SurfaceSunken
                } else if primary {
                    ColorToken::Accent
                } else if model.hovered == hit {
                    ColorToken::SurfaceHover
                } else {
                    ColorToken::Surface
                };
                self.fill_round_rect(rect, theme::RADIUS_SM, bg);
                if !primary {
                    self.stroke_round_rect(rect, theme::RADIUS_SM, ColorToken::BorderSubtle, 1.0);
                }
                let fg = if !enabled {
                    ColorToken::TextSecondary
                } else if primary {
                    ColorToken::TextOnAccent
                } else {
                    ColorToken::TextPrimary
                };
                self.draw_string(label, FontRole::CaptionStrong, TextAlign::Center, rect, fg, false, true);
                if enabled && self.is_focused(hit, model) {
                    self.draw_focus_ring(rect, theme::RADIUS_SM);
                }
            }
        } else {
            for (rect, hit, label, enabled, primary) in [
                (
                    layout.browser_up,
                    UiHit::BrowserUp,
                    crate::ui::i18n::tf("browser.up"),
                    !disabled && model.browser_can_up,
                    false,
                ),
                (
                    layout.browser_refresh,
                    UiHit::BrowserRefresh,
                    crate::ui::i18n::tf("browser.refresh"),
                    !disabled && !active_pane.loading,
                    false,
                ),
                (
                    layout.browser_add_transfer,
                    UiHit::BrowserAddTransfer,
                    crate::ui::i18n::tf("browser.add_transfer"),
                    !disabled && (has_selection || !pane_path.is_empty()),
                    true,
                ),
                (
                    layout.browser_set_dest,
                    UiHit::BrowserSetDest,
                    crate::ui::i18n::tf("browser.set_dest"),
                    !disabled && !pane_path.is_empty(),
                    false,
                ),
            ] {
                if theme::is_empty(rect) {
                    continue;
                }
                let bg = if !enabled {
                    ColorToken::SurfaceSunken
                } else if primary {
                    ColorToken::Accent
                } else if model.hovered == hit {
                    ColorToken::SurfaceHover
                } else {
                    ColorToken::Surface
                };
                self.fill_round_rect(rect, theme::RADIUS_SM, bg);
                if !primary {
                    self.stroke_round_rect(rect, theme::RADIUS_SM, ColorToken::BorderSubtle, 1.0);
                }
                let fg = if !enabled {
                    ColorToken::TextSecondary
                } else if primary {
                    ColorToken::TextOnAccent
                } else {
                    ColorToken::TextPrimary
                };
                self.draw_string(label, FontRole::Body, TextAlign::Center, rect, fg, false, true);
                if enabled && self.is_focused(hit, model) {
                    self.draw_focus_ring(rect, theme::RADIUS_SM);
                }
            }
        }

        // Hidden/system items toggle button (`Ctrl+H`)
        if !theme::is_empty(layout.browser_show_hidden) {
            let h_rc = layout.browser_show_hidden;
            let on = model.show_hidden_files;
            let bg = if on {
                ColorToken::AccentSubtle
            } else if model.hovered == UiHit::BrowserToggleHidden {
                ColorToken::SurfaceHover
            } else {
                ColorToken::Surface
            };
            self.fill_round_rect(h_rc, theme::RADIUS_SM, bg);
            self.stroke_round_rect(
                h_rc,
                theme::RADIUS_SM,
                if on { ColorToken::Accent } else { ColorToken::BorderSubtle },
                1.0,
            );
            self.draw_string(
                crate::ui::i18n::tf("browser.show_hidden"),
                FontRole::CaptionStrong,
                TextAlign::Center,
                h_rc,
                if on { ColorToken::Accent } else { ColorToken::TextSecondary },
                false,
                true,
            );
            if self.is_focused(UiHit::BrowserToggleHidden, model) {
                self.draw_focus_ring(h_rc, theme::RADIUS_SM);
            }
        }

        // Single / Dual Pane toggle button on toolbar right
        if !theme::is_empty(layout.browser_dual_toggle) {
            let toggle_rc = layout.browser_dual_toggle;
            let active = model.browser_dual_pane;
            let bg = if active {
                ColorToken::AccentSubtle
            } else if model.hovered == UiHit::BrowserDualToggle {
                ColorToken::SurfaceHover
            } else {
                ColorToken::Surface
            };
            self.fill_round_rect(toggle_rc, theme::RADIUS_SM, bg);
            self.stroke_round_rect(
                toggle_rc,
                theme::RADIUS_SM,
                if active {
                    ColorToken::Accent
                } else {
                    ColorToken::BorderSubtle
                },
                1.0,
            );
            let fg = if active {
                ColorToken::Accent
            } else {
                ColorToken::TextPrimary
            };
            let label = if active {
                crate::ui::i18n::tf("browser.single_pane")
            } else {
                crate::ui::i18n::tf("browser.dual_pane")
            };
            self.draw_string(label, FontRole::CaptionStrong, TextAlign::Center, toggle_rc, fg, false, true);
            if self.is_focused(UiHit::BrowserDualToggle, model) {
                self.draw_focus_ring(toggle_rc, theme::RADIUS_SM);
            }
        }

        // Persistent compact destination bar in Single-Pane mode
        if !model.browser_dual_pane && !theme::is_empty(layout.browser_dest_bar) {
            let bar = layout.browser_dest_bar;
            self.fill_round_rect(bar, theme::RADIUS_SM, ColorToken::SurfaceSunken);
            self.stroke_round_rect(bar, theme::RADIUS_SM, ColorToken::BorderSubtle, 1.0);
            let dest_lbl = crate::ui::i18n::tf("browser.dest.label");
            let lbl_w = crate::ui::layout::measure_ui_text_width(dest_lbl, 6.0, 64.0).min(120.0);
            let lbl_rc = theme::rect(bar.left + 10.0, bar.top, bar.left + 10.0 + lbl_w, bar.bottom);
            self.draw_string(
                dest_lbl,
                FontRole::CaptionStrong,
                TextAlign::Leading,
                lbl_rc,
                ColorToken::TextSecondary,
                false,
                true,
            );
            let path_r = (layout.browser_dest_change.left - 8.0).max(lbl_rc.right + 20.0);
            let path_rc = theme::rect(lbl_rc.right + 4.0, bar.top, path_r, bar.bottom);
            let has_dest = !model.browser_dest_text.trim().is_empty();
            let dest_display = if has_dest {
                model.browser_dest_text.as_str()
            } else {
                crate::ui::i18n::tf("browser.dest.none")
            };
            self.draw_string(
                dest_display,
                FontRole::Caption,
                TextAlign::Leading,
                path_rc,
                if has_dest {
                    ColorToken::TextPrimary
                } else {
                    ColorToken::TextDisabled
                },
                false,
                true,
            );
            for (rc, hit, label, enabled) in [
                (
                    layout.browser_dest_change,
                    UiHit::BrowserDestChange,
                    crate::ui::i18n::tf("browser.dest.change"),
                    true,
                ),
                (
                    layout.browser_dest_clear,
                    UiHit::BrowserDestClear,
                    crate::ui::i18n::tf("browser.dest.clear"),
                    has_dest,
                ),
            ] {
                if theme::is_empty(rc) {
                    continue;
                }
                let bg = if !enabled {
                    ColorToken::SurfaceSunken
                } else if model.hovered == hit {
                    ColorToken::SurfaceHover
                } else {
                    ColorToken::Surface
                };
                self.fill_round_rect(rc, theme::RADIUS_SM, bg);
                self.stroke_round_rect(rc, theme::RADIUS_SM, ColorToken::BorderSubtle, 1.0);
                self.draw_string(
                    label,
                    FontRole::Micro,
                    TextAlign::Center,
                    rc,
                    if enabled {
                        ColorToken::TextPrimary
                    } else {
                        ColorToken::TextDisabled
                    },
                    false,
                    true,
                );
            }
        }

        if model.browser_dual_pane {
            for pane_idx in 0..2 {
                let pl = &layout.browser_panes[pane_idx];
                if theme::is_empty(pl.bounds) {
                    continue;
                }
                let pm = &model.browser_panes[pane_idx];
                let drag_hover = model.browser_drag_target_pane == Some(pane_idx);
                let frame = theme::rect(
                    pl.bounds.left - 4.0,
                    pl.bounds.top - 4.0,
                    pl.bounds.right + 4.0,
                    pl.bounds.bottom + 4.0,
                );
                let border_tok = if drag_hover || pm.is_active {
                    ColorToken::Accent
                } else {
                    ColorToken::BorderSubtle
                };
                if drag_hover {
                    self.fill_round_rect(frame, theme::RADIUS_MD, ColorToken::AccentSubtle);
                }
                self.stroke_round_rect(
                    frame,
                    theme::RADIUS_MD,
                    border_tok,
                    if drag_hover || pm.is_active { 1.5 } else { 1.0 },
                );
                self.draw_browser_pane(pane_idx, pl, pm, model, true);
                if drag_hover {
                    let banner = theme::rect(
                        pl.bounds.left + 8.0,
                        (pl.bounds.bottom - 34.0).max(pl.bounds.top + 8.0),
                        pl.bounds.right - 8.0,
                        pl.bounds.bottom - 6.0,
                    );
                    self.fill_round_rect(banner, theme::RADIUS_SM, ColorToken::Accent);
                    self.draw_string(
                        crate::ui::i18n::tf("browser.drop_hint"),
                        FontRole::CaptionStrong,
                        TextAlign::Center,
                        banner,
                        ColorToken::TextOnAccent,
                        false,
                        true,
                    );
                }
            }
            if !theme::is_empty(layout.browser_splitter) {
                let sp = layout.browser_splitter;
                let hot = model.browser_splitter_dragging
                    || model.hovered == UiHit::BrowserSplitter;
                let cx = (sp.left + sp.right) * 0.5;
                let cy = (sp.top + sp.bottom) * 0.5;
                let grip = theme::rect(cx - 1.5, cy - 22.0, cx + 1.5, cy + 22.0);
                self.fill_round_rect(
                    grip,
                    1.5,
                    if hot { ColorToken::Accent } else { ColorToken::BorderControl },
                );
            }
        } else {
            self.draw_browser_pane(0, &layout.browser_panes[0], &model.browser_panes[0], model, false);
        }

        // Floating drag badge overlay
        if model.browser_drag_active && !model.browser_drag_label.is_empty() {
            let x = model.browser_drag_pos.x + 14.0;
            let y = model.browser_drag_pos.y + 10.0;
            let pill = theme::rect(x, y, x + 190.0, y + 28.0);
            self.fill_round_rect(pill, theme::RADIUS_MD, ColorToken::Accent);
            self.draw_string(
                &model.browser_drag_label,
                FontRole::CaptionStrong,
                TextAlign::Center,
                pill,
                ColorToken::TextOnAccent,
                false,
                true,
            );
        }
        // Quick File Inspector right-side overlay drawer (toggle with Space key)
        if model.browser_inspector_open && !theme::is_empty(layout.browser_inspector_panel) {
            let panel = layout.browser_inspector_panel;
            self.fill_round_rect(panel, theme::RADIUS_LG, ColorToken::SurfaceRaised);
            self.stroke_round_rect(panel, theme::RADIUS_LG, ColorToken::BorderControl, 1.0);
            self.draw_string(
                crate::ui::i18n::t("browser.inspector.title"),
                FontRole::CaptionStrong,
                TextAlign::Leading,
                theme::rect(panel.left + 12.0, panel.top + 10.0, panel.right - 12.0, panel.top + 28.0),
                ColorToken::Accent,
                true,
                false,
            );
            self.draw_string(
                &model.browser_inspector_title,
                FontRole::BodyStrong,
                TextAlign::Leading,
                theme::rect(panel.left + 12.0, panel.top + 32.0, panel.right - 12.0, panel.top + 54.0),
                ColorToken::TextPrimary,
                true,
                false,
            );
            self.draw_string(
                &model.browser_inspector_meta,
                FontRole::Micro,
                TextAlign::Leading,
                theme::rect(panel.left + 12.0, panel.top + 56.0, panel.right - 12.0, panel.top + 96.0),
                ColorToken::TextSecondary,
                false,
                true,
            );
            // Safe 4KB text preview card
            let prev_rc = theme::rect(
                panel.left + 12.0,
                panel.top + 102.0,
                panel.right - 12.0,
                (panel.bottom - 76.0).max(panel.top + 130.0),
            );
            self.fill_round_rect(prev_rc, theme::RADIUS_SM, ColorToken::SurfaceSunken);
            self.stroke_round_rect(prev_rc, theme::RADIUS_SM, ColorToken::BorderSubtle, 1.0);
            self.draw_string(
                if model.browser_inspector_preview.is_empty() {
                    crate::ui::i18n::t("browser.inspector.no_preview")
                } else {
                    &model.browser_inspector_preview
                },
                FontRole::Micro,
                TextAlign::Leading,
                theme::inset(prev_rc, 8.0),
                ColorToken::TextSecondary,
                false,
                true,
            );
            if !model.browser_inspector_hash.is_empty() {
                self.draw_string(
                    &model.browser_inspector_hash,
                    FontRole::Micro,
                    TextAlign::Leading,
                    theme::rect(panel.left + 12.0, panel.bottom - 68.0, panel.right - 12.0, panel.bottom - 48.0),
                    ColorToken::Accent,
                    true,
                    false,
                );
            }
            self.draw_button(
                layout.browser_inspector_hash_btn,
                crate::ui::i18n::t("browser.inspector.hash"),
                ButtonKind::Secondary,
                self.state_for(UiHit::BrowserInspectorHash, true, model),
                false,
                true,
                false,
            );
            self.draw_button(
                layout.browser_inspector_copy_btn,
                crate::ui::i18n::t("browser.inspector.copy_path"),
                ButtonKind::Primary,
                self.state_for(UiHit::BrowserInspectorCopy, true, model),
                false,
                true,
                false,
            );
        }
    }

    fn draw_browser_pane(
        &self,
        pane_idx: usize,
        pl: &layout::PaneLayout,
        pm: &BrowserPaneModel,
        model: &UiModel,
        dual_pane: bool,
    ) {
        if dual_pane && !theme::is_empty(pl.mini_bar) {
            if !theme::is_empty(pl.role_badge) {
                if pm.is_active {
                    self.fill_round_rect(pl.role_badge, theme::RADIUS_SM, ColorToken::Accent);
                    self.draw_string(
                        crate::ui::i18n::tf("browser.role.source"),
                        FontRole::Micro,
                        TextAlign::Center,
                        pl.role_badge,
                        ColorToken::TextOnAccent,
                        false,
                        true,
                    );
                } else {
                    self.fill_round_rect(
                        pl.role_badge,
                        theme::RADIUS_SM,
                        ColorToken::SurfaceSunken,
                    );
                    self.stroke_round_rect(
                        pl.role_badge,
                        theme::RADIUS_SM,
                        ColorToken::BorderSubtle,
                        1.0,
                    );
                    self.draw_string(
                        crate::ui::i18n::tf("browser.role.dest"),
                        FontRole::Micro,
                        TextAlign::Center,
                        pl.role_badge,
                        ColorToken::TextSecondary,
                        false,
                        true,
                    );
                }
            }
            if !theme::is_empty(pl.drive_picker) {
                let hit = UiHit::BrowserPaneDrivePicker(pane_idx);
                self.fill_round_rect(
                    pl.drive_picker,
                    theme::RADIUS_SM,
                    if model.hovered == hit {
                        ColorToken::SurfaceHover
                    } else {
                        ColorToken::Surface
                    },
                );
                self.stroke_round_rect(
                    pl.drive_picker,
                    theme::RADIUS_SM,
                    if pm.is_active {
                        ColorToken::BorderControl
                    } else {
                        ColorToken::BorderSubtle
                    },
                    1.0,
                );
                let base_lbl = if !pm.drive_label.is_empty() {
                    pm.drive_label.as_str()
                } else if !pm.title.is_empty() {
                    pm.title.as_str()
                } else {
                    crate::ui::i18n::tf("browser.title")
                };
                let picker_text = format!("{} ▾", base_lbl);
                let pad_rc = theme::rect(
                    pl.drive_picker.left + 8.0,
                    pl.drive_picker.top,
                    pl.drive_picker.right - 6.0,
                    pl.drive_picker.bottom,
                );
                self.draw_string(
                    &picker_text,
                    FontRole::CaptionStrong,
                    TextAlign::Leading,
                    pad_rc,
                    if pm.is_active {
                        ColorToken::TextPrimary
                    } else {
                        ColorToken::TextSecondary
                    },
                    false,
                    true,
                );
                if self.is_focused(hit, model) {
                    self.draw_focus_ring(pl.drive_picker, theme::RADIUS_SM);
                }
            }
            let disabled = pm.disabled_reason.is_some();
            for (rc, hit, glyph, enabled) in [
                (
                    pl.btn_up,
                    UiHit::BrowserPaneUp(pane_idx),
                    "↑",
                    !disabled && pm.can_go_up,
                ),
                (
                    pl.btn_refresh,
                    UiHit::BrowserPaneRefresh(pane_idx),
                    "↻",
                    !disabled && !pm.loading,
                ),
            ] {
                if theme::is_empty(rc) {
                    continue;
                }
                self.fill_round_rect(
                    rc,
                    theme::RADIUS_SM,
                    if !enabled {
                        ColorToken::SurfaceSunken
                    } else if model.hovered == hit {
                        ColorToken::SurfaceHover
                    } else {
                        ColorToken::Surface
                    },
                );
                self.stroke_round_rect(rc, theme::RADIUS_SM, ColorToken::BorderSubtle, 1.0);
                self.draw_string(
                    glyph,
                    FontRole::CaptionStrong,
                    TextAlign::Center,
                    rc,
                    if enabled {
                        ColorToken::TextPrimary
                    } else {
                        ColorToken::TextDisabled
                    },
                    false,
                    false,
                );
                if enabled && self.is_focused(hit, model) {
                    self.draw_focus_ring(rc, theme::RADIUS_SM);
                }
            }
        }
        // Clickable breadcrumb bar (or native EDIT border when editing)
        if !theme::is_empty(pl.crumbs) {
            let empty_hovered = model.hovered == UiHit::BrowserCrumbsEmpty(pane_idx);
            let edit_btn_hovered = model.hovered == UiHit::BrowserEditPath(pane_idx);
            self.fill_round_rect(
                pl.crumbs,
                theme::RADIUS_SM,
                if pm.path_editing {
                    ColorToken::Surface
                } else {
                    ColorToken::SurfaceSunken
                },
            );
            if pm.path_editing {
                self.stroke_round_rect(pl.crumbs, theme::RADIUS_SM, ColorToken::Accent, 1.5);
            } else {
                if empty_hovered || edit_btn_hovered {
                    self.stroke_round_rect(pl.crumbs, theme::RADIUS_SM, ColorToken::BorderControl, 1.0);
                }
                let crumbs_inner = if !theme::is_empty(pl.crumbs_edit_btn) {
                    theme::rect(
                        pl.crumbs.left,
                        pl.crumbs.top,
                        (pl.crumbs_edit_btn.left - 4.0).max(pl.crumbs.left + 20.0),
                        pl.crumbs.bottom,
                    )
                } else {
                    pl.crumbs
                };
                let seg_rects = layout::compute_crumb_rects(crumbs_inner, &pm.crumbs);
                if seg_rects.is_empty() {
                    self.draw_string(
                        &pm.path,
                        FontRole::Body,
                        TextAlign::Leading,
                        theme::rect(pl.crumbs.left + 10.0, pl.crumbs.top, pl.crumbs.right - 10.0, pl.crumbs.bottom),
                        ColorToken::TextPrimary,
                        false,
                        true,
                    );
                } else {
                    let mut prev_right: Option<f32> = None;
                    let mut drew_ellipsis = false;
                    for (idx, ((label, _), seg_rc)) in pm.crumbs.iter().zip(seg_rects.iter()).enumerate() {
                        if theme::is_empty(*seg_rc) {
                            if idx > 0 && !drew_ellipsis {
                                if let Some(pr) = prev_right {
                                    let ell_rc = theme::rect(pr + 1.0, pl.crumbs.top, pr + 26.0, pl.crumbs.bottom);
                                    self.draw_string(
                                        "› …",
                                        FontRole::Caption,
                                        TextAlign::Center,
                                        ell_rc,
                                        ColorToken::TextSecondary,
                                        false,
                                        true,
                                    );
                                }
                                drew_ellipsis = true;
                            }
                            continue;
                        }
                        if let Some(pr) = prev_right {
                            let chev_rc = theme::rect(pr, pl.crumbs.top, seg_rc.left, pl.crumbs.bottom);
                            self.draw_string(
                                "›",
                                FontRole::Caption,
                                TextAlign::Center,
                                chev_rc,
                                ColorToken::TextSecondary,
                               false,
                                true,
                            );
                        }
                        let is_last = idx + 1 == pm.crumbs.len();
                        let seg_hovered = model.hovered == UiHit::BrowserCrumb(pane_idx, idx);
                        if seg_hovered {
                            self.fill_round_rect(*seg_rc, theme::RADIUS_SM, ColorToken::SurfaceHover);
                        } else if is_last {
                            self.fill_round_rect(*seg_rc, theme::RADIUS_SM, ColorToken::Surface);
                        }
                        self.draw_string(
                            label,
                            if is_last { FontRole::CaptionStrong } else { FontRole::Caption },
                            TextAlign::Center,
                            *seg_rc,
                            if seg_hovered || is_last {
                                ColorToken::TextPrimary
                            } else {
                                ColorToken::TextSecondary
                            },
                            false,
                            true,
                        );
                        prev_right = Some(seg_rc.right);
                    }
                }
                if !theme::is_empty(pl.crumbs_edit_btn) {
                    if edit_btn_hovered {
                        self.fill_round_rect(pl.crumbs_edit_btn, theme::RADIUS_SM, ColorToken::SurfaceHover);
                    }
                    self.draw_string(
                        "✎",
                        FontRole::Caption,
                        TextAlign::Center,
                        pl.crumbs_edit_btn,
                        if edit_btn_hovered {
                            ColorToken::Accent
                        } else {
                            ColorToken::TextSecondary
                        },
                        false,
                        true,
                    );
                    if self.is_focused(UiHit::BrowserEditPath(pane_idx), model) {
                        self.draw_focus_ring(pl.crumbs_edit_btn, theme::RADIUS_SM);
                    }
                }
            }
        }

        // Optional inline folder filter bar (`Ctrl+F`)
        if pm.filter_open && !theme::is_empty(pl.filter_bar) {
            self.fill_round_rect(pl.filter_bar, theme::RADIUS_SM, ColorToken::SurfaceSunken);
            self.stroke_round_rect(pl.filter_bar, theme::RADIUS_SM, ColorToken::Accent, 1.0);
            let count_rc = theme::rect(
                (pl.filter_clear.left - 84.0).max(pl.filter_bar.left + 80.0),
                pl.filter_bar.top,
                pl.filter_clear.left - 6.0,
                pl.filter_bar.bottom,
            );
            let badge = format!("{}/{}", pm.entries.len(), pm.total_entry_count);
            self.draw_string(
                &badge,
                FontRole::Micro,
                TextAlign::Trailing,
                count_rc,
                ColorToken::TextSecondary,
                true,
                true,
            );
            if !theme::is_empty(pl.filter_clear) {
                if model.hovered == UiHit::BrowserFilterClear(pane_idx) {
                    self.fill_round_rect(pl.filter_clear, theme::RADIUS_SM, ColorToken::SurfaceHover);
                }
                self.draw_string(
                    "×",
                    FontRole::Body,
                    TextAlign::Center,
                    pl.filter_clear,
                    ColorToken::TextSecondary,
                    false,
                    true,
                );
            }
        }

        // Column header (select-all checkbox + sortable columns)
        if !theme::is_empty(pl.header) {
            self.fill_round_rect(pl.header, theme::RADIUS_SM, ColorToken::SurfaceSunken);
            let total = pm.entries.len();
            let sel_count = pm.selected_set.len();
            let all_selected = total > 0 && sel_count >= total;
            let some_selected = sel_count > 0 && sel_count < total;
            let select_all_hovered = model.hovered == UiHit::BrowserPaneSelectAll(pane_idx)
                || (!dual_pane && pane_idx == 0 && model.hovered == UiHit::BrowserSelectAll);
            self.draw_fluent_mini_checkbox(
                pl.col_check,
                all_selected,
                some_selected,
                select_all_hovered,
            );

            for (col_idx, rect, hit, legacy_hit, label, align) in [
                (
                    0u8,
                    pl.col_name,
                    UiHit::BrowserPaneSort(pane_idx, 0),
                    UiHit::BrowserSortName,
                    crate::ui::i18n::tf("browser.col.name"),
                    TextAlign::Leading,
                ),
                (
                    1u8,
                    pl.col_size,
                    UiHit::BrowserPaneSort(pane_idx, 1),
                    UiHit::BrowserSortSize,
                    crate::ui::i18n::tf("browser.col.size"),
                    TextAlign::Trailing,
                ),
                (
                    2u8,
                    pl.col_modified,
                    UiHit::BrowserPaneSort(pane_idx, 2),
                    UiHit::BrowserSortModified,
                    crate::ui::i18n::tf("browser.col.modified"),
                    TextAlign::Trailing,
                ),
            ] {
                if theme::is_empty(rect) {
                    continue;
                }
                if model.hovered == hit || (!dual_pane && pane_idx == 0 && model.hovered == legacy_hit) {
                    self.fill_round_rect(rect, theme::RADIUS_SM, ColorToken::SurfaceHover);
                }
                let is_active = pm.sort_col == col_idx;
                let text_rc = if is_active {
                    theme::rect(rect.left + 4.0, rect.top, (rect.right - 16.0).max(rect.left + 4.0), rect.bottom)
                } else {
                    theme::rect(rect.left + 4.0, rect.top, rect.right - 4.0, rect.bottom)
                };
                self.draw_string(
                    label,
                    if is_active { FontRole::CaptionStrong } else { FontRole::Micro },
                    align,
                    text_rc,
                    if is_active { ColorToken::TextPrimary } else { ColorToken::TextSecondary },
                    false,
                    false,
                );
                if is_active {
                    let arrow_rc = theme::rect(rect.right - 14.0, rect.top, rect.right - 2.0, rect.bottom);
                    self.draw_fluent_sort_arrow(arrow_rc, pm.sort_asc, ColorToken::Accent);
                }
            }
        }

        let body_rect = theme::rect(
            pl.header.left,
            pl.header.bottom + 2.0,
            pl.header.right,
            pl.status.top - 4.0,
        );
        if let Some(reason) = &pm.disabled_reason {
            self.draw_string(
                reason,
                FontRole::Body,
                TextAlign::Center,
                body_rect,
                ColorToken::TextSecondary,
                false,
                false,
            );
        } else if pm.loading {
            // Animated Fluent skeleton shimmer rows while directory listing loads asynchronously
            let dark = self.active_palette == 1;
            let base_rgb = if dark { 0x3A3A44u32 } else { 0xE2E6EEu32 };
            let hi_rgb = if dark { 0x525264u32 } else { 0xF4F6FAu32 };
            let phase = if model.reduced_motion {
                0.5
            } else {
                model.transfer_anim_phase
            };
            let row_h = 30.0f32;
            let max_skel = ((theme::height(body_rect) - 16.0) / row_h).floor().clamp(1.0, 8.0) as usize;
            let w = theme::width(body_rect).max(160.0);
            for i in 0..max_skel {
                let ry = body_rect.top + 8.0 + (i as f32) * row_h;
                let wave = 0.5 + 0.5 * (phase * 4.5 - (i as f32) * 0.55).sin();
                let skel_rgb = theme::mix_rgb(base_rgb, hi_rgb, wave);
                if let (Some(target), Some(br)) = (self.target.as_ref(), self.overlay_brush(skel_rgb, 0.72)) {
                    let icon_rc = windows::Win32::Graphics::Direct2D::D2D1_ROUNDED_RECT {
                        rect: theme::rect(body_rect.left + 12.0, ry + 6.0, body_rect.left + 28.0, ry + 22.0),
                        radiusX: 4.0,
                        radiusY: 4.0,
                    };
                    let name_w = (w * (0.34 + ((i * 19) % 24) as f32 * 0.01)).min(w - 140.0);
                    let name_rc = windows::Win32::Graphics::Direct2D::D2D1_ROUNDED_RECT {
                        rect: theme::rect(body_rect.left + 38.0, ry + 8.0, body_rect.left + 38.0 + name_w, ry + 20.0),
                        radiusX: 4.0,
                        radiusY: 4.0,
                    };
                    let size_rc = windows::Win32::Graphics::Direct2D::D2D1_ROUNDED_RECT {
                        rect: theme::rect(body_rect.right - 88.0, ry + 8.0, body_rect.right - 16.0, ry + 20.0),
                        radiusX: 4.0,
                        radiusY: 4.0,
                    };
                    unsafe {
                        target.FillRoundedRectangle(&icon_rc, &br);
                        target.FillRoundedRectangle(&name_rc, &br);
                        target.FillRoundedRectangle(&size_rc, &br);
                    }
                }
            }
            self.draw_string(
                crate::ui::i18n::tf("browser.loading"),
                FontRole::Caption,
                TextAlign::Center,
                theme::rect(body_rect.left, body_rect.bottom - 26.0, body_rect.right, body_rect.bottom - 4.0),
                ColorToken::TextSecondary,
                false,
                false,
            );
        } else if !pm.error.is_empty() {
            self.draw_string(
                &pm.error,
                FontRole::Body,
                TextAlign::Center,
                body_rect,
                ColorToken::Danger,
                false,
                false,
            );
        } else if pm.entries.is_empty() {
            self.draw_string(
                crate::ui::i18n::tf("browser.empty"),
                FontRole::Body,
                TextAlign::Center,
                body_rect,
                ColorToken::TextSecondary,
                false,
                false,
            );
        } else {
            let pane_active = !dual_pane || pm.is_active;
            if let Some(backend) = self.d2d_backend.as_ref() {
                backend.begin_icon_batch();
            }
            for slot in 0..pl.visible_rows {
                let idx = pm.scroll + slot;
                let Some(entry) = pm.entries.get(idx) else {
                    break;
                };
                let rect = pl.rows[slot];
                let checked = pm.selected_set.contains(&idx);
                let selected = checked || idx as i32 == pm.selected;
                let check_hovered = model.hovered == UiHit::BrowserPaneRowCheck(pane_idx, idx)
                    || (!dual_pane && pane_idx == 0 && model.hovered == UiHit::BrowserRowCheck(idx));
                let hovered = check_hovered
                    || model.hovered == UiHit::BrowserPaneRow(pane_idx, idx)
                    || (!dual_pane && pane_idx == 0 && model.hovered == UiHit::BrowserRow(idx));
                if selected {
                    self.fill_round_rect(
                        rect,
                        theme::RADIUS_SM,
                        if pane_active {
                            ColorToken::AccentSubtle
                        } else {
                            ColorToken::SurfaceSunken
                        },
                    );
                } else if hovered {
                    self.fill_round_rect(rect, theme::RADIUS_SM, ColorToken::SurfaceHover);
                }
                let check_rc = theme::rect(pl.col_check.left, rect.top, pl.col_check.right, rect.bottom);
                self.draw_fluent_mini_checkbox(check_rc, checked, false, check_hovered);
                let row_name_r = pl.col_name.right;
                let icon_h = 16.0_f32.min((rect.bottom - rect.top - 8.0).max(8.0));
                let icon_y = (rect.top + rect.bottom - icon_h) * 0.5;
                let icon_rc = theme::rect(
                    pl.col_name.left + 2.0,
                    icon_y,
                    pl.col_name.left + 20.0,
                    icon_y + icon_h,
                );
                let row_name_l = icon_rc.right + 8.0;
                let local_path = if !entry.path.is_empty() && !crate::core::path_utils::is_remote_url(&entry.path) {
                    Some(entry.path.as_str())
                } else {
                    None
                };
                if !self.draw_shell_icon_if_enabled(
                    icon_rc,
                    &entry.name,
                    local_path,
                    entry.is_dir,
                    false,
                    model.use_windows_file_icons,
                ) {
                    if entry.is_dir {
                        self.draw_fluent_folder_icon(icon_rc);
                    } else {
                        self.draw_fluent_file_icon(icon_rc, &entry.name);
                    }
                }
                let name_rc = theme::rect(row_name_l, rect.top, row_name_r, rect.bottom);
                let size_rc = theme::rect(pl.col_size.left + 4.0, rect.top, pl.col_size.right - 4.0, rect.bottom);
                let name_color = if entry.is_hidden {
                    ColorToken::TextTertiary
                } else if selected && pane_active {
                    ColorToken::Accent
                } else if selected {
                    ColorToken::TextSecondary
                } else {
                    ColorToken::TextPrimary
                };
                let meta_color = if entry.is_hidden {
                    ColorToken::TextTertiary
                } else {
                    ColorToken::TextSecondary
                };
                self.draw_string(
                    &entry.name,
                    FontRole::Body,
                    TextAlign::Leading,
                    name_rc,
                    name_color,
                    false,
                    true,
                );
                let size_str = if entry.is_dir {
                    String::new()
                } else {
                    crate::core::browser::format_bytes(entry.size)
                };
                self.draw_string(
                    &size_str,
                    FontRole::Caption,
                    TextAlign::Trailing,
                    size_rc,
                    meta_color,
                    true,
                    false,
                );
                if !theme::is_empty(pl.col_modified) {
                    let mod_rc = theme::rect(
                        pl.col_modified.left + 4.0,
                        rect.top,
                        pl.col_modified.right - 4.0,
                        rect.bottom,
                    );
                    self.draw_string(
                        &entry.modified,
                        FontRole::Caption,
                        TextAlign::Trailing,
                        mod_rc,
                        meta_color,
                        true,
                        false,
                    );
                }
                if pane_active
                    && (self.is_focused(UiHit::BrowserPaneRow(pane_idx, idx), model)
                        || (!dual_pane && pane_idx == 0 && self.is_focused(UiHit::BrowserRow(idx), model)))
                {
                    self.draw_focus_ring(rect, theme::RADIUS_SM);
                }
            }
            if let Some(backend) = self.d2d_backend.as_ref() {
                backend.flush_icon_batch();
            }

            // Virtual scrollbar thumb when entries exceed visible rows
            let total = pm.entries.len();
            if total > pl.visible_rows && !theme::is_empty(pl.scrollbar) {
                let sb = pl.scrollbar;
                self.fill_round_rect(sb, 3.0, ColorToken::SurfaceSunken);
                let track_h = theme::height(sb).max(12.0);
                let frac = (pl.visible_rows as f32 / total as f32).clamp(0.05, 1.0);
                let thumb_h = (track_h * frac).max(20.0).min(track_h);
                let max_scroll = total.saturating_sub(pl.visible_rows).max(1);
                let scroll_frac = (pm.scroll as f32 / max_scroll as f32).clamp(0.0, 1.0);
                let thumb_top = sb.top + (track_h - thumb_h) * scroll_frac;
                let thumb_rc = theme::rect(sb.left, thumb_top, sb.right, thumb_top + thumb_h);
                self.fill_round_rect(thumb_rc, 3.0, ColorToken::BorderControl);
            }
        }

        if pm.truncated && !theme::is_empty(pl.status) {
            self.draw_string(
                crate::ui::i18n::tf("browser.truncated"),
                FontRole::Micro,
                TextAlign::Leading,
                pl.status,
                ColorToken::TextSecondary,
                false,
                false,
            );
        }
    }

    fn draw_fluent_edit_box(&self, rect: D2D_RECT_F, label: &str) {
        if theme::is_empty(rect) {
            return;
        }
        if !label.is_empty() {
            self.draw_string(
                label,
                FontRole::Caption,
                TextAlign::Leading,
                theme::rect(
                    rect.left,
                    rect.top - 20.0,
                    rect.right.max(rect.left + 210.0),
                    rect.top - 2.0,
                ),
                ColorToken::TextSecondary,
                true,
                false,
            );
        }
        self.fill_solid_round_rect(rect, theme::RADIUS_SM, ColorToken::SurfaceSunken);
        self.stroke_round_rect(
            rect,
            theme::RADIUS_SM,
            ColorToken::BorderControl,
            theme::STROKE_CONTROL,
        );
    }

    /// Renders a Site Manager text field as translucent Liquid Glass at rest (pure D2D text) and
    /// switches to a solid backing + accent border only while its native `EDIT` HWND is focused.
    fn draw_fluent_edit_box_with_value(
        &self,
        rect: D2D_RECT_F,
        label: &str,
        value: &str,
        editing: bool,
    ) {
        if theme::is_empty(rect) {
            return;
        }
        if !label.is_empty() {
            self.draw_string(
                label,
                FontRole::Caption,
                TextAlign::Leading,
                theme::rect(
                    rect.left,
                    rect.top - 20.0,
                    rect.right.max(rect.left + 210.0),
                    rect.top - 2.0,
                ),
                ColorToken::TextSecondary,
                true,
                false,
            );
        }
        if editing {
            self.fill_solid_round_rect(rect, theme::RADIUS_SM, ColorToken::SurfaceSunken);
        } else {
            self.fill_round_rect(rect, theme::RADIUS_SM, ColorToken::SurfaceSunken);
        }
        self.stroke_round_rect(
            rect,
            theme::RADIUS_SM,
            if editing {
                ColorToken::Accent
            } else {
                ColorToken::BorderControl
            },
            if editing { 1.5 } else { theme::STROKE_CONTROL },
        );
        if !editing && !value.is_empty() {
            self.draw_string(
                value,
                FontRole::Body,
                TextAlign::Leading,
                theme::rect(rect.left + 10.0, rect.top, rect.right - 8.0, rect.bottom),
                ColorToken::TextPrimary,
                true,
                false,
            );
        }
    }

    fn draw_fluent_selector_box(
        &self,
        rect: D2D_RECT_F,
        label: &str,
        value: &str,
        hit: UiHit,
        enabled: bool,
        model: &UiModel,
    ) {
        if theme::is_empty(rect) {
            return;
        }
        if !label.is_empty() {
            self.draw_string(
                label,
                FontRole::Caption,
                TextAlign::Leading,
                theme::rect(
                    rect.left,
                    rect.top - 20.0,
                    rect.right.max(rect.left + 210.0),
                    rect.top - 2.0,
                ),
                ColorToken::TextSecondary,
                true,
                false,
            );
        }
        let st = self.state_for(hit, enabled, model);
        let bg = if !enabled {
            ColorToken::SurfaceSunken
        } else if st == UiState::Hover || st == UiState::Pressed {
            ColorToken::SurfaceHover
        } else {
            ColorToken::SurfaceSunken
        };
        let border = if st == UiState::Hover {
            ColorToken::Accent
        } else {
            ColorToken::BorderControl
        };
        self.fill_round_rect(rect, theme::RADIUS_SM, bg);
        self.stroke_round_rect(rect, theme::RADIUS_SM, border, theme::STROKE_CONTROL);
        self.draw_string(
            value,
            FontRole::Body,
            TextAlign::Leading,
            theme::rect(rect.left + 10.0, rect.top, (rect.right - 26.0).max(rect.left + 12.0), rect.bottom),
            if enabled {
                ColorToken::TextPrimary
            } else {
                ColorToken::TextDisabled
            },
            true,
            true,
        );
        self.draw_string(
            "▾",
            FontRole::Body,
            TextAlign::Center,
            theme::rect(rect.right - 24.0, rect.top, rect.right - 4.0, rect.bottom),
            ColorToken::TextSecondary,
            false,
            false,
        );
        if self.is_focused(hit, model) && enabled {
            self.draw_focus_ring(rect, theme::RADIUS_SM);
        }
    }

    fn draw_fluent_remote_sites(&self, layout: &Layout, model: &UiModel) {
        use crate::ui::i18n::{t, tf};
        use crate::ui::remote_protocol_ui::ProtocolFieldVisibility;

        let rs = &model.remote_sites;
        let vis = ProtocolFieldVisibility::for_protocol(&rs.protocol);

        self.draw_string(
            tf("fluent.nav.sites"),
            FontRole::PageTitle,
            TextAlign::Leading,
            layout.content_title,
            ColorToken::TextPrimary,
            false,
            false,
        );
        self.draw_string(
            t("ftp.title"),
            FontRole::Body,
            TextAlign::Leading,
            layout.content_subtitle,
            ColorToken::TextSecondary,
            true,
            true,
        );

        // Left Master Card: Saved Sites
        self.fill_round_rect(layout.sites_list_card, theme::RADIUS_LG, ColorToken::Surface);
        self.stroke_round_rect(
            layout.sites_list_card,
            theme::RADIUS_LG,
            ColorToken::BorderSubtle,
            theme::STROKE_CONTROL,
        );
        self.draw_string(
            t("ftp.saved_sites"),
            FontRole::BodyStrong,
            TextAlign::Leading,
            theme::rect(
                layout.sites_list_card.left + 14.0,
                layout.sites_list_card.top + 10.0,
                layout.sites_list_card.right - 14.0,
                layout.sites_list_card.top + 32.0,
            ),
            ColorToken::TextPrimary,
            true,
            false,
        );

        if rs.rows.is_empty() {
            self.draw_string(
                t("ftp.btn.new"),
                FontRole::Caption,
                TextAlign::Center,
                theme::rect(
                    layout.sites_list_card.left + 12.0,
                    layout.sites_list_card.top + 56.0,
                    layout.sites_list_card.right - 12.0,
                    layout.sites_list_card.top + 96.0,
                ),
                ColorToken::TextSecondary,
                false,
                false,
            );
        } else {
            for (idx, row_rc) in layout.sites_rows.iter().enumerate() {
                if theme::is_empty(*row_rc) {
                    break;
                }
                let Some(item) = rs.rows.get(idx) else {
                    break;
                };
                let hit = UiHit::SiteSelect(idx);
                if item.selected {
                    self.fill_round_rect(*row_rc, theme::RADIUS_SM, ColorToken::SurfaceHover);
                    let pill = theme::rect(
                        row_rc.left + 2.0,
                        row_rc.top + 7.0,
                        row_rc.left + 5.0,
                        row_rc.bottom - 7.0,
                    );
                    self.fill_round_rect(pill, 1.5, ColorToken::Accent);
                } else if model.hovered == hit {
                    self.fill_round_rect(*row_rc, theme::RADIUS_SM, ColorToken::SurfaceRaised);
                }
                self.draw_string(
                    &item.title,
                    if item.selected {
                        FontRole::BodyStrong
                    } else {
                        FontRole::Body
                    },
                    TextAlign::Leading,
                    theme::rect(
                        row_rc.left + 12.0,
                        row_rc.top + 2.0,
                        row_rc.right - 52.0,
                        row_rc.top + 19.0,
                    ),
                    ColorToken::TextPrimary,
                    true,
                    true,
                );
                self.draw_string(
                    &item.subtitle,
                    FontRole::Micro,
                    TextAlign::Leading,
                    theme::rect(
                        row_rc.left + 12.0,
                        row_rc.top + 18.0,
                        row_rc.right - 52.0,
                        row_rc.bottom - 2.0,
                    ),
                    ColorToken::TextSecondary,
                    true,
                    true,
                );
                self.draw_string(
                    &item.protocol_badge,
                    FontRole::Micro,
                    TextAlign::Trailing,
                    theme::rect(
                        row_rc.right - 50.0,
                        row_rc.top + 6.0,
                        row_rc.right - 8.0,
                        row_rc.bottom - 6.0,
                    ),
                    ColorToken::Accent,
                    false,
                    false,
                );
                if self.is_focused(hit, model) {
                    self.draw_focus_ring(*row_rc, theme::RADIUS_SM);
                }
            }
        }

        self.draw_button(
            layout.sites_btn_new,
            t("ftp.btn.new"),
            ButtonKind::Secondary,
            self.state_for(UiHit::SiteNew, true, model),
            self.is_focused(UiHit::SiteNew, model),
            true,
            false,
        );
        let can_del = rs.selected_index >= 0 && (rs.selected_index as usize) < rs.rows.len();
        self.draw_button(
            layout.sites_btn_delete,
            t("ftp.btn.delete"),
            ButtonKind::Secondary,
            self.state_for(UiHit::SiteDelete, can_del, model),
            self.is_focused(UiHit::SiteDelete, model),
            can_del,
            true,
        );

        // Right Detail Card: Tabbed Editor
        self.fill_round_rect(layout.sites_detail_card, theme::RADIUS_LG, ColorToken::Surface);
        self.stroke_round_rect(
            layout.sites_detail_card,
            theme::RADIUS_LG,
            ColorToken::BorderSubtle,
            theme::STROKE_CONTROL,
        );

        let tab_labels = [t("ftp.tab.basic"), t("ftp.tab.advanced"), t("ftp.tab.transfer")];
        for (i, tab_rc) in layout.sites_tabs.iter().enumerate() {
            if theme::is_empty(*tab_rc) {
                continue;
            }
            let hit = UiHit::SiteTab(i as u8);
            let active = rs.active_tab == i as u8;
            let bg = if active {
                ColorToken::AccentSubtle
            } else if model.hovered == hit {
                ColorToken::SurfaceHover
            } else {
                ColorToken::SurfaceSunken
            };
            self.fill_round_rect(*tab_rc, theme::RADIUS_SM, bg);
            self.stroke_round_rect(
                *tab_rc,
                theme::RADIUS_SM,
                if active {
                    ColorToken::Accent
                } else {
                    ColorToken::BorderSubtle
                },
                1.0,
            );
            self.draw_string(
                tab_labels[i],
                if active {
                    FontRole::BodyStrong
                } else {
                    FontRole::Body
                },
                TextAlign::Center,
                *tab_rc,
                if active {
                    ColorToken::Accent
                } else {
                    ColorToken::TextPrimary
                },
                true,
                false,
            );
            if self.is_focused(hit, model) {
                self.draw_focus_ring(*tab_rc, theme::RADIUS_SM);
            }
        }

        if rs.active_tab == 0 {
            self.draw_fluent_edit_box_with_value(
                layout.site_field_name,
                t("ftp.site_name"),
                &rs.field_texts[0],
                rs.focused_field == Some(0),
            );
            self.draw_fluent_selector_box(
                layout.site_proto_btn,
                t("ftp.label.protocol"),
                &rs.protocol_label,
                UiHit::SiteProtoNext,
                true,
                model,
            );
            if vis.show_host_port {
                self.draw_fluent_edit_box_with_value(
                    layout.site_field_host,
                    t("ftp.host"),
                    &rs.field_texts[1],
                    rs.focused_field == Some(1),
                );
                self.draw_fluent_edit_box_with_value(
                    layout.site_field_port,
                    t("ftp.port"),
                    &rs.field_texts[2],
                    rs.focused_field == Some(2),
                );
            }
            if vis.show_credentials {
                self.draw_fluent_edit_box_with_value(
                    layout.site_field_user,
                    t("ftp.user"),
                    &rs.field_texts[3],
                    rs.focused_field == Some(3),
                );
                self.draw_fluent_edit_box_with_value(
                    layout.site_field_pass,
                    t("ftp.password"),
                    &rs.field_texts[4],
                    rs.focused_field == Some(4),
                );
                self.draw_button(
                    layout.site_pass_eye,
                    if rs.show_password { "🔒" } else { "👁" },
                    ButtonKind::Secondary,
                    self.state_for(UiHit::SitePassEye, true, model),
                    self.is_focused(UiHit::SitePassEye, model),
                    true,
                    false,
                );
            }
            if rs.protocol == "unc" && !theme::is_empty(layout.site_smb_card) {
                self.fill_round_rect(
                    layout.site_smb_card,
                    theme::RADIUS_MD,
                    ColorToken::SurfaceSunken,
                );
                self.stroke_round_rect(
                    layout.site_smb_card,
                    theme::RADIUS_MD,
                    ColorToken::BorderSubtle,
                    1.0,
                );
                self.draw_string(
                    t("remote.smb.title"),
                    FontRole::BodyStrong,
                    TextAlign::Leading,
                    theme::rect(
                        layout.site_smb_card.left + 12.0,
                        layout.site_smb_card.top + 6.0,
                        layout.site_smb_rescan.left - 8.0,
                        layout.site_smb_card.top + 28.0,
                    ),
                    ColorToken::TextPrimary,
                    true,
                    true,
                );
                self.draw_button(
                    layout.site_smb_rescan,
                    t("remote.smb.rescan"),
                    ButtonKind::Secondary,
                    self.state_for(UiHit::SiteSmbRescan, !rs.smb_scanning, model),
                    self.is_focused(UiHit::SiteSmbRescan, model),
                    !rs.smb_scanning,
                    false,
                );
                if rs.smb_scanning {
                    self.draw_string(
                        t("remote.smb.scanning"),
                        FontRole::Caption,
                        TextAlign::Leading,
                        theme::rect(
                            layout.site_smb_card.left + 12.0,
                            layout.site_smb_card.top + 38.0,
                            layout.site_smb_card.right - 12.0,
                            layout.site_smb_card.bottom - 8.0,
                        ),
                        ColorToken::TextSecondary,
                        true,
                        true,
                    );
                } else if rs.smb_hosts.is_empty() {
                    self.draw_string(
                        t("menu.tools.discover_smb_empty"),
                        FontRole::Caption,
                        TextAlign::Leading,
                        theme::rect(
                            layout.site_smb_card.left + 12.0,
                            layout.site_smb_card.top + 38.0,
                            layout.site_smb_card.right - 12.0,
                            layout.site_smb_card.bottom - 8.0,
                        ),
                        ColorToken::TextSecondary,
                        true,
                        true,
                    );
                } else {
                    for (idx, row_rc) in layout.site_smb_rows.iter().enumerate() {
                        let Some((name, addr, port)) = rs.smb_hosts.get(idx) else {
                            break;
                        };
                        let hit = UiHit::SiteSmbSelect(idx);
                        if model.hovered == hit {
                            self.fill_round_rect(*row_rc, theme::RADIUS_SM, ColorToken::SurfaceHover);
                        }
                        let label = if *port != 0 && *port != 445 {
                            format!("{}  (\\\\{}:{})", name, addr, port)
                        } else {
                            format!("{}  (\\\\{}\\)", name, addr)
                        };
                        self.draw_string(
                            &label,
                            FontRole::Body,
                            TextAlign::Leading,
                            theme::rect(
                                row_rc.left + 8.0,
                                row_rc.top,
                                row_rc.right - 8.0,
                                row_rc.bottom,
                            ),
                            ColorToken::TextPrimary,
                            true,
                            true,
                        );
                    }
                }
            }
            let path_lbl = if rs.protocol == "nfs" {
                t("ftp.nfs.export_path")
            } else {
                t("ftp.remote_path")
            };
            self.draw_fluent_edit_box_with_value(
                layout.site_field_path,
                path_lbl,
                &rs.field_texts[5],
                rs.focused_field == Some(5),
            );

            if vis.show_passive {
                self.draw_checkbox(
                    layout.site_chk_passive,
                    t("ftp.passive"),
                    rs.passive,
                    true,
                    self.is_focused(UiHit::SitePassiveToggle, model),
                    self.state_for(UiHit::SitePassiveToggle, true, model),
                );
                self.draw_checkbox(
                    layout.site_chk_anon,
                    t("ftp.anonymous"),
                    rs.anonymous,
                    true,
                    self.is_focused(UiHit::SiteAnonToggle, model),
                    self.state_for(UiHit::SiteAnonToggle, true, model),
                );
            }
            if vis.show_untrusted_cert {
                self.draw_checkbox(
                    layout.site_chk_untrusted,
                    t("mount.dialog.untrusted"),
                    rs.accept_untrusted,
                    true,
                    self.is_focused(UiHit::SiteUntrustedToggle, model),
                    self.state_for(UiHit::SiteUntrustedToggle, true, model),
                );
            }
            if rs.protocol == "unc" {
                self.draw_checkbox(
                    layout.site_chk_unc_auth,
                    tf("ftp.unc.custom_auth"),
                    rs.unc_custom_auth,
                    true,
                    self.is_focused(UiHit::SiteUncAuthToggle, model),
                    self.state_for(UiHit::SiteUncAuthToggle, true, model),
                );
                if rs.unc_custom_auth {
                    self.draw_fluent_edit_box_with_value(
                        layout.site_unc_field_user,
                        t("ftp.user"),
                        &rs.field_texts[3],
                        rs.focused_field == Some(3),
                    );
                    self.draw_fluent_edit_box_with_value(
                        layout.site_unc_field_pass,
                        t("ftp.password"),
                        &rs.field_texts[4],
                        rs.focused_field == Some(4),
                    );
                    self.draw_button(
                        layout.site_unc_pass_eye,
                        if rs.show_password { "●" } else { "◎" },
                        ButtonKind::Secondary,
                        self.state_for(UiHit::SitePassEye, true, model),
                        self.is_focused(UiHit::SitePassEye, model),
                        true,
                        false,
                    );
                }
            }
        } else if rs.active_tab == 1 {
            self.draw_fluent_edit_box_with_value(
                layout.site_field_timeout,
                tf("ftp.adv.timeout_label"),
                &rs.field_texts[6],
                rs.focused_field == Some(6),
            );
            self.draw_fluent_selector_box(
                layout.site_btn_ip_ver,
                tf("ftp.adv.ip_ver_label"),
                &rs.ip_version_label,
                UiHit::SiteIpVerNext,
                true,
                model,
            );
            self.draw_checkbox(
                layout.site_chk_keepalive,
                tf("ftp.adv.keepalive_chk"),
                rs.keepalive_enabled,
                true,
                self.is_focused(UiHit::SiteKeepaliveToggle, model),
                self.state_for(UiHit::SiteKeepaliveToggle, true, model),
            );
            self.draw_fluent_edit_box_with_value(
                layout.site_field_keepalive_secs,
                tf("ftp.adv.keepalive_secs"),
                &rs.field_texts[7],
                rs.focused_field == Some(7),
            );

            if vis.show_tls {
                self.draw_fluent_selector_box(
                    layout.site_btn_min_tls,
                    tf("ftp.adv.min_tls"),
                    &rs.min_tls_label,
                    UiHit::SiteMinTlsNext,
                    true,
                    model,
                );
                self.draw_fluent_selector_box(
                    layout.site_btn_max_tls,
                    tf("ftp.adv.max_tls"),
                    &rs.max_tls_label,
                    UiHit::SiteMaxTlsNext,
                    true,
                    model,
                );
                self.draw_checkbox(
                    layout.site_chk_reuse_tls,
                    tf("ftp.adv.reuse_tls"),
                    rs.reuse_tls_session,
                    true,
                    self.is_focused(UiHit::SiteReuseTlsToggle, model),
                    self.state_for(UiHit::SiteReuseTlsToggle, true, model),
                );
            }
            if vis.show_ssh_host_key {
                self.draw_fluent_selector_box(
                    layout.site_btn_host_key,
                    t("ftp.adv.hostkey.label"),
                    &rs.host_key_label,
                    UiHit::SiteHostKeyNext,
                    true,
                    model,
                );
                self.draw_checkbox(
                    layout.site_chk_known_hosts,
                    t("ftp.adv.hostkey.use_user"),
                    rs.use_user_known_hosts,
                    true,
                    self.is_focused(UiHit::SiteKnownHostsToggle, model),
                    self.state_for(UiHit::SiteKnownHostsToggle, true, model),
                );
            }
        } else {
            self.draw_fluent_selector_box(
                layout.site_btn_charset,
                tf("ftp.adv.charset_label"),
                &rs.charset_label,
                UiHit::SiteCharsetNext,
                true,
                model,
            );
            self.draw_checkbox(
                layout.site_chk_cache_dir,
                tf("ftp.adv.cache_dir"),
                rs.cache_directory,
                true,
                self.is_focused(UiHit::SiteCacheDirToggle, model),
                self.state_for(UiHit::SiteCacheDirToggle, true, model),
            );
            self.draw_fluent_selector_box(
                layout.site_btn_xfer_mode,
                tf("ftp.adv.xfer_mode_label"),
                &rs.transfer_mode_label,
                UiHit::SiteXferModeNext,
                true,
                model,
            );
            self.draw_fluent_selector_box(
                layout.site_btn_buffer,
                tf("ftp.adv.buffer_label"),
                &rs.buffer_size_label,
                UiHit::SiteBufferNext,
                true,
                model,
            );
        }

        // Status line left of action buttons + optional 1-click recovery button
        let has_recovery = rs.status_recovery != crate::core::remote::error::RecoveryHint::None;
        let status_right = if has_recovery {
            (layout.site_recover_btn.left - 8.0).max(layout.sites_detail_card.left + 40.0)
        } else {
            (layout.site_btn_save.left - 12.0).max(layout.sites_detail_card.left + 40.0)
        };
        if !rs.status_text.is_empty() {
            self.draw_string(
                &rs.status_text,
                FontRole::Caption,
                TextAlign::Leading,
                theme::rect(
                    layout.sites_detail_card.left + 16.0,
                    layout.site_btn_save.top,
                    status_right,
                    layout.site_btn_save.bottom,
                ),
                if has_recovery {
                    ColorToken::Danger
                } else {
                    ColorToken::TextSecondary
                },
                true,
                true,
            );
        }
        if has_recovery && !theme::is_empty(layout.site_recover_btn) {
            let rec_key = match rs.status_recovery {
                crate::core::remote::error::RecoveryHint::EnableCustomAuth => {
                    "remote.recover.enable_custom_auth"
                }
                crate::core::remote::error::RecoveryHint::EditCredentials => {
                    "remote.recover.edit_creds"
                }
                crate::core::remote::error::RecoveryHint::TrustCert => {
                    "remote.recover.trust_cert"
                }
                _ => "remote.recover.retry",
            };
            self.draw_button(
                layout.site_recover_btn,
                t(rec_key),
                ButtonKind::Primary,
                self.state_for(UiHit::SiteRecoverAction, true, model),
                self.is_focused(UiHit::SiteRecoverAction, model),
                true,
                false,
            );
        }

        // Autocorrect notice pill + 1-click Undo directly beneath `site_field_path`
        if let Some(ref notice) = rs.autocorrect_notice {
            if rs.active_tab == 0 && !rs.path_suggest_open {
                let notice_rc = theme::rect(
                    layout.site_field_path.left,
                    layout.site_field_path.bottom + 2.0,
                    (layout.site_autocorrect_undo_btn.left - 6.0)
                        .max(layout.site_field_path.left + 40.0),
                    layout.site_field_path.bottom + 22.0,
                );
                self.draw_string(
                    notice,
                    FontRole::Caption,
                    TextAlign::Leading,
                    notice_rc,
                    ColorToken::Accent,
                    true,
                    true,
                );
                self.draw_button(
                    layout.site_autocorrect_undo_btn,
                    t("mount.autocorrect.undo"),
                    ButtonKind::Secondary,
                    self.state_for(UiHit::SiteAutocorrectUndo, true, model),
                    false,
                    true,
                    false,
                );
            }
        }

        // Live mount-path suggestions Fluent dropdown (non-blocking, below `site_field_path`)
        if rs.active_tab == 0 && rs.path_suggest_open && !rs.path_suggestions.is_empty() {
            let count = rs.path_suggestions.len().min(7);
            let popup_h = 8.0 + (count as f32) * 28.0;
            let popup_rc = theme::rect(
                layout.site_suggest_popup.left,
                layout.site_suggest_popup.top,
                layout.site_suggest_popup.right,
                layout.site_suggest_popup.top + popup_h,
            );
            self.fill_round_rect(popup_rc, theme::RADIUS_MD, ColorToken::SurfaceRaised);
            self.stroke_round_rect(popup_rc, theme::RADIUS_MD, ColorToken::BorderControl, 1.0);
            for (idx, (path, badge)) in rs.path_suggestions.iter().take(count).enumerate() {
                let row_rc = layout.site_suggest_rows[idx];
                let selected = idx == rs.path_suggest_selected
                    || model.hovered == UiHit::SitePathSuggest(idx);
                if selected {
                    self.fill_round_rect(row_rc, theme::RADIUS_SM, ColorToken::AccentSubtle);
                }
                self.draw_string(
                    path,
                    FontRole::Caption,
                    TextAlign::Leading,
                    theme::rect(row_rc.left + 8.0, row_rc.top, row_rc.right - 84.0, row_rc.bottom),
                    ColorToken::TextPrimary,
                    true,
                    true,
                );
                self.draw_string(
                    badge,
                    FontRole::Caption,
                    TextAlign::Trailing,
                    theme::rect(row_rc.right - 82.0, row_rc.top, row_rc.right - 8.0, row_rc.bottom),
                    ColorToken::Accent,
                    true,
                    true,
                );
            }
        }

        let pro_ok = !vis.requires_pro || rs.pro_active;
        self.draw_button(
            layout.site_btn_save,
            t("ftp.btn.save"),
            ButtonKind::Secondary,
            self.state_for(UiHit::SiteSave, true, model),
            self.is_focused(UiHit::SiteSave, model),
            true,
            false,
        );
        self.draw_button(
            layout.site_btn_test,
            t("ftp.btn.test"),
            ButtonKind::Secondary,
            self.state_for(UiHit::SiteTest, !rs.testing && pro_ok, model),
            self.is_focused(UiHit::SiteTest, model),
            !rs.testing && pro_ok,
            false,
        );
        self.draw_button(
            layout.site_btn_mount,
            t("ftp.btn.mount"),
            ButtonKind::Primary,
            self.state_for(UiHit::SiteMount, pro_ok, model),
            self.is_focused(UiHit::SiteMount, model),
            pro_ok,
            false,
        );
    }

    fn draw_fluent_lan_transfer(&self, layout: &Layout, model: &UiModel) {
        use crate::ui::i18n::{t, tf};

        let lan = &model.lan;

        if model.lan_peer_drop_page_open && lan.p2p_live {
            let peer_name = if !model.sidebar_lan_sub_label.is_empty() {
                model.sidebar_lan_sub_label.as_str()
            } else if !lan.p2p_peer_name.is_empty() {
                lan.p2p_peer_name.as_str()
            } else {
                t("lan.p2p.wan_peer")
            };
            let title_text = t("lan.drop.title").replace("{}", peer_name);
            self.draw_string(
                &title_text,
                FontRole::PageTitle,
                TextAlign::Leading,
                layout.content_title,
                ColorToken::TextPrimary,
                true,
                false,
            );
            self.draw_string(
                if lan.transfer_active && !lan.activity.0.is_empty() { &lan.activity.0 } else { t("lan.drop.subtitle") },
                FontRole::Body,
                TextAlign::Leading,
                layout.content_subtitle,
                ColorToken::TextSecondary,
                true,
                true,
            );

            // Connected peer header banner with Disconnect button
            self.fill_round_rect(layout.lan_status_banner, theme::RADIUS_MD, ColorToken::Surface);
            self.stroke_round_rect(
                layout.lan_status_banner,
                theme::RADIUS_MD,
                ColorToken::Accent,
                1.2,
            );
            let banner_left = layout.lan_status_banner.left + 14.0;
            let banner_right_edge = if lan.share_send_active {
                layout.lan_drop_show_code.left
            } else {
                layout.lan_drop_disconnect.left
            };
            let banner_right = (banner_right_edge - 12.0).max(banner_left + 80.0);
            self.draw_string(
                &title_text,
                FontRole::BodyStrong,
                TextAlign::Leading,
                theme::rect(
                    banner_left,
                    layout.lan_status_banner.top + 6.0,
                    banner_right,
                    layout.lan_status_banner.bottom - 6.0,
                ),
                ColorToken::Accent,
                true,
                false,
            );
            if lan.share_send_active && !theme::is_empty(layout.lan_drop_show_code) {
                self.draw_button(
                    layout.lan_drop_show_code,
                    t("lan.show_share_code"),
                    ButtonKind::Secondary,
                    self.state_for(UiHit::LanShowShareCode, true, model),
                    self.is_focused(UiHit::LanShowShareCode, model),
                    true,
                    false,
                );
            }
            self.draw_button(
                layout.lan_drop_disconnect,
                t("lan.drop.disconnect"),
                ButtonKind::Danger,
                self.state_for(UiHit::LanDropDisconnect, true, model),
                self.is_focused(UiHit::LanDropDisconnect, model),
                true,
                false,
            );

            // Large Drop File Area card (with inline staged file list + Send button)
            let zone = layout.lan_drop_zone;
            if model.empty_drop_hover {
                self.fill_glass_accent_round_rect(zone, theme::RADIUS_LG, true);
            } else {
                self.fill_round_rect(zone, theme::RADIUS_LG, ColorToken::Surface);
            }
            self.stroke_round_rect(
                zone,
                theme::RADIUS_LG,
                if model.empty_drop_hover {
                    ColorToken::Accent
                } else {
                    ColorToken::BorderSubtle
                },
                if model.empty_drop_hover { 2.0 } else { 1.5 },
            );
            let pal = self.lan_palette();
            if !lan.activity.2.is_empty()
                && (lan.transfer_active || matches!(lan.phase, P2pPhase::Completed))
            {
                self.draw_duplex_table(layout.lan_drop_list_area, lan);
            } else if lan.queued_files.is_empty() {
                let center_y = (zone.top + layout.lan_drop_add_files.top) * 0.5;
                self.draw_string(
                    t("lan.drop.hint"),
                    FontRole::Title,
                    TextAlign::Center,
                    theme::rect(zone.left + 24.0, center_y - 26.0, zone.right - 24.0, center_y + 6.0),
                    ColorToken::TextPrimary,
                    true,
                    true,
                );
                self.draw_string(
                    t("lan.drop.subtitle"),
                    FontRole::Body,
                    TextAlign::Center,
                    theme::rect(zone.left + 24.0, center_y + 10.0, zone.right - 24.0, center_y + 38.0),
                    ColorToken::TextSecondary,
                    true,
                    true,
                );
            } else {
                let list_box = layout.lan_drop_list_area;
                self.fill_round_rect(list_box, theme::RADIUS_MD, ColorToken::SurfaceSunken);
                self.stroke_round_rect(list_box, theme::RADIUS_MD, ColorToken::BorderSubtle, 1.0);
                let row_h = 28.0f32;
                let max_rows = ((theme::height(list_box) - 8.0) / row_h).floor().max(1.0) as usize;
                for (idx, (name, size_text, checked)) in
                    lan.queued_files.iter().take(max_rows).enumerate()
                {
                    let ry = list_box.top + 4.0 + idx as f32 * row_h;
                    let row_rc = theme::rect(list_box.left + 6.0, ry, list_box.right - 6.0, ry + row_h - 2.0);
                    let row_hov = model.hovered == UiHit::LanQueuedToggle(idx)
                        || model.hovered == UiHit::LanQueuedRemove(idx);
                    if row_hov {
                        self.fill_round_rect(row_rc, theme::RADIUS_SM, ColorToken::SurfaceHover);
                    }
                    let cb_rc = theme::rect(row_rc.left + 6.0, ry + 5.0, row_rc.left + 22.0, ry + 21.0);
                    if *checked {
                        self.fill_round_rect_color(cb_rc, 4.0, pal.accent);
                        self.draw_string_color(
                            "✓",
                            FontRole::Micro,
                            TextAlign::Center,
                            cb_rc,
                            theme::Color::new(0xFFFFFF, 1.0),
                            false,
                            false,
                        );
                    } else {
                        self.stroke_round_rect(cb_rc, 4.0, ColorToken::BorderControl, 1.2);
                    }
                    let rm_rc = theme::rect(row_rc.right - 24.0, ry, row_rc.right - 2.0, ry + row_h - 2.0);
                    let sz_rc = theme::rect(rm_rc.left - 82.0, ry, rm_rc.left - 4.0, ry + row_h - 2.0);
                    let name_rc = theme::rect(cb_rc.right + 10.0, ry, sz_rc.left - 6.0, ry + row_h - 2.0);
                    self.draw_string(
                        name,
                        FontRole::Body,
                        TextAlign::Leading,
                        name_rc,
                        if *checked { ColorToken::TextPrimary } else { ColorToken::TextSecondary },
                        true,
                        false,
                    );
                    self.draw_string(
                        size_text,
                        FontRole::Caption,
                        TextAlign::Trailing,
                        sz_rc,
                        ColorToken::TextSecondary,
                        true,
                        false,
                    );
                    self.draw_string(
                        "×",
                        FontRole::Body,
                        TextAlign::Center,
                        rm_rc,
                        if model.hovered == UiHit::LanQueuedRemove(idx) {
                            ColorToken::Danger
                        } else {
                            ColorToken::TextSecondary
                        },
                        false,
                        false,
                    );
                }
            }
            let can_drop_send = !lan.queued_files.is_empty()
                && (!lan.transfer_active || lan.duplex_negotiated);
            self.draw_button(
                layout.lan_drop_add_files,
                tf("fluent.empty.add_files"),
                ButtonKind::Secondary,
                self.state_for(UiHit::LanDropAddFiles, true, model),
                self.is_focused(UiHit::LanDropAddFiles, model),
                true,
                false,
            );
            self.draw_button(
                layout.lan_drop_add_folder,
                tf("fluent.empty.add_folder"),
                ButtonKind::Secondary,
                self.state_for(UiHit::LanDropAddFolder, true, model),
                self.is_focused(UiHit::LanDropAddFolder, model),
                true,
                false,
            );
            self.draw_button(
                layout.lan_drop_send,
                t(if lan.wan_session { "lan.send_wan" } else { "lan.send_btn" }),
                ButtonKind::Primary,
                self.state_for(UiHit::LanDropSend, can_drop_send, model),
                self.is_focused(UiHit::LanDropSend, model),
                can_drop_send,
                false,
            );
            return;
        }

        self.draw_string(
            tf("fluent.nav.lan"),
            FontRole::PageTitle,
            TextAlign::Leading,
            layout.content_title,
            ColorToken::TextPrimary,
            false,
            false,
        );
        self.draw_string(
            t("lan.subtitle"),
            FontRole::Body,
            TextAlign::Leading,
            layout.content_subtitle,
            ColorToken::TextSecondary,
            true,
            true,
        );

        // Top Network & Firewall Banner (WCAG AA dark palette `#18181B` + `#3F3F46`)
        let pal = self.lan_palette();
        let colon = if matches!(
            crate::ui::i18n::current_language(),
            crate::ui::i18n::Language::TraditionalChineseTw
                | crate::ui::i18n::Language::TraditionalChineseHk
                | crate::ui::i18n::Language::SimplifiedChinese
                | crate::ui::i18n::Language::Japanese
        ) {
            "："
        } else {
            ": "
        };
        self.fill_round_rect(layout.lan_status_banner, theme::RADIUS_MD, ColorToken::Surface);
        self.stroke_round_rect_color(
            layout.lan_status_banner,
            theme::RADIUS_MD,
            pal.border_subtle,
            theme::STROKE_CONTROL,
            false,
        );
        let ip_summary = format!(
            "{}{}{}  ·  {} {}",
            t("lan.local_info"),
            colon,
            lan.local_ips_text,
            t("lan.port_label"),
            lan.active_port
        );
        let banner_right = layout.lan_btn_refresh_network.left - 12.0;
        self.draw_string_color(
            &ip_summary,
            FontRole::BodyStrong,
            TextAlign::Leading,
            theme::rect(
                layout.lan_status_banner.left + 14.0,
                layout.lan_status_banner.top + 4.0,
                banner_right,
                layout.lan_status_banner.top + 25.0,
            ),
            pal.text_primary,
            true,
            true,
        );
        let fw_text = if !lan.firewall_status_text.is_empty() {
            lan.firewall_status_text.as_str()
        } else if lan.firewall_ok {
            t("lan.fw.ok")
        } else {
            t("lan.fw.blocked")
        };
        self.draw_string(
            fw_text,
            FontRole::Caption,
            TextAlign::Leading,
            theme::rect(
                layout.lan_status_banner.left + 14.0,
                layout.lan_status_banner.top + 25.0,
                banner_right,
                layout.lan_status_banner.bottom - 4.0,
            ),
            if lan.firewall_ok {
                ColorToken::Success
            } else {
                ColorToken::Warning
            },
            true,
            true,
        );
        if !lan.firewall_ok {
            self.draw_lan_button(
                layout.lan_btn_fix_firewall,
                t("lan.fw.fix"),
                LanBtnVariant::Secondary,
                self.state_for(UiHit::LanFixFirewall, true, model),
                self.is_focused(UiHit::LanFixFirewall, model),
                true,
                false,
                &pal,
            );
        }
        self.draw_lan_button(
            layout.lan_btn_refresh_network,
            t("lan.refresh_ip"),
            LanBtnVariant::Secondary,
            self.state_for(UiHit::LanRefreshNetwork, !lan.transfer_active, model),
            self.is_focused(UiHit::LanRefreshNetwork, model),
            !lan.transfer_active,
            false,
            &pal,
        );

        // Incoming Offer Banner / Receiver Status Bar
        if lan.incoming_offer.active {
            self.fill_round_rect(layout.lan_offer_banner, theme::RADIUS_MD, ColorToken::AccentSubtle);
            self.stroke_round_rect(
                layout.lan_offer_banner,
                theme::RADIUS_MD,
                ColorToken::Accent,
                theme::STROKE_CONTROL,
            );
        } else {
            self.fill_round_rect(layout.lan_offer_banner, theme::RADIUS_MD, ColorToken::Surface);
            self.stroke_round_rect_color(
                layout.lan_offer_banner,
                theme::RADIUS_MD,
                pal.border_subtle,
                theme::STROKE_CONTROL,
                false,
            );
        }
        if lan.incoming_offer.active {
            let count_s = lan.incoming_offer.file_count.to_string();
            let offer_title = crate::ui::i18n::fill_template(
                tf("lan.offer.summary"),
                &[
                    tf("lan.offer.title"),
                    &lan.incoming_offer.sender_hostname,
                    &lan.incoming_offer.sender_ip,
                    &count_s,
                    &lan.incoming_offer.total_bytes_text,
                ],
            );
            let pin_line = format!("PIN [ {} ]", lan.incoming_offer.pin);
            let text_r = (layout.lan_btn_offer_accept.left - 12.0)
                .max(layout.lan_offer_banner.left + 80.0);
            self.draw_string(
                &offer_title,
                FontRole::BodyStrong,
                TextAlign::Leading,
                theme::rect(
                    layout.lan_offer_banner.left + 14.0,
                    layout.lan_offer_banner.top + 8.0,
                    text_r,
                    layout.lan_offer_banner.top + 32.0,
                ),
                ColorToken::TextPrimary,
                true,
                true,
            );
            self.draw_string(
                &pin_line,
                FontRole::BodyStrong,
                TextAlign::Leading,
                theme::rect(
                    layout.lan_offer_banner.left + 14.0,
                    layout.lan_offer_banner.top + 32.0,
                    text_r,
                    layout.lan_offer_banner.bottom - 6.0,
                ),
                ColorToken::Accent,
                true,
                true,
            );
            self.draw_lan_button(
                layout.lan_btn_offer_accept,
                tf("lan.offer.accept"),
                LanBtnVariant::Primary,
                self.state_for(UiHit::LanOfferAccept, true, model),
                self.is_focused(UiHit::LanOfferAccept, model),
                true,
                false,
                &pal,
            );
            self.draw_lan_button(
                layout.lan_btn_offer_decline,
                tf("lan.offer.decline"),
                LanBtnVariant::GhostDanger,
                self.state_for(UiHit::LanOfferDecline, true, model),
                self.is_focused(UiHit::LanOfferDecline, model),
                true,
                false,
                &pal,
            );
            self.draw_lan_button(
                layout.lan_btn_offer_trust,
                tf("lan.offer.trust"),
                LanBtnVariant::Secondary,
                self.state_for(UiHit::LanOfferTrust, true, model),
                self.is_focused(UiHit::LanOfferTrust, model),
                true,
                false,
                &pal,
            );
        } else if lan.transfer_active && !lan.activity.0.is_empty() {
            let area = layout.lan_offer_banner;
            let mid = (area.top + area.bottom) * 0.5;
            self.draw_string(&lan.activity.0, FontRole::BodyStrong, TextAlign::Leading,
                theme::rect(area.left + 14., area.top, area.right - 12., mid),
                ColorToken::TextPrimary, true, true);
            self.draw_string(&lan.activity.1, FontRole::Caption, TextAlign::Leading,
                theme::rect(area.left + 14., mid, area.right - 12., area.bottom - 3.),
                ColorToken::TextSecondary, true, true);
            self.fill_round_rect(theme::rect(area.left, area.bottom - 3.,
                area.left + theme::width(area) * lan.transfer_progress01.clamp(0., 1.), area.bottom),
                1.5, ColorToken::Accent);
        } else if lan.direct_available && !lan.direct_badge.is_empty() {
            let area = layout.lan_offer_banner;
            self.draw_string(&lan.direct_badge, FontRole::BodyStrong, TextAlign::Leading,
                theme::rect(area.left + 12., area.top, area.right - 12., area.bottom),
                ColorToken::Accent, true, true);
        } else {
            let effective_mode = lan
                .active_transport_mode
                .as_deref()
                .unwrap_or(lan.transport_mode.as_str());
            let mode_key = match effective_mode {
                "tcp" | "relay" | "wan_tcp" => "lan.mode.tcp",
                "udp" => "lan.mode.udp",
                _ => "lan.mode.duplex",
            };
            let mode_text = format!("{} {}", t("lan.protocol_prefix"), t(mode_key));
            let banner_text_r = (layout.lan_btn_mode_toggle.left - 12.0)
                .max(layout.lan_offer_banner.left + 80.0);
            self.draw_string_color(
                &mode_text,
                FontRole::BodyStrong,
                TextAlign::Leading,
                theme::rect(
                    layout.lan_offer_banner.left + 14.0,
                    layout.lan_offer_banner.top + 8.0,
                    banner_text_r,
                    layout.lan_offer_banner.bottom - 8.0,
                ),
                pal.text_primary,
                true,
                true,
            );
            let cfg_key = match lan.transport_mode.as_str() {
                "tcp" => "lan.mode.tcp",
                "udp" => "lan.mode.udp",
                _ => "lan.mode.duplex",
            };
            let toggle_label = t("lan.mode_btn").replace("{}", t(cfg_key));
            self.draw_lan_button(
                layout.lan_btn_mode_toggle,
                &toggle_label,
                LanBtnVariant::Secondary,
                self.state_for(UiHit::LanToggleMode, !lan.transfer_active, model),
                self.is_focused(UiHit::LanToggleMode, model),
                !lan.transfer_active,
                false,
                &pal,
            );
        }

        // Left Card: Discovered Peers + Live Discovery Pulse + Wrapped Multi-Line Hints + Manual IP
        self.fill_round_rect(layout.lan_peers_card, theme::RADIUS_LG, ColorToken::Surface);
        self.stroke_round_rect_color(
            layout.lan_peers_card,
            theme::RADIUS_LG,
            pal.border_subtle,
            theme::STROKE_CONTROL,
            false,
        );
        self.draw_string_color(
            t("lan.peers.title"),
            FontRole::BodyStrong,
            TextAlign::Leading,
            theme::rect(
                layout.lan_peers_card.left + 14.0,
                layout.lan_peers_card.top + 12.0,
                (layout.lan_btn_refresh_peers.left - 6.0).max(layout.lan_peers_card.left + 80.0),
                layout.lan_peers_card.top + 34.0,
            ),
            pal.text_primary,
            true,
            false,
        );
        // Compact Refresh button next to the live scanning pulse dot
        if !theme::is_empty(layout.lan_btn_refresh_peers) {
            if lan.refresh_phase <= 0.001 && !lan.refresh_feedback.is_empty() {
                let fb_r = (layout.lan_btn_refresh_peers.left - 6.0).max(layout.lan_peers_card.left + 112.0);
                let fb_l = (fb_r - 126.0).max(layout.lan_peers_card.left + 98.0);
                if fb_r - fb_l > 44.0 {
                    self.draw_string_fit(
                        &lan.refresh_feedback,
                        FontRole::Micro,
                        TextAlign::Trailing,
                        theme::rect(fb_l, layout.lan_peers_card.top + 14.0, fb_r, layout.lan_peers_card.top + 32.0),
                        ColorToken::TextSecondary,
                        FitMode::Shrink,
                    );
                }
            }
            self.draw_lan_button(
                layout.lan_btn_refresh_peers,
                "",
                LanBtnVariant::Secondary,
                self.state_for(UiHit::LanRefreshPeers, !lan.transfer_active, model),
                self.is_focused(UiHit::LanRefreshPeers, model),
                !lan.transfer_active,
                false,
                &pal,
            );
            let phase = if model.reduced_motion { 0.0 } else { lan.refresh_phase };
            let token = if lan.transfer_active { ColorToken::TextSecondary } else { ColorToken::TextPrimary };
            self.draw_refresh_arrow(layout.lan_btn_refresh_peers, phase, token);
        }
        self.draw_lan_button(
            layout.lan_btn_google_account,
            t(if lan.google_signed_in {
                "lan.btn.google_account_signed_in"
            } else {
                "lan.btn.google_account"
            }),
            if lan.google_signed_in {
                LanBtnVariant::Primary
            } else {
                LanBtnVariant::Secondary
            },
            self.state_for(UiHit::LanGoogleAccount, true, model),
            self.is_focused(UiHit::LanGoogleAccount, model),
            true,
            true,
            &pal,
        );
        self.draw_lan_button(
            layout.lan_btn_quick_share_qr,
            t("lan.btn.quick_share_qr"),
            LanBtnVariant::Secondary,
            self.state_for(UiHit::LanQuickShareQr, true, model),
            self.is_focused(UiHit::LanQuickShareQr, model),
            true,
            true,
            &pal,
        );
        self.draw_lan_button(
            layout.lan_btn_mobile_share,
            t(if lan.mobile_share_active {
                "lan.mobile_share.on"
            } else {
                "lan.mobile_share.off"
            }),
            if lan.mobile_share_active {
                LanBtnVariant::Primary
            } else {
                LanBtnVariant::Secondary
            },
            self.state_for(UiHit::LanMobileShare, true, model),
            self.is_focused(UiHit::LanMobileShare, model),
            true,
            true,
            &pal,
        );
        self.draw_lan_button(
            layout.lan_btn_quick_save,
            t(if lan.mobile_quick_save {
                "lan.quick_save.on"
            } else {
                "lan.quick_save.off"
            }),
            if lan.mobile_quick_save {
                LanBtnVariant::Primary
            } else {
                LanBtnVariant::Secondary
            },
            self.state_for(UiHit::LanQuickSave, true, model),
            self.is_focused(UiHit::LanQuickSave, model),
            true,
            true,
            &pal,
        );
        if lan.official_quick_share_running && lan.mobile_share_active {
            let co_rc = theme::rect(
                layout.lan_peers_card.left + 10.0,
                layout.lan_btn_google_account.top - 30.0,
                layout.lan_peers_card.right - 10.0,
                layout.lan_btn_google_account.top - 4.0,
            );
            let is_dark = self.active_palette == 1;
            self.fill_round_rect_color(
                co_rc,
                theme::RADIUS_SM,
                theme::Color::new(0xF59E0B, if is_dark { 0.16 } else { 0.14 }),
            );
            self.draw_string_fit(
                t("lan.official_qs_coexist"),
                FontRole::Micro,
                TextAlign::Leading,
                theme::rect(co_rc.left + 6.0, co_rc.top + 1.0, co_rc.right - 6.0, co_rc.bottom - 1.0),
                ColorToken::TextPrimary,
                FitMode::Shrink,
            );
        }
        if !lan.direct_session {
            self.draw_lan_button(layout.lan_btn_hotspot, t("direct.hotspot"), LanBtnVariant::Secondary,
                self.state_for(UiHit::LanHotspot, lan.direct_available, model),
                self.is_focused(UiHit::LanHotspot, model), lan.direct_available, false, &pal);
        }
        self.draw_lan_button(layout.lan_btn_direct, &lan.direct_label, LanBtnVariant::Secondary,
            self.state_for(UiHit::LanDirect, lan.direct_available, model),
            self.is_focused(UiHit::LanDirect, model), lan.direct_available, false, &pal);
        if !lan.direct_available {
            let button = layout.lan_btn_google_account;
            self.draw_string_fit(&lan.direct_badge, FontRole::Caption, TextAlign::Leading,
                theme::rect(button.left, button.top - 40.0, layout.lan_peers_card.right - 10.0, button.top - 2.0),
                ColorToken::TextSecondary, FitMode::Wrap);
        }
        // Subtle live scanning pulse indicator in the header corner.
        self.draw_lan_discovery_pulse(
            layout.lan_peers_card.right - 20.0,
            layout.lan_peers_card.top + 23.0,
            model.transfer_anim_phase,
            pal.pulse_color,
            model.reduced_motion,
        );
        if lan.peers.is_empty() {
            let hint_l = layout.lan_peers_card.left + 14.0;
            let hint_r = layout.lan_peers_card.right - 14.0;
            let hint_limit_y = (layout.lan_btn_google_account.top - 4.0)
                .max(layout.lan_peers_card.top + 110.0);
            // Live breathing pulse beside the listening status text.
            let listen_top = layout.lan_peers_card.top + 44.0;
            self.draw_lan_discovery_pulse(
                hint_l + 6.0,
                listen_top + 10.0,
                model.transfer_anim_phase,
                pal.accent,
                model.reduced_motion,
            );
            let listen_h = ((hint_limit_y - listen_top) * 0.52).clamp(38.0, 74.0);
            self.draw_string_wrapped_color(
                t("lan.peers.empty"),
                FontRole::Caption,
                TextAlign::Leading,
                theme::rect(hint_l + 18.0, listen_top, hint_r, listen_top + listen_h),
                pal.text_secondary,
                1.5,
                false,
            );
            // WAN discovery guidance — natural multi-line wrap (1.5x line height, zero ellipsis).
            let wan_top = listen_top + listen_h + 6.0;
            if hint_limit_y > wan_top + 20.0 {
                self.draw_string_wrapped_color(
                    t("lan.peers.wan_hint"),
                    FontRole::Caption,
                    TextAlign::Leading,
                    theme::rect(hint_l, wan_top, hint_r, hint_limit_y),
                    pal.text_muted,
                    1.5,
                    false,
                );
            }
        } else {
            for (idx, row_rc) in layout.lan_peer_rows.iter().enumerate() {
                if theme::is_empty(*row_rc) {
                    break;
                }
                let Some(peer) = lan.peers.get(idx) else {
                    break;
                };
                let hit = UiHit::LanSelectPeer(idx);
                if peer.selected {
                    self.fill_round_rect_color(*row_rc, theme::RADIUS_SM, pal.secondary_hover);
                    let pill = theme::rect(
                        row_rc.left + 2.0,
                        row_rc.top + 7.0,
                        row_rc.left + 5.0,
                        row_rc.bottom - 7.0,
                    );
                    self.fill_round_rect_color(pill, 1.5, pal.accent);
                } else if model.hovered == hit {
                    self.fill_round_rect_color(*row_rc, theme::RADIUS_SM, pal.secondary_bg);
                }
                let check_rc = theme::rect(
                    row_rc.left + 6.0,
                    (row_rc.top + row_rc.bottom) * 0.5 - 6.0,
                    row_rc.left + 18.0,
                    (row_rc.top + row_rc.bottom) * 0.5 + 6.0,
                );
                if peer.checked {
                    self.fill_round_rect_color(check_rc, 3.0, pal.primary_bg);
                } else {
                    self.stroke_round_rect_color(check_rc, 3.0, pal.border, 1.2, false);
                }
                let badge_w = if peer.protocol_badge.is_empty() {
                    0.0
                } else {
                    (peer.protocol_badge.chars().count() as f32 * 5.8 + 14.0).clamp(52.0, 86.0)
                };
                let name_r = if badge_w > 0.0 {
                    (row_rc.right - 10.0 - badge_w - 6.0).max(row_rc.left + 64.0)
                } else {
                    row_rc.right - 10.0
                };
                self.draw_string_color(
                    &peer.hostname,
                    FontRole::BodyStrong,
                    TextAlign::Leading,
                    theme::rect(
                        row_rc.left + 26.0,
                        row_rc.top + 2.0,
                        name_r,
                        row_rc.top + 19.0,
                    ),
                    pal.text_primary,
                    true,
                    true,
                );
                if badge_w > 0.0 {
                    let badge_rc = theme::rect(
                        row_rc.right - 8.0 - badge_w,
                        row_rc.top + 4.0,
                        row_rc.right - 8.0,
                        row_rc.top + 19.0,
                    );
                    let (pill_bg, pill_fg) = match peer.protocol_kind {
                        1 => (
                            theme::Color::new(0x10B981, if self.active_palette == 1 { 0.22 } else { 0.16 }),
                            theme::Color::new(if self.active_palette == 1 { 0x6EE7B7 } else { 0x047857 }, 1.0),
                        ),
                        2 => (
                            theme::Color::new(0x0EA5E9, if self.active_palette == 1 { 0.22 } else { 0.16 }),
                            theme::Color::new(if self.active_palette == 1 { 0x7DD3FC } else { 0x0369A1 }, 1.0),
                        ),
                        3 => (
                            theme::Color::new(0x4285F4, if self.active_palette == 1 { 0.24 } else { 0.16 }),
                            theme::Color::new(if self.active_palette == 1 { 0x93C5FD } else { 0x1D4ED8 }, 1.0),
                        ),
                        _ => (
                            theme::Color::new(pal.accent.rgb, if self.active_palette == 1 { 0.18 } else { 0.12 }),
                            pal.accent,
                        ),
                    };
                    self.fill_round_rect_color(badge_rc, 7.0, pill_bg);
                    self.draw_string_color(
                        &peer.protocol_badge,
                        FontRole::Micro,
                        TextAlign::Center,
                        badge_rc,
                        pill_fg,
                        true,
                        true,
                    );
                }
                let sub = if peer.trusted {
                    let port_s = peer.port.to_string();
                    crate::ui::i18n::fill_template(
                        tf("lan.peer.trusted_tag"),
                        &[&peer.ip, &port_s],
                    )
                } else {
                    format!("{}:{}", peer.ip, peer.port)
                };
                self.draw_string_color(
                    &sub,
                    FontRole::Micro,
                    TextAlign::Leading,
                    theme::rect(
                        row_rc.left + 26.0,
                        row_rc.top + 18.0,
                        row_rc.right - 10.0,
                        row_rc.bottom - 2.0,
                    ),
                    pal.text_secondary,
                    true,
                    true,
                );
                if self.is_focused(hit, model) {
                    self.draw_focus_ring(*row_rc, theme::RADIUS_SM);
                }
            }
        }
        // Right Card: Segmented Tabs ("Send Files" | "Receive by Share Code")
        self.fill_round_rect(layout.lan_send_card, theme::RADIUS_LG, ColorToken::Surface);
        self.stroke_round_rect_color(
            layout.lan_send_card,
            theme::RADIUS_LG,
            pal.border_subtle,
            theme::STROKE_CONTROL,
            false,
        );
        // Segmented tab track
        self.fill_round_rect_color(layout.lan_tab_strip, theme::RADIUS_MD, pal.tab_strip_bg);
        self.stroke_round_rect_color(
            layout.lan_tab_strip,
            theme::RADIUS_MD,
            pal.border_subtle,
            1.0,
            false,
        );
        let send_tab_active = lan.active_right_tab == LanRightTab::Send;
        for (tab_rc, tab_hit, tab_label, is_active) in [
            (layout.lan_tab_send, UiHit::LanTabSend, t("lan.tab.send"), send_tab_active),
            (
                layout.lan_tab_receive,
                UiHit::LanTabReceive,
                t("lan.tab.receive"),
                !send_tab_active,
            ),
        ] {
            let tab_hov = model.hovered == tab_hit;
            if is_active {
                self.fill_round_rect_color(tab_rc, theme::RADIUS_SM, pal.tab_active_bg);
                self.stroke_round_rect_color(
                    tab_rc,
                    theme::RADIUS_SM,
                    pal.tab_active_border,
                    1.0,
                    false,
                );
            } else if tab_hov {
                self.fill_round_rect_color(tab_rc, theme::RADIUS_SM, pal.secondary_bg);
            }
            self.draw_string_color(
                tab_label,
                if is_active {
                    FontRole::BodyStrong
                } else {
                    FontRole::Body
                },
                TextAlign::Center,
                tab_rc,
                if is_active {
                    pal.text_primary
                } else {
                    pal.text_secondary
                },
                false,
                false,
            );
            if self.is_focused(tab_hit, model) {
                self.draw_focus_ring(tab_rc, theme::RADIUS_SM);
            }
        }

        if send_tab_active {
            // 1. Top Toolbar: Left (`+ Add Files`, `+ Add Folder`), Right (`Clear` Ghost)
            self.draw_lan_button(
                layout.lan_btn_add_files,
                tf("fluent.empty.add_files"),
                LanBtnVariant::Secondary,
                self.state_for(UiHit::LanAddFiles, !lan.transfer_active, model),
                self.is_focused(UiHit::LanAddFiles, model),
                !lan.transfer_active,
                false,
                &pal,
            );
            self.draw_lan_button(
                layout.lan_btn_add_folder,
                tf("fluent.empty.add_folder"),
                LanBtnVariant::Secondary,
                self.state_for(UiHit::LanAddFolder, !lan.transfer_active, model),
                self.is_focused(UiHit::LanAddFolder, model),
                !lan.transfer_active,
                false,
                &pal,
            );
            let can_clear = !lan.transfer_active && !lan.queued_files.is_empty();
            self.draw_lan_button(
                layout.lan_btn_clear_files,
                t("ui.clear"),
                LanBtnVariant::GhostDanger,
                self.state_for(UiHit::LanClearFiles, can_clear, model),
                self.is_focused(UiHit::LanClearFiles, model),
                can_clear,
                false,
                &pal,
            );

            // 2. Central Dropzone / Queued List / Live P2P Panel
            let list_box = layout.lan_drop_area;
            let show_file_rows = !lan.file_rows.is_empty()
                && matches!(
                    lan.phase,
                    P2pPhase::Transferring | P2pPhase::Completed | P2pPhase::Error
                );
            let show_target_rows = !lan.target_rows.is_empty()
                && matches!(
                    lan.phase,
                    P2pPhase::Transferring | P2pPhase::Completed | P2pPhase::Error
                );
            let show_p2p_live = (lan.p2p_live && matches!(lan.phase, P2pPhase::Transferring)
                || !lan.activity.2.is_empty() && matches!(lan.phase, P2pPhase::Transferring | P2pPhase::Completed))
                && theme::width(list_box) >= 120.0
                && theme::height(list_box) >= 72.0;
            let is_empty_dropzone =
                !show_p2p_live && !show_target_rows && !show_file_rows && lan.queued_files.is_empty();

            if is_empty_dropzone {
                let drop_hot =
                    lan.drag_over || (model.hovered == UiHit::LanDropZone && !lan.transfer_active);
                let drop_border = if drop_hot { pal.accent } else { pal.border };
                self.fill_round_rect(
                    list_box,
                    theme::RADIUS_MD,
                    if drop_hot {
                        ColorToken::AccentSubtle
                    } else {
                        ColorToken::SurfaceSunken
                    },
                );
                self.stroke_round_rect_color(list_box, theme::RADIUS_MD, drop_border, 1.5, true);

                let box_h = theme::height(list_box);
                let cx = (list_box.left + list_box.right) * 0.5;
                let cy = (list_box.top + list_box.bottom) * 0.5;
                let pad_x = 24.0f32.min(theme::width(list_box) * 0.14);
                if box_h >= 84.0 {
                    self.draw_lan_upload_icon(
                        cx,
                        cy - 18.0,
                        if drop_hot {
                            pal.accent
                        } else {
                            pal.text_secondary
                        },
                    );
                    self.draw_string_wrapped_color(
                        t("lan.dropzone.hint"),
                        FontRole::Caption,
                        TextAlign::Center,
                        theme::rect(
                            list_box.left + pad_x,
                            cy + 4.0,
                            list_box.right - pad_x,
                            list_box.bottom - 10.0,
                        ),
                        if drop_hot {
                            pal.text_primary
                        } else {
                            pal.text_secondary
                        },
                        1.5,
                        true,
                    );
                } else {
                    self.draw_string_wrapped_color(
                        t("lan.dropzone.hint"),
                        FontRole::Caption,
                        TextAlign::Center,
                        theme::rect(
                            list_box.left + pad_x,
                            list_box.top + 8.0,
                            list_box.right - pad_x,
                            list_box.bottom - 8.0,
                        ),
                        if drop_hot {
                            pal.text_primary
                        } else {
                            pal.text_secondary
                        },
                        1.5,
                        true,
                    );
                }
            } else {
                self.fill_round_rect(list_box, theme::RADIUS_MD, ColorToken::SurfaceSunken);
                self.stroke_round_rect_color(
                    list_box,
                    theme::RADIUS_MD,
                    if lan.drag_over { pal.accent } else { pal.border_subtle },
                    if lan.drag_over { 1.5 } else { 1.0 },
                    lan.drag_over,
                );
                if show_p2p_live {
                    self.draw_fluent_p2p_live_panel(list_box, lan, model.transfer_anim_phase);
                } else if show_target_rows {
                    let max_rows =
                        ((theme::height(list_box) - 8.0) / 30.0).floor().max(1.0) as usize;
                    for (i, row) in lan.target_rows.iter().take(max_rows).enumerate() {
                        let ry = list_box.top + 4.0 + i as f32 * 30.0;
                        self.draw_string_color(
                            &row.label,
                            FontRole::Body,
                            TextAlign::Leading,
                            theme::rect(list_box.left + 10.0, ry, list_box.right - 190.0, ry + 18.0),
                            pal.text_primary,
                            true,
                            true,
                        );
                        let status = if row.failed {
                            t("lan.file.failed").to_string()
                        } else if row.progress01 >= 1.0 && row.files_total > 0 {
                            format!("{}/{}", row.files_done.min(row.files_total), row.files_total)
                        } else {
                            let speed = if row.bytes_per_sec > 0.0 {
                                format!("{:.1} MB/s", row.bytes_per_sec / (1024.0 * 1024.0))
                            } else {
                                "--".to_string()
                            };
                            let eta = if row.eta_seconds > 0 {
                                format!("{}s", row.eta_seconds)
                            } else {
                                "--".to_string()
                            };
                            format!(
                                "{:.0}% · {} · ETA {}",
                                row.progress01.clamp(0.0, 1.0) * 100.0,
                                speed,
                                eta
                            )
                        };
                        let color = if row.failed {
                            ColorToken::Danger
                        } else if row.progress01 >= 1.0 {
                            ColorToken::Success
                        } else {
                            ColorToken::Accent
                        };
                        self.draw_string(
                            &status,
                            FontRole::Caption,
                            TextAlign::Trailing,
                            theme::rect(list_box.right - 186.0, ry, list_box.right - 10.0, ry + 18.0),
                            color,
                            true,
                            false,
                        );
                        let bar = theme::rect(
                            list_box.left + 10.0,
                            ry + 20.0,
                            list_box.right - 10.0,
                            ry + 23.0,
                        );
                        self.fill_round_rect(bar, 1.5, ColorToken::ProgressTrack);
                        if row.progress01 > 0.0 {
                            let fill_w =
                                (theme::width(bar) * row.progress01.clamp(0.0, 1.0)).max(2.0);
                            self.fill_round_rect(
                                theme::rect(
                                    bar.left,
                                    bar.top,
                                    (bar.left + fill_w).min(bar.right),
                                    bar.bottom,
                                ),
                                1.5,
                                color,
                            );
                        }
                    }
                } else if show_file_rows {
                    let max_rows =
                        ((theme::height(list_box) - 8.0) / 24.0).floor().max(1.0) as usize;
                    for (i, row) in lan.file_rows.iter().take(max_rows).enumerate() {
                        let ry = list_box.top + 4.0 + i as f32 * 24.0;
                        self.draw_string_color(
                            &row.name,
                            FontRole::Body,
                            TextAlign::Leading,
                            theme::rect(list_box.left + 10.0, ry, list_box.right - 96.0, ry + 20.0),
                            pal.text_primary,
                            true,
                            true,
                        );
                        let status = match row.state {
                            LanFileState::Waiting => t("lan.file.waiting").to_string(),
                            LanFileState::Transferring => {
                                format!("{:.0}%", row.progress01.clamp(0.0, 1.0) * 100.0)
                            }
                            LanFileState::Done => t("lan.file.done").to_string(),
                            LanFileState::Failed => t("lan.file.failed").to_string(),
                        };
                        let status_color = match row.state {
                            LanFileState::Done => ColorToken::Success,
                            LanFileState::Failed => ColorToken::Danger,
                            LanFileState::Transferring => ColorToken::Accent,
                            LanFileState::Waiting => ColorToken::TextSecondary,
                        };
                        self.draw_string(
                            &status,
                            FontRole::Caption,
                            TextAlign::Trailing,
                            theme::rect(list_box.right - 92.0, ry, list_box.right - 10.0, ry + 20.0),
                            status_color,
                            true,
                            false,
                        );
                        let bar = theme::rect(
                            list_box.left + 10.0,
                            ry + 20.0,
                            list_box.right - 10.0,
                            ry + 22.0,
                        );
                        self.fill_round_rect(bar, 1.0, ColorToken::ProgressTrack);
                        if row.progress01 > 0.0 {
                            let fill_w =
                                (theme::width(bar) * row.progress01.clamp(0.0, 1.0)).max(2.0);
                            self.fill_round_rect(
                                theme::rect(
                                    bar.left,
                                    bar.top,
                                    (bar.left + fill_w).min(bar.right),
                                    bar.bottom,
                                ),
                                1.0,
                                if row.state == LanFileState::Failed {
                                    ColorToken::Danger
                                } else if row.state == LanFileState::Done {
                                    ColorToken::Success
                                } else {
                                    ColorToken::Accent
                                },
                            );
                        }
                    }
                } else {
                    let max_rows =
                        ((theme::height(list_box) - 8.0) / 24.0).floor().max(1.0) as usize;
                    for (i, (name, size_txt, checked)) in
                        lan.queued_files.iter().take(max_rows).enumerate()
                    {
                        let ry = list_box.top + 4.0 + i as f32 * 24.0;
                        let cb_rc = theme::rect(
                            list_box.left + 8.0,
                            ry + 3.0,
                            list_box.left + 22.0,
                            ry + 17.0,
                        );
                        if *checked {
                            self.fill_round_rect_color(cb_rc, 3.0, pal.primary_bg);
                            self.draw_string_color(
                                "✓",
                                FontRole::CaptionStrong,
                                TextAlign::Center,
                                cb_rc,
                                pal.primary_text,
                                true,
                                false,
                            );
                        } else {
                            self.stroke_round_rect_color(cb_rc, 3.0, pal.border, 1.0, false);
                        }
                        self.draw_string_color(
                            name,
                            FontRole::Body,
                            TextAlign::Leading,
                            theme::rect(list_box.left + 28.0, ry, list_box.right - 114.0, ry + 22.0),
                            if *checked {
                                pal.text_primary
                            } else {
                                pal.text_secondary
                            },
                            true,
                            true,
                        );
                        self.draw_string_color(
                            size_txt,
                            FontRole::Caption,
                            TextAlign::Trailing,
                            theme::rect(list_box.right - 110.0, ry, list_box.right - 30.0, ry + 22.0),
                            pal.text_secondary,
                            true,
                            false,
                        );
                        let rm_rc = theme::rect(
                            list_box.right - 26.0,
                            ry + 2.0,
                            list_box.right - 6.0,
                            ry + 20.0,
                        );
                        let rm_hov = model.hovered == UiHit::LanQueuedRemove(i);
                        if rm_hov {
                            self.fill_round_rect_color(rm_rc, 3.0, pal.ghost_hover_bg);
                        }
                        self.draw_string_color(
                            "×",
                            FontRole::BodyStrong,
                            TextAlign::Center,
                            rm_rc,
                            if rm_hov {
                                pal.ghost_hover_text
                            } else {
                                pal.text_secondary
                            },
                            true,
                            false,
                        );
                    }
                }
            }

            // 3. Bottom Primary Action Row (`Send via LAN` Primary + `Generate Share Code (WAN)` Secondary)
            // Keep Send enabled during active transfers when a full-duplex bidirectional stream is live.
            let can_send =
                (!lan.transfer_active || lan.duplex_negotiated) && !lan.queued_files.is_empty();
            self.draw_lan_button(
                layout.lan_btn_send,
                t(if lan.wan_session { "lan.send_wan" } else { "lan.send_btn" }),
                LanBtnVariant::Primary,
                self.state_for(UiHit::LanSend, can_send, model),
                self.is_focused(UiHit::LanSend, model),
                can_send,
                false,
                &pal,
            );
            let share_btn_rc = if (lan.share_send_active || lan.direct_session)
                && !theme::is_empty(layout.lan_btn_show_code)
                && layout.lan_btn_show_code.left > layout.lan_btn_share_code.left
                && layout.lan_btn_share_code.right > layout.lan_btn_show_code.left - 8.0
            {
                theme::rect(
                    layout.lan_btn_share_code.left,
                    layout.lan_btn_share_code.top,
                    (layout.lan_btn_show_code.left - 8.0).max(layout.lan_btn_share_code.left + 76.0),
                    layout.lan_btn_share_code.bottom,
                )
            } else {
                layout.lan_btn_share_code
            };
            self.draw_lan_button(
                share_btn_rc,
                if lan.share_send_active {
                    t("lan.stop_share")
                } else {
                    t("lan.generate_share_code")
                },
                if lan.share_send_active {
                    LanBtnVariant::Danger
                } else {
                    LanBtnVariant::Secondary
                },
                self.state_for(UiHit::LanShareCode, true, model),
                self.is_focused(UiHit::LanShareCode, model),
                true,
                false,
                &pal,
            );
            if (lan.share_send_active || lan.direct_session) && !theme::is_empty(layout.lan_btn_show_code) {
                self.draw_lan_button(
                    layout.lan_btn_show_code,
                    t("lan.show_share_code"),
                    LanBtnVariant::Secondary,
                    self.state_for(UiHit::LanShowShareCode, true, model),
                    self.is_focused(UiHit::LanShowShareCode, model),
                    true,
                    false,
                    &pal,
                );
            }
        } else {
            // Receive Tab ("Enter Share Code to Receive") — focused WAN/P2P receive panel
            let has_reply = lan.share_recv_active && lan.p2p_live && lan.duplex_negotiated;
            let mut recv_panel = layout.lan_receive_list;
            let stop_button = if has_reply {
                layout.lan_btn_enter_code
            } else {
                let button = layout.lan_btn_enter_code;
                recv_panel.bottom = button.top - 8.0;
                button
            };
            self.fill_round_rect(recv_panel, theme::RADIUS_MD, ColorToken::SurfaceSunken);
            self.stroke_round_rect_color(
                recv_panel,
                theme::RADIUS_MD,
                if lan.share_recv_active {
                    pal.accent
                } else {
                    pal.border
                },
                1.2,
                !lan.share_recv_active,
            );
            let live_rows = (lan.p2p_live && matches!(lan.phase, P2pPhase::Transferring))
                || !lan.activity.2.is_empty() && matches!(lan.phase, P2pPhase::Completed);
            if live_rows {
                self.draw_fluent_p2p_live_panel(recv_panel, lan, model.transfer_anim_phase);
            } else if (lan.share_recv_active || lan.p2p_live)
                && (!lan.peer_staged_files.is_empty() || !lan.recent_received_files.is_empty())
            {
                let list_l = recv_panel.left + 14.0;
                let list_r = recv_panel.right - 14.0;
                let mut cur_y = recv_panel.top + 10.0;
                let max_y = recv_panel.bottom - 6.0;
                let row_h = 20.0f32;
                let draw_section = |heading: String,
                                    items: &[(String, String, bool)],
                                    y: &mut f32| {
                    if items.is_empty() || *y + 18.0 > max_y {
                        return;
                    }
                    self.draw_string_color(
                        &heading,
                        FontRole::CaptionStrong,
                        TextAlign::Leading,
                        theme::rect(list_l, *y, list_r, *y + 18.0),
                        pal.accent,
                        true,
                        false,
                    );
                    *y += 20.0;
                    for (name, size_text, is_dir) in items {
                        if *y + row_h > max_y {
                            break;
                        }
                        let prefix = if *is_dir { "📁 " } else { "📄 " };
                        let label = format!("{prefix}{name}");
                        self.draw_string_color(
                            &label,
                            FontRole::Caption,
                            TextAlign::Leading,
                            theme::rect(list_l + 4.0, *y, (list_r - 74.0).max(list_l + 60.0), *y + row_h),
                            pal.text_primary,
                            true,
                            false,
                        );
                        self.draw_string_color(
                            size_text,
                            FontRole::Micro,
                            TextAlign::Trailing,
                            theme::rect((list_r - 72.0).max(list_l + 60.0), *y, list_r - 4.0, *y + row_h),
                            pal.text_secondary,
                            true,
                            false,
                        );
                        *y += row_h;
                    }
                    *y += 4.0;
                };
                if !lan.peer_staged_files.is_empty() {
                    let h = t("lan.recv.peer_staged")
                        .replace("{}", &lan.peer_staged_files.len().to_string());
                    draw_section(h, &lan.peer_staged_files, &mut cur_y);
                }
                if !lan.recent_received_files.is_empty() {
                    let h = t("lan.recv.received_list")
                        .replace("{}", &lan.recent_received_files.len().to_string());
                    draw_section(h, &lan.recent_received_files, &mut cur_y);
                }
            } else {
                let pad_x = 24.0f32.min(theme::width(recv_panel) * 0.14);
                let hint_top = recv_panel.top + 18.0;
                let hint_bottom = recv_panel.bottom - 6.0;
                let hint_text = if lan.share_recv_active && lan.p2p_live && !lan.duplex_negotiated {
                    t("lan.status.one_way_peer")
                } else {
                    t("lan.receive.hint")
                };
                self.draw_string_wrapped_color(
                    hint_text,
                    FontRole::Body,
                    TextAlign::Center,
                    theme::rect(
                        recv_panel.left + pad_x,
                        hint_top,
                        recv_panel.right - pad_x,
                        hint_bottom,
                    ),
                    pal.text_secondary,
                    1.5,
                    true,
                );
            }
            if lan.share_recv_active && lan.p2p_live && lan.duplex_negotiated {
                self.draw_lan_button(
                    layout.lan_btn_recv_send_back,
                    t("lan.recv.send_back"),
                    LanBtnVariant::Primary,
                    self.state_for(UiHit::LanRecvSendBack, true, model),
                    self.is_focused(UiHit::LanRecvSendBack, model),
                    true,
                    false,
                    &pal,
                );
            }
            self.draw_lan_button(
                stop_button,
                if lan.share_recv_active {
                    t("share.stop_receive")
                } else {
                    tf("fluent.enter_share_code")
                },
                if lan.share_recv_active {
                    LanBtnVariant::Danger
                } else {
                    LanBtnVariant::Primary
                },
                self.state_for(UiHit::LanEnterCode, true, model),
                self.is_focused(UiHit::LanEnterCode, model),
                true,
                false,
                &pal,
            );
        }

        // Progress Bar + Speed + SHA-256 Badge
        let status_y = layout.lan_progress_bar.top - 22.0;
        let completion_summary = if lan.phase == P2pPhase::Completed {
            lan.completed_summary.as_ref()
        } else {
            None
        };
        let status_head = if completion_summary.is_some() {
            t("lan.completed.title")
        } else if lan.transfer_active && !lan.activity.0.is_empty() {
            &lan.activity.0
        } else if lan.transfer_active && !lan.transfer_title.is_empty() {
            &lan.transfer_title
        } else {
            &lan.transfer_status_text
        };
        let status_right = if lan.transfer_speed_text.is_empty() {
            layout.lan_progress_bar.right
        } else {
            (layout.lan_progress_bar.right - 180.0).max(layout.lan_progress_bar.left + 80.0)
        };
        self.draw_string_color(
            status_head,
            FontRole::CaptionStrong,
            TextAlign::Leading,
            theme::rect(
                layout.lan_progress_bar.left,
                status_y,
                status_right,
                layout.lan_progress_bar.top - 2.0,
            ),
            pal.text_primary,
            true,
            true,
        );
        if completion_summary.is_none() && !lan.transfer_speed_text.is_empty() {
            let perf = if lan.transfer_eta_text.is_empty() {
                lan.transfer_speed_text.clone()
            } else {
                format!("{} · {}", lan.transfer_speed_text, lan.transfer_eta_text)
            };
            self.draw_string_color(
                &perf,
                FontRole::CaptionStrong,
                TextAlign::Trailing,
                theme::rect(
                    layout.lan_progress_bar.right - 220.0,
                    status_y,
                    layout.lan_progress_bar.right,
                    layout.lan_progress_bar.top - 2.0,
                ),
                pal.accent,
                true,
                false,
            );
        }
        if let Some(summary) = completion_summary {
            let parts: Vec<&str> = [
                summary.files_text.as_str(),
                summary.bytes_text.as_str(),
                summary.duration_text.as_str(),
                summary.speed_text.as_str(),
            ]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect();
            let line = parts.join(" · ");
            self.draw_string(
                &line,
                FontRole::CaptionStrong,
                TextAlign::Center,
                theme::rect(
                    layout.lan_progress_bar.left,
                    layout.lan_progress_bar.top - 4.0,
                    layout.lan_progress_bar.right,
                    layout.lan_progress_bar.top + 14.0,
                ),
                ColorToken::Success,
                true,
                false,
            );
        } else {
            self.fill_round_rect(layout.lan_progress_bar, 3.0, ColorToken::ProgressTrack);
            if lan.transfer_progress01 > 0.0 {
                let fill_w = (theme::width(layout.lan_progress_bar)
                    * lan.transfer_progress01.clamp(0.0, 1.0))
                .max(6.0);
                self.fill_round_rect_color(
                    theme::rect(
                        layout.lan_progress_bar.left,
                        layout.lan_progress_bar.top,
                        (layout.lan_progress_bar.left + fill_w)
                            .min(layout.lan_progress_bar.right),
                        layout.lan_progress_bar.bottom,
                    ),
                    3.0,
                    pal.primary_bg,
                );
                if lan.transfer_active && !model.reduced_motion {
                    self.draw_progress_shimmer(
                        layout.lan_progress_bar,
                        lan.transfer_progress01,
                        model.transfer_anim_phase,
                    );
                }
            }
            if lan.transfer_active && !model.reduced_motion && !lan.p2p_live {
                let fly_rc = theme::rect(
                    (layout.lan_progress_bar.right - 140.0)
                        .max(layout.lan_progress_bar.left + 16.0),
                    status_y - 6.0,
                    layout.lan_progress_bar.right,
                    layout.lan_progress_bar.top - 2.0,
                );
                if theme::width(fly_rc) >= 90.0 {
                    self.draw_fluent_flying_file_animation(
                        fly_rc,
                        model.transfer_anim_phase,
                        false,
                    );
                }
            }
        }

        // Bottom Save Path Row (`flex: 1` head+tail truncated path + compact Open/Browse buttons)
        let mut path_left = layout.lan_dest_path_rect.left;
        if lan.sha256_verified {
            let badge_w = 108.0f32.min(theme::width(layout.lan_dest_path_rect) * 0.45);
            let badge = theme::rect(
                path_left,
                layout.lan_dest_path_rect.top + 3.0,
                path_left + badge_w,
                layout.lan_dest_path_rect.bottom - 3.0,
            );
            self.fill_round_rect(badge, theme::RADIUS_SM, ColorToken::AccentSubtle);
            self.stroke_round_rect(badge, theme::RADIUS_SM, ColorToken::Accent, 1.0);
            self.draw_string(
                t("lan.status.verified"),
                FontRole::Micro,
                TextAlign::Center,
                badge,
                ColorToken::Accent,
                true,
                false,
            );
            path_left = badge.right + 8.0;
        }
        let path_rect = theme::rect(
            path_left,
            layout.lan_dest_path_rect.top,
            layout.lan_dest_path_rect.right.max(path_left + 20.0),
            layout.lan_dest_path_rect.bottom,
        );
        let avail_chars = ((theme::width(path_rect) / 7.2).floor() as usize).max(16);
        let prefix = tf("lan.recv_folder");
        let prefix_chars = prefix.chars().count() + 1;
        let max_dir_chars = avail_chars.saturating_sub(prefix_chars).max(12);
        let display_dir = middle_truncate_preserving_ext(&lan.receive_dir, max_dir_chars);
        let footer_note = if lan.transfer_status_text != *status_head
            && !lan.transfer_status_text.is_empty()
        {
            lan.transfer_status_text.clone()
        } else {
            format!("{prefix} {display_dir}")
        };
        self.draw_string_color(
            &footer_note,
            FontRole::Caption,
            TextAlign::Leading,
            path_rect,
            pal.text_secondary,
            true,
            true,
        );
        if !theme::is_empty(layout.lan_btn_open_dest) {
            self.draw_lan_button(
                layout.lan_btn_open_dest,
                t("lan.open_folder"),
                LanBtnVariant::Secondary,
                self.state_for(UiHit::LanOpenDest, true, model),
                self.is_focused(UiHit::LanOpenDest, model),
                true,
                true,
                &pal,
            );
        }
        self.draw_lan_button(
            layout.lan_btn_pick_dest,
            t("ui.browse"),
            LanBtnVariant::Secondary,
            self.state_for(UiHit::LanPickDest, true, model),
            self.is_focused(UiHit::LanPickDest, model),
            true,
            true,
            &pal,
        );
        // Floating 12s auto-fading mobile-received banner with "Open Folder" + "✕"
        if !lan.mobile_banner_text.is_empty()
            && lan.mobile_banner_alpha > 0.02
            && !theme::is_empty(layout.lan_mobile_banner)
        {
            let a = lan.mobile_banner_alpha.clamp(0.0, 1.0);
            let bg = theme::Color::new(if self.active_palette == 1 { 0x162521 } else { 0xECFDF5 }, 0.96 * a);
            let border = theme::Color::new(0x10B981, 0.72 * a);
            let fg = theme::Color::new(if self.active_palette == 1 { 0xD1FAE5 } else { 0x065F46 }, a);
            self.fill_round_rect_color(layout.lan_mobile_banner, theme::RADIUS_MD, bg);
            self.stroke_round_rect_color(layout.lan_mobile_banner, theme::RADIUS_MD, border, 1.0, false);
            self.draw_string_color(
                &lan.mobile_banner_text,
                FontRole::CaptionStrong,
                TextAlign::Leading,
                theme::rect(
                    layout.lan_mobile_banner.left + 12.0,
                    layout.lan_mobile_banner.top + 4.0,
                    layout.lan_mobile_banner_open.left - 8.0,
                    layout.lan_mobile_banner.bottom - 4.0,
                ),
                fg,
                true,
                true,
            );
            let open_hov = model.hovered == UiHit::LanMobileOpenFolder;
            self.fill_round_rect_color(
                layout.lan_mobile_banner_open,
                theme::RADIUS_SM,
                theme::Color::new(if open_hov { 0x059669 } else { 0x10B981 }, a),
            );
            self.draw_string_color(
                t("lan.mobile.open_folder"),
                FontRole::CaptionStrong,
                TextAlign::Center,
                layout.lan_mobile_banner_open,
                theme::Color::new(0xFFFFFF, a),
                true,
                true,
            );
            let dis_hov = model.hovered == UiHit::LanMobileDismissBanner;
            if dis_hov {
                self.fill_round_rect_color(
                    layout.lan_mobile_banner_dismiss,
                    theme::RADIUS_SM,
                    theme::Color::new(0x10B981, 0.22 * a),
                );
            }
            self.draw_string_color(
                "×",
                FontRole::BodyStrong,
                TextAlign::Center,
                layout.lan_mobile_banner_dismiss,
                fg,
                true,
                false,
            );
        }
    }

    fn lan_palette(&self) -> LanPalette {
        if self.high_contrast {
            let p = &self.palette_colors[2];
            let c = |tok: ColorToken| p.colors[theme::token_index(tok)];
            return LanPalette {
                card_bg: c(ColorToken::Surface),
                card_sunken: c(ColorToken::Canvas),
                border: c(ColorToken::BorderControl),
                border_subtle: c(ColorToken::BorderSubtle),
                text_primary: c(ColorToken::TextPrimary),
                text_secondary: c(ColorToken::TextSecondary),
                text_muted: c(ColorToken::TextSecondary),
                primary_bg: c(ColorToken::Accent),
                primary_hover: c(ColorToken::AccentHover),
                primary_pressed: c(ColorToken::AccentPressed),
                primary_text: c(ColorToken::TextOnAccent),
                secondary_bg: c(ColorToken::Surface),
                secondary_border: c(ColorToken::BorderControl),
                secondary_hover: c(ColorToken::SurfaceHover),
                secondary_hover_border: c(ColorToken::Accent),
                secondary_text: c(ColorToken::TextPrimary),
                ghost_text: c(ColorToken::TextSecondary),
                ghost_hover_bg: c(ColorToken::SurfaceHover),
                ghost_hover_text: c(ColorToken::Danger),
                danger_bg: c(ColorToken::Danger),
                danger_hover: c(ColorToken::DangerHover),
                danger_text: c(ColorToken::TextOnAccent),
                accent: c(ColorToken::Accent),
                pulse_color: c(ColorToken::Success),
                tab_strip_bg: c(ColorToken::Canvas),
                tab_active_bg: c(ColorToken::SurfaceHover),
                tab_active_border: c(ColorToken::BorderControl),
                drop_hover_bg: c(ColorToken::AccentSubtle),
            };
        }
        if self.active_palette == 1 {
            // Dark tech palette (`#121214` sunken, `#18181B` cards, `#27272A` controls,
            // `#3F3F46` borders, `#0284C7` / `#0EA5E9` brand Primary CTA, `#A1A1AA` WCAG AA text).
            LanPalette {
                card_bg: theme::rgb(0x18181B, 1.0),
                card_sunken: theme::rgb(0x121214, 1.0),
                border: theme::rgb(0x3F3F46, 1.0),
                border_subtle: theme::rgb(0x2E2E34, 1.0),
                text_primary: theme::rgb(0xF4F4F5, 1.0),
                text_secondary: theme::rgb(0xA1A1AA, 1.0),
                text_muted: theme::rgb(0xA1A1AA, 1.0),
                primary_bg: theme::rgb(0x0284C7, 1.0),
                primary_hover: theme::rgb(0x0EA5E9, 1.0),
                primary_pressed: theme::rgb(0x0369A1, 1.0),
                primary_text: theme::rgb(0xFFFFFF, 1.0),
                secondary_bg: theme::rgb(0x27272A, 1.0),
                secondary_border: theme::rgb(0x3F3F46, 1.0),
                secondary_hover: theme::rgb(0x323236, 1.0),
                secondary_hover_border: theme::rgb(0x52525B, 1.0),
                secondary_text: theme::rgb(0xF4F4F5, 1.0),
                ghost_text: theme::rgb(0xA1A1AA, 1.0),
                ghost_hover_bg: theme::rgb(0xEF4444, 0.15),
                ghost_hover_text: theme::rgb(0xF87171, 1.0),
                danger_bg: theme::rgb(0xDC2626, 1.0),
                danger_hover: theme::rgb(0xEF4444, 1.0),
                danger_text: theme::rgb(0xFFFFFF, 1.0),
                accent: theme::rgb(0x0EA5E9, 1.0),
                pulse_color: theme::rgb(0x22C55E, 1.0),
                tab_strip_bg: theme::rgb(0x121214, 1.0),
                tab_active_bg: theme::rgb(0x27272A, 1.0),
                tab_active_border: theme::rgb(0x3F3F46, 1.0),
                drop_hover_bg: theme::rgb(0x0284C7, 0.12),
            }
        } else {
            // Fluent Light palette with matching WCAG AA contrast and `#0284C7` Primary CTA.
            LanPalette {
                card_bg: theme::rgb(0xFFFFFF, 1.0),
                card_sunken: theme::rgb(0xF4F4F5, 1.0),
                border: theme::rgb(0xD4D4D8, 1.0),
                border_subtle: theme::rgb(0xE4E4E7, 1.0),
                text_primary: theme::rgb(0x18181B, 1.0),
                text_secondary: theme::rgb(0x52525B, 1.0),
                text_muted: theme::rgb(0x52525B, 1.0),
                primary_bg: theme::rgb(0x0284C7, 1.0),
                primary_hover: theme::rgb(0x0EA5E9, 1.0),
                primary_pressed: theme::rgb(0x0369A1, 1.0),
                primary_text: theme::rgb(0xFFFFFF, 1.0),
                secondary_bg: theme::rgb(0xF4F4F5, 1.0),
                secondary_border: theme::rgb(0xD4D4D8, 1.0),
                secondary_hover: theme::rgb(0xE4E4E7, 1.0),
                secondary_hover_border: theme::rgb(0xA1A1AA, 1.0),
                secondary_text: theme::rgb(0x18181B, 1.0),
                ghost_text: theme::rgb(0x52525B, 1.0),
                ghost_hover_bg: theme::rgb(0xDC2626, 0.10),
                ghost_hover_text: theme::rgb(0xDC2626, 1.0),
                danger_bg: theme::rgb(0xDC2626, 1.0),
                danger_hover: theme::rgb(0xB91C1C, 1.0),
                danger_text: theme::rgb(0xFFFFFF, 1.0),
                accent: theme::rgb(0x0284C7, 1.0),
                pulse_color: theme::rgb(0x16A34A, 1.0),
                tab_strip_bg: theme::rgb(0xF4F4F5, 1.0),
                tab_active_bg: theme::rgb(0xFFFFFF, 1.0),
                tab_active_border: theme::rgb(0xD4D4D8, 1.0),
                drop_hover_bg: theme::rgb(0x0284C7, 0.08),
            }
        }
    }

    fn fill_round_rect_color(&self, rect: D2D_RECT_F, radius: f32, color: theme::Color) {
        if theme::is_empty(rect) || color.alpha <= 0.001 {
            return;
        }
        let (Some(target), Some(brush)) = (self.target.as_ref(), self.dynamic_brush.as_ref())
        else {
            return;
        };
        let rr = D2D1_ROUNDED_RECT {
            rect,
            radiusX: radius,
            radiusY: radius,
        };
        unsafe {
            brush.SetColor(&theme::to_d2d1(color));
            target.FillRoundedRectangle(&rr, brush);
        }
    }

    fn stroke_round_rect_color(
        &self,
        rect: D2D_RECT_F,
        radius: f32,
        color: theme::Color,
        stroke_width: f32,
        dashed: bool,
    ) {
        if theme::is_empty(rect) || color.alpha <= 0.001 {
            return;
        }
        let (Some(target), Some(brush)) = (self.target.as_ref(), self.dynamic_brush.as_ref())
        else {
            return;
        };
        let half = stroke_width * 0.5;
        let rr = D2D1_ROUNDED_RECT {
            rect: theme::inset(rect, half),
            radiusX: (radius - half).max(0.0),
            radiusY: (radius - half).max(0.0),
        };
        let style = if dashed {
            self.dashed_stroke.as_ref()
        } else {
            None
        };
        unsafe {
            brush.SetColor(&theme::to_d2d1(color));
            target.DrawRoundedRectangle(&rr, brush, stroke_width, style);
        }
    }

    fn draw_string_color(
        &self,
        text: &str,
        role: FontRole,
        align: TextAlign,
        rect: D2D_RECT_F,
        color: theme::Color,
        ellipsis: bool,
        tabular: bool,
    ) {
        if text.is_empty() || theme::is_empty(rect) || color.alpha <= 0.001 {
            return;
        }
        let (Some(target), Some(format), Some(brush)) = (
            self.target.as_ref(),
            self.format(role, align),
            self.dynamic_brush.as_ref(),
        ) else {
            return;
        };
        let wide = to_wide(text);
        unsafe {
            brush.SetColor(&theme::to_d2d1(color));
        }
        if !ellipsis && !tabular {
            unsafe {
                target.DrawText(
                    &wide,
                    format,
                    &rect,
                    brush,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }
            return;
        }
        let max_w = theme::width(rect);
        let max_h = theme::height(rect);
        let cache_key = crate::ui::d2d_backend::TextLayoutKey {
            text: text.to_owned(),
            role: role as u8,
            align: align as u8,
            ellipsis,
            tabular,
            max_w_q: (max_w * 2.0).round() as i32,
            max_h_q: (max_h * 2.0).round() as i32,
        };
        let cached = self.text_layouts.borrow().get(&cache_key);
        let layout = if let Some(hit) = cached {
            Some(hit)
        } else {
            let built = self.write_factory.as_ref().and_then(|factory| unsafe {
                factory.CreateTextLayout(&wide, format, max_w, max_h).ok()
            });
            if let Some(ref built_layout) = built {
                if ellipsis {
                    if let Some(sign) = self.trimming_sign(role) {
                        let trimming = DWRITE_TRIMMING {
                            granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                            delimiter: 0,
                            delimiterCount: 0,
                        };
                        let _ = unsafe { built_layout.SetTrimming(&trimming, sign) };
                    }
                }
                if tabular {
                    if let Some(typography) = self.tabular_figures.as_ref() {
                        let range = DWRITE_TEXT_RANGE {
                            startPosition: 0,
                            length: wide.len() as u32,
                        };
                        let _ = unsafe { built_layout.SetTypography(typography, range) };
                    }
                }
                self.text_layouts
                    .borrow_mut()
                    .insert(cache_key, built_layout.clone());
            }
            built
        };
        if let Some(layout) = layout {
            unsafe {
                target.DrawTextLayout(
                    D2D_POINT_2F {
                        x: rect.left,
                        y: rect.top,
                    },
                    &layout,
                    brush,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                );
            }
        } else {
            unsafe {
                target.DrawText(
                    &wide,
                    format,
                    &rect,
                    brush,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }
        }
    }

    /// Multi-line naturally wrapped DirectWrite text with explicit line-height multiplier
    /// (e.g. `1.5`), zero single-line ellipsis truncation, and custom WCAG AA color.
    fn draw_string_wrapped_color(
        &self,
        text: &str,
        role: FontRole,
        align: TextAlign,
        rect: D2D_RECT_F,
        color: theme::Color,
        line_height_mult: f32,
        vert_center: bool,
    ) {
        if text.is_empty() || theme::is_empty(rect) || color.alpha <= 0.001 {
            return;
        }
        let (Some(target), Some(factory), Some(format), Some(brush)) = (
            self.target.as_ref(),
            self.write_factory.as_ref(),
            self.format(role, align),
            self.dynamic_brush.as_ref(),
        ) else {
            return;
        };
        let wide = to_wide(text);
        let max_w = theme::width(rect).max(1.0);
        let max_h = theme::height(rect).max(1.0);
        unsafe {
            brush.SetColor(&theme::to_d2d1(color));
            if let Ok(layout) = factory.CreateTextLayout(&wide, format, max_w, max_h) {
                let _ = layout.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP);
                let _ = layout.SetParagraphAlignment(if vert_center {
                    DWRITE_PARAGRAPH_ALIGNMENT_CENTER
                } else {
                    DWRITE_PARAGRAPH_ALIGNMENT_NEAR
                });
                let base_size = TEXT_STYLES[role as usize].size;
                let line_spacing = (base_size * line_height_mult).max(base_size + 2.0);
                let _ = layout.SetLineSpacing(
                    DWRITE_LINE_SPACING_METHOD_UNIFORM,
                    line_spacing,
                    line_spacing * 0.78,
                );
                target.DrawTextLayout(
                    D2D_POINT_2F {
                        x: rect.left,
                        y: rect.top,
                    },
                    &layout,
                    brush,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                );
            }
        }
    }

    fn draw_lan_button(
        &self,
        rect: D2D_RECT_F,
        label: &str,
        variant: LanBtnVariant,
        mut state: UiState,
        focused: bool,
        enabled: bool,
        compact: bool,
        pal: &LanPalette,
    ) {
        if theme::is_empty(rect) {
            return;
        }
        if !enabled {
            state = UiState::Disabled;
        }
        let (mut fill, mut border, mut text) = match variant {
            LanBtnVariant::Primary => match state {
                UiState::Hover => (pal.primary_hover, pal.primary_hover, pal.primary_text),
                UiState::Pressed => (pal.primary_pressed, pal.primary_pressed, pal.primary_text),
                _ => (pal.primary_bg, pal.primary_bg, pal.primary_text),
            },
            LanBtnVariant::Secondary => match state {
                UiState::Hover | UiState::Pressed => (
                    pal.secondary_hover,
                    pal.secondary_hover_border,
                    pal.secondary_text,
                ),
                _ => (pal.secondary_bg, pal.secondary_border, pal.secondary_text),
            },
            LanBtnVariant::GhostDanger => match state {
                UiState::Hover | UiState::Pressed => (
                    pal.ghost_hover_bg,
                    theme::rgb(0x000000, 0.0),
                    pal.ghost_hover_text,
                ),
                _ => (
                    theme::rgb(0x000000, 0.0),
                    theme::rgb(0x000000, 0.0),
                    pal.ghost_text,
                ),
            },
            LanBtnVariant::Danger => match state {
                UiState::Hover | UiState::Pressed => {
                    (pal.danger_hover, pal.danger_hover, pal.danger_text)
                }
                _ => (pal.danger_bg, pal.danger_bg, pal.danger_text),
            },
        };
        if !enabled {
            // High-visibility `opacity: 0.38` disabled treatment.
            fill.alpha *= 0.38;
            border.alpha *= 0.38;
            text.alpha *= 0.38;
        }
        self.fill_round_rect_color(rect, theme::RADIUS_MD, fill);
        if border.alpha > 0.001 {
            self.stroke_round_rect_color(rect, theme::RADIUS_MD, border, 1.0, false);
        }
        if !label.is_empty() {
            let role = if compact {
                FontRole::CaptionStrong
            } else {
                FontRole::BodyStrong
            };
            let pad_x = if compact { 6.0 } else { 8.0 };
            let label_rect = theme::rect(rect.left + pad_x, rect.top, rect.right - pad_x, rect.bottom);
            if !compact
                && theme::height(rect) >= 32.0
                && self
                    .measure_label_width(label, role)
                    .is_some_and(|width| width > theme::width(label_rect))
            {
                self.draw_string_wrapped_color(label, role, TextAlign::Center, label_rect, text, 1.15, true);
            } else {
                self.draw_string_color(label, role, TextAlign::Center, label_rect, text, true, true);
            }
        }
        if focused && enabled {
            self.draw_focus_ring(rect, theme::RADIUS_MD);
        }
    }

    fn draw_lan_discovery_pulse(
        &self,
        cx: f32,
        cy: f32,
        phase: f32,
        color: theme::Color,
        reduced_motion: bool,
    ) {
        let (Some(target), Some(brush)) = (self.target.as_ref(), self.dynamic_brush.as_ref())
        else {
            return;
        };
        unsafe {
            if !reduced_motion {
                let p = (phase * 0.55).fract();
                let halo_r = 3.5 + p * 7.0;
                let mut halo = color;
                halo.alpha = (1.0 - p) * 0.42;
                brush.SetColor(&theme::to_d2d1(halo));
                let ellipse = D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: cx, y: cy },
                    radiusX: halo_r,
                    radiusY: halo_r,
                };
                target.FillEllipse(&ellipse, brush);
            }
            brush.SetColor(&theme::to_d2d1(color));
            let core = D2D1_ELLIPSE {
                point: D2D_POINT_2F { x: cx, y: cy },
                radiusX: 3.2,
                radiusY: 3.2,
            };
            target.FillEllipse(&core, brush);
        }
    }

    /// Draws one of the 9 monochrome uniform-stroke Direct2D Settings nav icons (`14x14` DIP
    /// optical box, `1.4` DIP stroke) so Filters uses a true funnel, Appearance uses a clean
    /// swatch/palette icon, and Storage/Notifications avoid mixed colored system emojis.
    fn draw_settings_nav_icon(&self, idx: usize, cx: f32, cy: f32, color: theme::Color) {
        let (Some(target), Some(brush)) = (self.target.as_ref(), self.dynamic_brush.as_ref())
        else {
            return;
        };
        let style = self.round_stroke.as_ref();
        let sw = 1.4f32;
        let pt = |x: f32, y: f32| D2D_POINT_2F { x: cx + x, y: cy + y };
        unsafe {
            brush.SetColor(&theme::to_d2d1(color));
            match idx {
                0 => {
                    // General: clean gear ring + 6 radial teeth
                    let outer = D2D1_ELLIPSE { point: pt(0.0, 0.0), radiusX: 4.0, radiusY: 4.0 };
                    let inner = D2D1_ELLIPSE { point: pt(0.0, 0.0), radiusX: 1.5, radiusY: 1.5 };
                    target.DrawEllipse(&outer, brush, sw, style);
                    target.FillEllipse(&inner, brush);
                    for k in 0..6 {
                        let a = (k as f32) * std::f32::consts::FRAC_PI_3;
                        let (s, c) = a.sin_cos();
                        target.DrawLine(pt(c * 4.2, s * 4.2), pt(c * 6.2, s * 6.2), brush, sw, style);
                    }
                }
                1 => {
                    // Transfer: opposite horizontal arrows
                    target.DrawLine(pt(-5.5, -2.5), pt(5.5, -2.5), brush, sw, style);
                    target.DrawLine(pt(2.8, -5.0), pt(5.5, -2.5), brush, sw, style);
                    target.DrawLine(pt(2.8, 0.0), pt(5.5, -2.5), brush, sw, style);
                    target.DrawLine(pt(5.5, 2.5), pt(-5.5, 2.5), brush, sw, style);
                    target.DrawLine(pt(-2.8, 0.0), pt(-5.5, 2.5), brush, sw, style);
                    target.DrawLine(pt(-2.8, 5.0), pt(-5.5, 2.5), brush, sw, style);
                }
                2 => {
                    // Filters: true funnel silhouette (wide rim -> tapered neck -> spout)
                    target.DrawLine(pt(-6.0, -5.0), pt(6.0, -5.0), brush, sw, style);
                    target.DrawLine(pt(-6.0, -5.0), pt(-1.6, 0.4), brush, sw, style);
                    target.DrawLine(pt(6.0, -5.0), pt(1.6, 0.4), brush, sw, style);
                    target.DrawLine(pt(-1.6, 0.4), pt(-1.6, 5.6), brush, sw, style);
                    target.DrawLine(pt(1.6, 0.4), pt(1.6, 4.2), brush, sw, style);
                    target.DrawLine(pt(-1.6, 5.6), pt(1.6, 4.2), brush, sw, style);
                }
                3 => {
                    // Storage & Drives: hard drive enclosure + activity LED dot
                    let rr = D2D1_ROUNDED_RECT {
                        rect: theme::rect(cx - 6.0, cy - 4.5, cx + 6.0, cy + 4.5),
                        radiusX: 2.0,
                        radiusY: 2.0,
                    };
                    target.DrawRoundedRectangle(&rr, brush, sw, style);
                    target.DrawLine(pt(-5.5, 1.2), pt(5.5, 1.2), brush, 1.1, style);
                    let led = D2D1_ELLIPSE { point: pt(3.2, 2.8), radiusX: 1.0, radiusY: 1.0 };
                    target.FillEllipse(&led, brush);
                }
                4 => {
                    // Notifications: clean monochrome bell outline + clapper
                    let dome = D2D1_ROUNDED_RECT {
                        rect: theme::rect(cx - 4.2, cy - 5.2, cx + 4.2, cy + 2.8),
                        radiusX: 4.0,
                        radiusY: 4.0,
                    };
                    target.DrawRoundedRectangle(&dome, brush, sw, style);
                    target.DrawLine(pt(-5.8, 2.8), pt(5.8, 2.8), brush, sw, style);
                    let clapper = D2D1_ELLIPSE { point: pt(0.0, 5.0), radiusX: 1.3, radiusY: 1.3 };
                    target.FillEllipse(&clapper, brush);
                }
                5 => {
                    // Integration: 2x2 Fluent app window tiles
                    for (dx, dy) in [(-5.5, -5.5), (1.0, -5.5), (-5.5, 1.0), (1.0, 1.0)] {
                        let rr = D2D1_ROUNDED_RECT {
                            rect: theme::rect(cx + dx, cy + dy, cx + dx + 4.5, cy + dy + 4.5),
                            radiusX: 1.2,
                            radiusY: 1.2,
                        };
                        target.DrawRoundedRectangle(&rr, brush, 1.25, style);
                    }
                }
                6 => {
                    // Advanced & Performance: two horizontal tuning sliders
                    target.DrawLine(pt(-6.0, -2.8), pt(6.0, -2.8), brush, sw, style);
                    target.DrawLine(pt(-6.0, 2.8), pt(6.0, 2.8), brush, sw, style);
                    let k1 = D2D1_ELLIPSE { point: pt(-2.0, -2.8), radiusX: 2.0, radiusY: 2.0 };
                    let k2 = D2D1_ELLIPSE { point: pt(2.2, 2.8), radiusX: 2.0, radiusY: 2.0 };
                    target.FillEllipse(&k1, brush);
                    target.FillEllipse(&k2, brush);
                }
                7 => {
                    // Appearance & Font: uniform monochrome swatch/palette ring + 3 dots
                    let ring = D2D1_ELLIPSE { point: pt(0.0, 0.0), radiusX: 5.6, radiusY: 5.6 };
                    target.DrawEllipse(&ring, brush, sw, style);
                    for (dx, dy) in [(-2.0, -1.6), (2.0, -1.6), (0.0, 2.0)] {
                        let dot = D2D1_ELLIPSE { point: pt(dx, dy), radiusX: 1.15, radiusY: 1.15 };
                        target.FillEllipse(&dot, brush);
                    }
                }
                8 => {
                    // LAN P2P: linked peer nodes
                    let n1 = D2D1_ELLIPSE { point: pt(-3.8, 0.0), radiusX: 2.2, radiusY: 2.2 };
                    let n2 = D2D1_ELLIPSE { point: pt(3.8, 0.0), radiusX: 2.2, radiusY: 2.2 };
                    target.DrawEllipse(&n1, brush, sw, style);
                    target.DrawEllipse(&n2, brush, sw, style);
                    target.DrawLine(pt(-1.6, 0.0), pt(1.6, 0.0), brush, sw, style);
                }
                _ => {
                    // Remote Sites: globe / cloud server vector icon
                    let globe = D2D1_ELLIPSE { point: pt(0.0, 0.0), radiusX: 5.8, radiusY: 5.8 };
                    let merid = D2D1_ELLIPSE { point: pt(0.0, 0.0), radiusX: 2.6, radiusY: 5.8 };
                    target.DrawEllipse(&globe, brush, sw, style);
                    target.DrawEllipse(&merid, brush, sw * 0.85, style);
                    target.DrawLine(pt(-5.6, 0.0), pt(5.6, 0.0), brush, sw * 0.85, style);
                }
            }
        }
    }

    /// Crisp Direct2D vector paintbrush icon for color-picker buttons (zero emoji/font `口` risk).
    fn draw_paintbrush_icon(&self, cx: f32, cy: f32, color: theme::Color) {
        let (Some(target), Some(brush)) = (self.target.as_ref(), self.dynamic_brush.as_ref())
        else {
            return;
        };
        let style = self.round_stroke.as_ref();
        unsafe {
            brush.SetColor(&theme::to_d2d1(color));
            // Angled handle (top-right down to center ferrule)
            target.DrawLine(
                D2D_POINT_2F { x: cx + 5.5, y: cy - 5.5 },
                D2D_POINT_2F { x: cx - 0.5, y: cy + 0.5 },
                brush,
                2.0,
                style,
            );
            // Metallic ferrule band
            target.DrawLine(
                D2D_POINT_2F { x: cx - 1.8, y: cy - 0.8 },
                D2D_POINT_2F { x: cx + 0.8, y: cy + 1.8 },
                brush,
                1.6,
                style,
            );
            // Soft rounded brush tip (teardrop bristles at bottom-left)
            let tip = D2D1_ELLIPSE {
                point: D2D_POINT_2F { x: cx - 3.0, y: cy + 3.0 },
                radiusX: 2.4,
                radiusY: 2.0,
            };
            target.FillEllipse(&tip, brush);
            target.DrawLine(
                D2D_POINT_2F { x: cx - 4.0, y: cy + 4.0 },
                D2D_POINT_2F { x: cx - 5.8, y: cy + 5.4 },
                brush,
                1.5,
                style,
            );
        }
    }

    fn draw_lan_upload_icon(&self, cx: f32, cy: f32, color: theme::Color) {
        let (Some(target), Some(brush)) = (self.target.as_ref(), self.dynamic_brush.as_ref())
        else {
            return;
        };
        let style = self.round_stroke.as_ref();
        unsafe {
            brush.SetColor(&theme::to_d2d1(color));
            // Upward arrow shaft + head
            target.DrawLine(
                D2D_POINT_2F { x: cx, y: cy + 5.0 },
                D2D_POINT_2F { x: cx, y: cy - 8.0 },
                brush,
                1.8,
                style,
            );
            target.DrawLine(
                D2D_POINT_2F { x: cx - 5.0, y: cy - 3.0 },
                D2D_POINT_2F { x: cx, y: cy - 8.0 },
                brush,
                1.8,
                style,
            );
            target.DrawLine(
                D2D_POINT_2F { x: cx + 5.0, y: cy - 3.0 },
                D2D_POINT_2F { x: cx, y: cy - 8.0 },
                brush,
                1.8,
                style,
            );
            // Bottom tray bracket
            target.DrawLine(
                D2D_POINT_2F { x: cx - 10.0, y: cy + 5.0 },
                D2D_POINT_2F { x: cx - 10.0, y: cy + 10.0 },
                brush,
                1.8,
                style,
            );
            target.DrawLine(
                D2D_POINT_2F { x: cx - 10.0, y: cy + 10.0 },
                D2D_POINT_2F { x: cx + 10.0, y: cy + 10.0 },
                brush,
                1.8,
                style,
            );
            target.DrawLine(
                D2D_POINT_2F { x: cx + 10.0, y: cy + 10.0 },
                D2D_POINT_2F { x: cx + 10.0, y: cy + 5.0 },
                brush,
                1.8,
                style,
            );
        }
    }

    /// Draws a 3D-layered Fluent folder picture (back plate, tab, peeking sheet, and bright front flap).
    fn draw_detailed_folder_picture(&self, rect: D2D_RECT_F, open_peek: bool) {
        if theme::is_empty(rect) {
            return;
        }
        let w = (rect.right - rect.left).max(1.0);
        let h = (rect.bottom - rect.top).max(1.0);
        // 1. Back plate + folder tab (slightly darker amber/warning tone)
        let tab_rc = theme::rect(rect.left + 1.0, rect.top, rect.left + w * 0.46, rect.top + h * 0.34);
        let back_rc = theme::rect(rect.left + 1.0, rect.top + h * 0.14, rect.right - 1.0, rect.bottom - 1.0);
        self.fill_round_rect(tab_rc, 2.0, ColorToken::FolderFill);
        self.fill_round_rect(back_rc, 3.0, ColorToken::FolderFill);
        self.stroke_round_rect(back_rc, 3.0, ColorToken::BorderSubtle, 0.8);

        // 2. Peeking white/raised document sheet inside the folder
        if open_peek {
            let sheet_rc = theme::rect(
                rect.left + w * 0.18,
                rect.top + h * 0.10,
                rect.right - w * 0.18,
                rect.top + h * 0.56,
            );
            self.fill_round_rect(sheet_rc, 1.5, ColorToken::SurfaceRaised);
            self.stroke_round_rect(sheet_rc, 1.5, ColorToken::BorderControl, 0.8);
        }

        // 3. Front folder flap (slightly inset & brighter top highlight rim)
        let flap_rc = theme::rect(rect.left, rect.top + h * 0.34, rect.right, rect.bottom);
        self.fill_round_rect(flap_rc, 3.0, ColorToken::FolderFill);
        let rim_rc = theme::rect(rect.left + 2.0, rect.top + h * 0.36, rect.right - 2.0, rect.top + h * 0.42);
        self.fill_round_rect(rim_rc, 1.0, ColorToken::Warning);
        self.stroke_round_rect(flap_rc, 3.0, ColorToken::BorderControl, 0.9);
    }

    /// Draws a detailed flying document card with dog-ear fold and miniature text lines.
    fn draw_flying_document_picture(&self, cx: f32, cy: f32, scale: f32) {
        let half_w = 6.5 * scale;
        let half_h = 8.0 * scale;
        let doc_rc = theme::rect(cx - half_w, cy - half_h, cx + half_w, cy + half_h);
        // Soft drop shadow
        let shadow_rc = theme::rect(doc_rc.left + 1.5, doc_rc.top + 1.5, doc_rc.right + 1.5, doc_rc.bottom + 1.5);
        self.fill_round_rect(shadow_rc, 2.0, ColorToken::SurfaceSunken);
        // Document card body
        self.fill_round_rect(doc_rc, 2.0, ColorToken::SurfaceRaised);
        self.stroke_round_rect(doc_rc, 2.0, ColorToken::Accent, 1.25);
        // Folded top-right dog-ear accent corner
        let ear_sz = (4.0 * scale).max(2.5);
        let ear_rc = theme::rect(doc_rc.right - ear_sz, doc_rc.top, doc_rc.right, doc_rc.top + ear_sz);
        self.fill_round_rect(ear_rc, 1.0, ColorToken::Accent);
        // Three miniature text lines inside the document picture
        let line_l = doc_rc.left + 2.4 * scale;
        let line_r = doc_rc.right - 2.4 * scale;
        for (idx, frac) in [(0, 0.38f32), (1, 0.56f32), (2, 0.74f32)] {
            let ly = doc_rc.top + (doc_rc.bottom - doc_rc.top) * frac;
            let lr = if idx == 2 {
                line_l + (line_r - line_l) * 0.65
            } else {
                line_r
            };
            let line_rc = theme::rect(line_l, ly, lr.max(line_l + 2.0), ly + 1.2 * scale);
            self.fill_round_rect(line_rc, 0.6, ColorToken::TextTertiary);
        }
    }

    /// Fluent Direct2D folder-to-folder flying file animation (classic Windows Copying illustration).
    fn draw_fluent_flying_file_animation(&self, bounds: D2D_RECT_F, phase: f32, paused: bool) {
        let p = phase.fract();
        let h = theme::height(bounds);
        let folder_w = (h * 0.86).clamp(24.0, 32.0);
        let folder_h = (h * 0.72).clamp(20.0, 26.0);
        let src_rc = theme::rect(bounds.left, bounds.bottom - folder_h, bounds.left + folder_w, bounds.bottom);
        let dst_rc = theme::rect(bounds.right - folder_w, bounds.bottom - folder_h, bounds.right, bounds.bottom);

        let start_x = src_rc.right - 4.0;
        let end_x = dst_rc.left + 4.0;
        let base_y = bounds.bottom - folder_h * 0.62;
        let arc_h = (h * 0.58).clamp(12.0, 22.0);

        // Subtle dotted parabolic guide arc between the two folders
        for step in 1..=9 {
            let t = step as f32 / 10.0;
            let dx = start_x + (end_x - start_x) * t;
            let dy = base_y - 4.0 * arc_h * t * (1.0 - t);
            let dot = theme::rect(dx - 1.2, dy - 1.2, dx + 1.2, dy + 1.2);
            self.fill_round_rect(dot, 1.2, ColorToken::TextTertiary);
        }

        // Source & Destination 3D-layered Fluent folders.
        // Compute arrival pulse intensity when either staggered document drops into the target folder.
        let mut arrival_pulse = 0.0f32;
        if !paused {
            for offset in [0.0f32, 0.50f32] {
                let t = (p + offset).fract();
                if t >= 0.80 {
                    let u = ((t - 0.80) / 0.20).clamp(0.0, 1.0);
                    // Smooth sine pulse peaking right as the file settles inside the folder.
                    let pulse = (u * std::f32::consts::PI).sin();
                    if pulse > arrival_pulse {
                        arrival_pulse = pulse;
                    }
                }
            }
        }
        self.draw_detailed_folder_picture(src_rc, true);
        if arrival_pulse > 0.02 {
            // Green arrival halo around the destination folder when a file lands inside it.
            let pad = 2.0 + arrival_pulse * 4.5;
            let glow_rc = theme::rect(
                dst_rc.left - pad,
                dst_rc.top - pad,
                dst_rc.right + pad,
                dst_rc.bottom + pad,
            );
            self.stroke_round_rect(glow_rc, 6.0, ColorToken::Success, 1.6 + arrival_pulse * 1.4);
        }
        self.draw_detailed_folder_picture(dst_rc, arrival_pulse > 0.15);

        // Two staggered flying document pictures arcing from source into the destination folder mouth.
        for offset in [0.0f32, 0.50f32] {
            let t = (p + offset).fract();
            if t < 0.84 {
                let u = (t / 0.84).clamp(0.0, 1.0);
                let x = start_x + (dst_rc.left + (dst_rc.right - dst_rc.left) * 0.45 - start_x) * u;
                let y = base_y - 4.0 * arc_h * u * (1.0 - u) + if u > 0.78 { (u - 0.78) * 26.0 } else { 0.0 };
                // Shrink slightly as the document tucks into the destination folder.
                let scale = if u > 0.78 {
                    (0.88 - (u - 0.78) * 1.8).max(0.45)
                } else {
                    0.82 + 0.24 * (1.0 - (2.0 * u - 1.0).abs())
                };
                for (k, dt) in [(1, 0.055f32), (2, 0.11f32)] {
                    let uu = (u - dt).max(0.0);
                    let tx = start_x + (dst_rc.left + (dst_rc.right - dst_rc.left) * 0.45 - start_x) * uu;
                    let ty = base_y - 4.0 * arc_h * uu * (1.0 - uu);
                    let r = if k == 1 { 2.0 } else { 1.3 };
                    let trail_rc = theme::rect(tx - r, ty - r, tx + r, ty + r);
                    self.fill_round_rect(trail_rc, r, ColorToken::Accent);
                }
                self.draw_flying_document_picture(x, y, scale);
            }
        }
        // Subtle green check badge on destination folder during peak arrival pulse.
        if arrival_pulse > 0.35 {
            let b_r = 5.5f32;
            let badge = theme::rect(
                dst_rc.right - b_r * 1.5,
                dst_rc.top - b_r * 0.5,
                dst_rc.right + b_r * 0.5,
                dst_rc.top + b_r * 1.5,
            );
            self.fill_round_rect(badge, b_r, ColorToken::Success);
            self.draw_string(
                "✓",
                FontRole::Micro,
                TextAlign::Center,
                badge,
                ColorToken::TextOnAccent,
                false,
                true,
            );
        }
    }

    /// Draws a 60 FPS GPU light sweep across the filled portion of a progress bar by updating
    /// `ID2D1LinearGradientBrush::SetTransform` per frame (zero resource allocation).
    fn draw_progress_shimmer(&self, track: D2D_RECT_F, progress01: f32, phase: f32) {
        let p = progress01.clamp(0.0, 1.0);
        if p <= 0.02 {
            return;
        }
        let fill_w = theme::width(track) * p;
        let fill_rc = theme::rect(track.left, track.top, track.left + fill_w, track.bottom);
        let shimmer_w = (fill_w * 0.35).clamp(24.0, 96.0);
        let travel = fill_w + shimmer_w;
        let sx = track.left - shimmer_w + travel * phase.fract();
        if let (Some(target), Some(shimmer)) = (
            self.target.as_ref(),
            self.gpu_cache.borrow().shimmer_brush.as_ref(),
        ) {
            let _clip = AxisClip::new(target, fill_rc);
            let xform = Matrix3x2 {
                M11: shimmer_w,
                M12: 0.0,
                M21: 0.0,
                M22: 1.0,
                M31: sx,
                M32: track.top,
            };
            let radius = theme::RADIUS_SM.min(theme::height(track) * 0.5);
            let rr = D2D1_ROUNDED_RECT {
                rect: fill_rc,
                radiusX: radius,
                radiusY: radius,
            };
            unsafe {
                shimmer.SetTransform(&xform);
                target.FillRoundedRectangle(&rr, shimmer);
            }
            return;
        }
        let shimmer_rc = theme::rect(
            sx.max(track.left),
            track.top + 1.0,
            (sx + shimmer_w).min(track.left + fill_w),
            track.bottom - 1.0,
        );
        self.fill_round_rect(shimmer_rc, 2.0, ColorToken::AccentHover);
    }

    fn draw_duplex_table(&self, area: D2D_RECT_F, lan: &LanTransferViewModel) {
        use crate::ui::i18n::t;
        if theme::is_empty(area) {
            return;
        }
        let _clip = self.target.as_ref().map(|target| AxisClip::new(target, area));
        let right = area.right - 9.0;
        let state = right - (theme::width(area) * 0.24).min(104.0);
        let size = state - (theme::width(area) * 0.21).min(90.0);
        let compact = theme::width(area) < 350.0;
        let row_height = if compact { 34.0 } else { 22.0 };
        let draw_row = |y: f32, name: &str, bytes: &str, status: &str, color: ColorToken| {
            for (left, end, text, align, token) in [
                (area.left + 9.0, size - 4.0, name, TextAlign::Leading, ColorToken::TextPrimary),
                (size, state - 4.0, bytes, TextAlign::Trailing, ColorToken::TextSecondary),
                (state, right, status, TextAlign::Trailing, color),
            ] {
                let bounds = theme::rect(left, y, end, y + row_height);
                if compact {
                    self.draw_string_fit(text, FontRole::Caption, align, bounds, token, FitMode::Wrap);
                } else {
                    self.draw_string(text, FontRole::Caption, align, bounds, token, true, true);
                }
            }
        };
        let mut y = area.top + 2.0;
        for row in lan.activity.2.iter().filter(|row| row.state != LanFileState::Done) {
            if y + row_height > area.bottom { break; }
            let waiting = row.state == LanFileState::Waiting;
            let status = if waiting { t("lan.file.waiting").to_owned() }
                else { format!("{:.0}%", row.progress01 * 100.0) };
            draw_row(y, &row.name, &row.size_text, &status,
                if waiting { ColorToken::TextSecondary } else { ColorToken::Accent });
            y += row_height;
        }
        if lan.activity.2.iter().any(|row| row.state == LanFileState::Done) {
            draw_row(y, t("lan.work.finished_items"), t("lan.work.size"), t("lan.work.state"),
                ColorToken::TextSecondary);
            y += row_height;
        }
        for row in lan.activity.2.iter().filter(|row| row.state == LanFileState::Done) {
            if y + row_height > area.bottom { break; }
            draw_row(y, &row.name, &row.size_text, t("lan.file.done"), ColorToken::Success);
            y += row_height;
        }
    }

    /// Draws the live PC→PC transfer panel used while a peer is connected/accepted.
    fn draw_fluent_p2p_live_panel(
        &self,
        bounds: D2D_RECT_F,
        lan: &LanTransferViewModel,
        phase: f32,
    ) {
        if theme::is_empty(bounds) {
            return;
        }
        let h = theme::height(bounds);
        let w = theme::width(bounds);
        if !lan.activity.2.is_empty() && matches!(lan.phase, P2pPhase::Transferring | P2pPhase::Completed) {
            self.draw_duplex_table(bounds, lan);
            return;
        }
        if w < 120.0 || h < 72.0 {
            return;
        }
        let pc_w = (h * 0.34).clamp(24.0, 40.0);
        let pc_h = (pc_w * 0.78).max(18.0);
        let left_pc = theme::rect(
            bounds.left + 12.0,
            bounds.top + 7.0,
            bounds.left + 12.0 + pc_w,
            bounds.top + 7.0 + pc_h,
        );
        let right_pc = theme::rect(
            bounds.right - 12.0 - pc_w,
            bounds.top + 7.0,
            bounds.right - 12.0,
            bounds.top + 7.0 + pc_h,
        );
        let (left_name, right_name) = if lan.p2p_incoming {
            (lan.p2p_peer_name.as_str(), lan.p2p_local_name.as_str())
        } else {
            (lan.p2p_local_name.as_str(), lan.p2p_peer_name.as_str())
        };
        self.draw_fluent_pc_picture(left_pc, true);
        let arrival_t = phase.fract();
        if lan.transfer_active && arrival_t >= 0.80 {
            let pulse = ((arrival_t - 0.80) / 0.20).clamp(0.0, 1.0);
            let glow = (1.0 - (2.0 * pulse - 1.0).abs()).clamp(0.0, 1.0);
            let pad = 2.5 + glow * 3.0;
            let halo = theme::rect(
                right_pc.left - pad,
                right_pc.top - pad,
                right_pc.right + pad,
                right_pc.bottom + pad,
            );
            self.stroke_round_rect(halo, 6.0, ColorToken::Success, 1.4 + glow * 1.4);
        }
        self.draw_fluent_pc_picture(right_pc, true);
        // Endpoint names use the full half-card width, not just the icon width: the shipped build
        // clipped a long peer name to "5998629…".
        let mid_x = (bounds.left + bounds.right) * 0.5;
        self.draw_string_fit(
            left_name,
            FontRole::CaptionStrong,
            TextAlign::Center,
            theme::rect(
                bounds.left + 4.0,
                left_pc.bottom + 1.0,
                mid_x - 6.0,
                left_pc.bottom + 17.0,
            ),
            ColorToken::TextSecondary,
            FitMode::Shrink,
        );
        self.draw_string_fit(
            right_name,
            FontRole::CaptionStrong,
            TextAlign::Center,
            theme::rect(
                mid_x + 6.0,
                right_pc.bottom + 1.0,
                bounds.right - 4.0,
                right_pc.bottom + 17.0,
            ),
            ColorToken::TextSecondary,
            FitMode::Shrink,
        );

        let start_x = left_pc.right + 5.0;
        let end_x = right_pc.left - 5.0;
        let base_y = (left_pc.top + left_pc.bottom) * 0.5;
        let arc_h = (h * 0.20).clamp(8.0, 18.0);
        for step in 1..=9 {
            let t = step as f32 / 10.0;
            let dx = start_x + (end_x - start_x) * t;
            let dy = base_y - 4.0 * arc_h * t * (1.0 - t);
            let dot = theme::rect(dx - 1.2, dy - 1.2, dx + 1.2, dy + 1.2);
            self.fill_round_rect(dot, 1.2, ColorToken::TextTertiary);
        }

        // Only play the flying file/folder icon once an actual transfer is active
        // (never while merely connected and waiting for the user to drop/send files).
        if lan.transfer_active {
            let p = phase.fract();
            let progress = p;
            let x = start_x + (end_x - start_x) * progress;
            let y = base_y - 4.0 * arc_h * progress * (1.0 - progress);
            if lan.p2p_payload_is_dir {
                let folder_w = 18.0f32.min((w * 0.10).max(12.0));
                let folder_h = folder_w * 0.78;
                let folder = theme::rect(x - folder_w * 0.5, y - folder_h * 0.5, x + folder_w * 0.5, y + folder_h * 0.5);
                self.draw_detailed_folder_picture(folder, true);
            } else {
                let scale = 0.86 + 0.18 * (1.0 - (2.0 * progress - 1.0).abs());
                for (k, dt) in [(1, 0.06f32), (2, 0.12f32)] {
                    let tt = (progress - dt).max(0.0);
                    let tx = start_x + (end_x - start_x) * tt;
                    let ty = base_y - 4.0 * arc_h * tt * (1.0 - tt);
                    let r = if k == 1 { 2.0 } else { 1.3 };
                    self.fill_round_rect(
                        theme::rect(tx - r, ty - r, tx + r, ty + r),
                        r,
                        ColorToken::Accent,
                    );
                }
                self.draw_flying_document_picture(x, y, scale);
            }
        }

        let item = if lan.p2p_current_item.is_empty() {
            crate::ui::i18n::t("lan.file.waiting").to_string()
        } else {
            lan.p2p_current_item.clone()
        };
        let item_y = (bounds.bottom - 19.0).max(left_pc.bottom + 18.0);
        let icon_rc = theme::rect(bounds.left + 10.0, item_y + 2.0, bounds.left + 22.0, item_y + 15.0);
        if lan.p2p_payload_is_dir {
            self.draw_folder_glyph(icon_rc, ColorToken::Warning);
        } else {
            self.draw_file_glyph(icon_rc, ColorToken::Accent);
        }
        self.draw_string(
            &item,
            FontRole::Caption,
            TextAlign::Leading,
            theme::rect(bounds.left + 28.0, item_y, bounds.right - 10.0, item_y + 18.0),
            ColorToken::TextPrimary,
            true,
            true,
        );
    }

    /// A compact Fluent monitor icon (PC endpoint) with a screen and stand.
    fn draw_fluent_pc_picture(&self, rect: D2D_RECT_F, active: bool) {
        if theme::is_empty(rect) {
            return;
        }
        let w = theme::width(rect);
        let h = theme::height(rect);
        let body = theme::rect(rect.left, rect.top, rect.right, rect.top + h * 0.72);
        self.fill_round_rect(body, 3.0, ColorToken::SurfaceRaised);
        self.stroke_round_rect(
            body,
            3.0,
            if active { ColorToken::Accent } else { ColorToken::BorderControl },
            1.2,
        );
        let screen = theme::rect(
            body.left + 3.0,
            body.top + 3.0,
            body.right - 3.0,
            body.bottom - 3.0,
        );
        self.fill_round_rect(screen, 1.5, ColorToken::SurfaceSunken);
        let glow = theme::rect(
            screen.left + 3.0,
            screen.top + 3.0,
            screen.left + w * 0.42,
            screen.top + 5.0,
        );
        self.fill_round_rect(glow, 1.0, ColorToken::AccentSubtle);
        let stand = theme::rect(
            rect.left + w * 0.43,
            body.bottom,
            rect.left + w * 0.57,
            rect.bottom - 2.0,
        );
        self.fill_round_rect(stand, 0.8, ColorToken::TextTertiary);
        let base = theme::rect(
            rect.left + w * 0.32,
            rect.bottom - 3.0,
            rect.right - w * 0.32,
            rect.bottom,
        );
        self.fill_round_rect(base, 1.0, ColorToken::TextTertiary);
    }

    /// Draws the completed folder state: empty source folder on the left, filled destination
    /// folder with peeking document picture + crisp green check badge on the right.
    fn draw_fluent_completed_folders(&self, bounds: D2D_RECT_F) {
        let h = theme::height(bounds);
        let folder_w = (h * 0.86).clamp(24.0, 32.0);
        let folder_h = (h * 0.72).clamp(20.0, 26.0);
        let src_rc = theme::rect(bounds.left, bounds.bottom - folder_h, bounds.left + folder_w, bounds.bottom);
        let dst_rc = theme::rect(bounds.right - folder_w, bounds.bottom - folder_h, bounds.right, bounds.bottom);

        // Source folder is now EMPTY (open_peek = false); Destination folder HAS the document picture (open_peek = true)
        self.draw_detailed_folder_picture(src_rc, false);
        self.draw_detailed_folder_picture(dst_rc, true);

        // Subtle arrow line from empty source to filled destination
        let mid_y = bounds.bottom - folder_h * 0.5;
        let line_rc = theme::rect(src_rc.right + 8.0, mid_y - 0.8, dst_rc.left - 8.0, mid_y + 0.8);
        if theme::width(line_rc) > 8.0 {
            self.fill_round_rect(line_rc, 0.8, ColorToken::Success);
        }

        // Green completion check circle badge on the top-right corner of destination folder
        let bx = dst_rc.right - 2.0;
        let by = dst_rc.top + 2.0;
        let badge = theme::rect(bx - 6.0, by - 6.0, bx + 6.0, by + 6.0);
        self.fill_round_rect(badge, 6.0, ColorToken::Success);
        self.draw_string(
            "✓",
            FontRole::Micro,
            TextAlign::Center,
            badge,
            ColorToken::TextOnAccent,
            false,
            false,
        );
    }

    /// Computes geometry for Windows 11 Fluent `ContentDialog` modal overlays.
    /// Returns `(card, primary_btn, secondary_btn, extra_btn, preset_rects)`.
    /// Rect of the share-code box inside the Share Code dialog (click-to-copy hit region).
    pub fn share_code_box_rect(client: D2D_RECT_F) -> D2D_RECT_F {
        Self::pairing_code_box_rect(client, FluentModalKind::ShareCodeShow)
    }

    pub fn pairing_code_box_rect(client: D2D_RECT_F, kind: FluentModalKind) -> D2D_RECT_F {
        let (card, _, _, _, _) = Self::fluent_modal_rects(client, kind);
        if theme::is_empty(card) {
            return theme::EMPTY_RECT;
        }
        theme::rect(
            card.left + 24.0,
            card.top + 60.0,
            card.right - 24.0 - if kind == FluentModalKind::DirectCodeShow { 0.0 } else { 142.0 },
            card.top + 110.0,
        )
    }

    /// Dual QR segmented toggle rects inside the Hotspot `DirectCodeShow` modal (`0` = Wi-Fi QR,
    /// `1` = Hotspot Mobile Drop / iOS Shortcut QR). Computed separately from `presets` so
    /// `direct_pairing_layout_tests` remains intact.
    pub fn direct_qr_tab_rects(client: D2D_RECT_F) -> (D2D_RECT_F, D2D_RECT_F) {
        let (card, primary, _, _, _) = Self::fluent_modal_rects(client, FluentModalKind::DirectCodeShow);
        if theme::is_empty(card) {
            return (theme::EMPTY_RECT, theme::EMPTY_RECT);
        }
        let code_box = Self::pairing_code_box_rect(client, FluentModalKind::DirectCodeShow);
        let pad = 24.0f32;
        let body_top = code_box.bottom + 8.0;
        let body_bot = primary.top - 6.0;
        let qr_sz = (body_bot - body_top - 18.0).clamp(72.0, 108.0);
        let text_r = card.right - pad - qr_sz - 14.0;
        let tab_t = body_top;
        let tab_b = tab_t + 24.0;
        let avail_w = (text_r - (card.left + pad)).max(120.0);
        let half = ((avail_w - 6.0) * 0.5).floor();
        (
            theme::rect(card.left + pad, tab_t, card.left + pad + half, tab_b),
            theme::rect(card.left + pad + half + 6.0, tab_t, text_r, tab_b),
        )
    }

    /// Dual QR segmented toggle rects inside `PhoneWebRemote` (`0` = Web Drop QR, `1` = iPhone Shortcut QR).
    pub fn phone_remote_qr_tab_rects(client: D2D_RECT_F) -> (D2D_RECT_F, D2D_RECT_F) {
        let (card, _, _, _, _) = Self::fluent_modal_rects(client, FluentModalKind::PhoneWebRemote);
        if theme::is_empty(card) {
            return (theme::EMPTY_RECT, theme::EMPTY_RECT);
        }
        let pad = 24.0f32;
        let tab_t = card.top + 48.0;
        let tab_b = tab_t + 24.0;
        let total_w = (card.right - pad) - (card.left + pad);
        let half = ((total_w - 6.0) * 0.5).floor();
        (
            theme::rect(card.left + pad, tab_t, card.left + pad + half, tab_b),
            theme::rect(card.left + pad + half + 6.0, tab_t, card.right - pad, tab_b),
        )
    }

    pub fn fluent_modal_rects(
        client: D2D_RECT_F,
        kind: FluentModalKind,
    ) -> (D2D_RECT_F, D2D_RECT_F, D2D_RECT_F, D2D_RECT_F, [D2D_RECT_F; 6]) {
        let cw = (client.right - client.left).max(360.0);
        let _ch = (client.bottom - client.top).max(280.0);
        let (card_w, card_h) = match kind {
            // Wider than the older 540 so the full share code and the browser QR/meta columns can
            // coexist without truncating the code, plus room for live Connected Visitors.
            FluentModalKind::ShareCodeShow => (700.0f32.min(cw - 40.0), 436.0f32.min(_ch - 32.0)),
            FluentModalKind::DirectCodeShow => (560.0f32.min(cw - 40.0), 316.0),
            FluentModalKind::DirectPinEnter => (460.0f32.min(cw - 40.0), 268.0f32),
            FluentModalKind::ShareCodeEnter => (460.0f32.min(cw - 40.0), 232.0f32),
            FluentModalKind::ShareCodeDetected => (470.0f32.min(cw - 40.0), 216.0f32),
            FluentModalKind::SpeedLimit => (456.0f32.min(cw - 40.0), 268.0f32),
            FluentModalKind::About => (500.0f32.min(cw - 40.0), 348.0f32),
            FluentModalKind::LanIncomingOffer => (560.0f32.min(cw - 40.0), 430.0f32),
            FluentModalKind::ConfirmTransfer => (460.0f32.min(cw - 40.0), 210.0f32),
            FluentModalKind::ListEditor => (540.0f32.min(cw - 40.0), 420.0f32.min(_ch - 40.0)),
            FluentModalKind::SmbSharePicker => (500.0f32.min(cw - 40.0), 390.0f32.min(_ch - 40.0)),
            FluentModalKind::JobManager => (760.0f32.min(cw - 32.0), 550.0f32.min(_ch - 32.0)),
            FluentModalKind::QuickMount => (580.0f32.min(cw - 40.0), 450.0f32.min(_ch - 40.0)),
            FluentModalKind::PhoneWebRemote => (520.0f32.min(cw - 40.0), 560.0f32.min(_ch - 32.0)),
            FluentModalKind::QuickFolders => (560.0f32.min(cw - 40.0), 440.0f32.min(_ch - 40.0)),
            FluentModalKind::QuickShareQr => (460.0f32.min(cw - 40.0), 400.0f32.min(_ch - 32.0)),
            FluentModalKind::GoogleAccount => (540.0f32.min(cw - 40.0), 480.0f32.min(_ch - 32.0)),
            FluentModalKind::DiagnosticsTroubleshooter => (720.0f32.min(cw - 32.0), 540.0f32.min(_ch - 32.0)),
            FluentModalKind::ShortcutsHelp => (560.0f32.min(cw - 32.0), 440.0f32.min(_ch - 32.0)),
            FluentModalKind::None => return (theme::EMPTY_RECT, theme::EMPTY_RECT, theme::EMPTY_RECT, theme::EMPTY_RECT, [theme::EMPTY_RECT; 6]),
        };
        let cx = (client.left + client.right) * 0.5;
        let cy = (client.top + client.bottom) * 0.5;
        let card = theme::rect(cx - card_w * 0.5, cy - card_h * 0.5, cx + card_w * 0.5, cy + card_h * 0.5);

        // Windows 11 ContentDialog 50/50 equal-width footer buttons
        let footer_h = 68.0f32;
        let btn_t = card.bottom - footer_h + 18.0;
        let btn_b = card.bottom - 18.0;
        let pad = 24.0f32;
        let gap = 10.0f32;
        let half_w = ((card_w - pad * 2.0 - gap) * 0.5).max(80.0);
        let primary = theme::rect(card.left + pad, btn_t, card.left + pad + half_w, btn_b);
        let secondary = theme::rect(primary.right + gap, btn_t, card.right - pad, btn_b);

        let extra = match kind {
            FluentModalKind::ShareCodeShow => {
                theme::rect(card.right - pad - 96.0, card.top + 20.0, card.right - pad, card.top + 46.0)
            }
            FluentModalKind::DirectCodeShow => {
                theme::rect(card.right - pad - 140.0, card.top + 16.0, card.right - pad, card.top + 42.0)
            }
            FluentModalKind::ShareCodeEnter => {
                theme::rect(card.right - pad - 74.0, card.top + 96.0, card.right - pad, card.top + 130.0)
            }
            FluentModalKind::DirectPinEnter => {
                // Clickable "Remember this PC" checkbox row
                theme::rect(card.left + pad, card.top + 138.0, card.right - pad, card.top + 168.0)
            }
            FluentModalKind::LanIncomingOffer => {
                theme::rect(card.left + pad, card.bottom - 144.0, card.left + pad + 180.0, card.bottom - 116.0)
            }
            FluentModalKind::QuickMount => {
                // "Manage Sites ->" link button on top-right of header
                theme::rect(card.right - pad - 120.0, card.top + 18.0, card.right - pad, card.top + 44.0)
            }
            FluentModalKind::JobManager => {
                // "Save Job" button in top-right of header
                theme::rect(card.right - pad - 112.0, card.top + 18.0, card.right - pad, card.top + 44.0)
            }
            FluentModalKind::PhoneWebRemote => {
                // "Copy URL" button right below PIN + URL, above the Connected Devices panel
                theme::rect(card.left + pad, card.top + 286.0, card.right - pad, card.top + 316.0)
            }
            FluentModalKind::QuickFolders => {
                // "Clear Unpinned" button in top-right of header
                theme::rect(card.right - pad - 128.0, card.top + 18.0, card.right - pad, card.top + 44.0)
            }
            FluentModalKind::GoogleAccount => {
                // Top-right "Import OAuth JSON" (when signed out) or "Sign Out" (when signed in)
                theme::rect(card.right - pad - 136.0, card.top + 18.0, card.right - pad, card.top + 44.0)
            }
            FluentModalKind::DiagnosticsTroubleshooter => {
                // Top-right "Re-run Checks" button
                theme::rect(card.right - pad - 128.0, card.top + 18.0, card.right - pad, card.top + 44.0)
            }
            _ => theme::EMPTY_RECT,
        };

        let mut presets = [theme::EMPTY_RECT; 6];
        if kind == FluentModalKind::SpeedLimit {
            let py = card.top + 96.0;
            let pw = ((card_w - pad * 2.0 - 5.0 * 6.0) / 6.0).max(48.0);
            for i in 0..6 {
                let px = card.left + pad + i as f32 * (pw + 6.0);
                presets[i] = theme::rect(px, py, px + pw, py + 30.0);
            }
        } else if kind == FluentModalKind::ListEditor {
            // [0]=input, [1]=Add, [2]=Browse, [3]=Delete, [4]=Up, [5]=Down
            let iy = card.top + 60.0;
            let browse_w = 80.0f32;
            let add_w = 68.0f32;
            presets[2] = theme::rect(card.right - pad - browse_w, iy, card.right - pad, iy + 32.0);
            presets[1] = theme::rect(presets[2].left - 6.0 - add_w, iy, presets[2].left - 6.0, iy + 32.0);
            presets[0] = theme::rect(card.left + pad, iy, presets[1].left - 8.0, iy + 32.0);
            let act_x = card.right - pad - 80.0;
            let list_top = iy + 42.0;
            presets[3] = theme::rect(act_x, list_top, card.right - pad, list_top + 30.0);
            presets[4] = theme::rect(act_x, list_top + 38.0, card.right - pad, list_top + 68.0);
            presets[5] = theme::rect(act_x, list_top + 76.0, card.right - pad, list_top + 106.0);
        } else if kind == FluentModalKind::QuickMount {
            // [0]=URL bar, [1]=Protocol selector, [2]=Host, [3]=User, [4]=Pass, [5]=Saved chips strip
            let y0 = card.top + 68.0;
            let full_w = card_w - pad * 2.0;
            let half = (full_w - 10.0) * 0.5;
            presets[0] = theme::rect(card.left + pad, y0, card.right - pad, y0 + 32.0);
            let y1 = y0 + 54.0;
            presets[1] = theme::rect(card.left + pad, y1, card.left + pad + half, y1 + 32.0);
            presets[2] = theme::rect(card.left + pad + half + 10.0, y1, card.right - pad, y1 + 32.0);
            let y2 = y1 + 54.0;
            presets[3] = theme::rect(card.left + pad, y2, card.left + pad + half, y2 + 32.0);
            presets[4] = theme::rect(card.left + pad + half + 10.0, y2, card.right - pad, y2 + 32.0);
            let y3 = y2 + 54.0;
            presets[5] = theme::rect(card.left + pad, y3, card.right - pad, card.bottom - footer_h - 14.0);
        } else if kind == FluentModalKind::JobManager {
            // [0]=Name, [1]=Source, [2]=Dest, [3]=Mode cycle, [4]=Schedule HH:MM, [5]=Delete job
            let left_w = 210.0f32.min(card_w * 0.31);
            let rx = card.left + pad + left_w + 16.0;
            let rr = card.right - pad;
            let y0 = card.top + 72.0;
            presets[0] = theme::rect(rx, y0, rr, y0 + 28.0);
            presets[1] = theme::rect(rx, y0 + 48.0, (rr - 208.0).max(rx + 120.0), y0 + 76.0);
            presets[2] = theme::rect(rx, y0 + 96.0, (rr - 142.0).max(rx + 120.0), y0 + 124.0);
            presets[3] = theme::rect(rx, y0 + 144.0, rr, y0 + 172.0);
            presets[4] = theme::rect(rx, y0 + 192.0, rx + 96.0, y0 + 220.0);
            let sched_section_top = y0 + 236.0;
            presets[5] = theme::rect(
                card.left + pad,
                sched_section_top - 36.0,
                card.left + pad + left_w,
                sched_section_top - 8.0,
            );
        } else if kind == FluentModalKind::QuickFolders {
            // [0]=Daily/Frequent tab, [1]=Recent tab, [2]=Folder list area
            let tab_y = card.top + 56.0;
            let half_tab = ((card_w - pad * 2.0 - 8.0) * 0.5).max(110.0);
            presets[0] = theme::rect(card.left + pad, tab_y, card.left + pad + half_tab, tab_y + 30.0);
            presets[1] = theme::rect(presets[0].right + 8.0, tab_y, card.right - pad, tab_y + 30.0);
            presets[2] = theme::rect(card.left + pad, tab_y + 40.0, card.right - pad, card.bottom - footer_h - 12.0);
        } else if kind == FluentModalKind::ShareCodeShow {
            let py = card.bottom - 104.0;
            let bw = ((card_w - pad * 2.0 - 8.0) * 0.5).max(120.0);
            presets[0] = theme::rect(card.left + pad, py, card.left + pad + bw, py + 30.0);
            presets[1] = theme::rect(
                card.left + pad + bw + 8.0,
                py,
                card.right - pad,
                py + 30.0,
            );
            // Skip build-cache & Clipboard Portal toggle chips above Regenerate / Disconnect row
            let toggle_y = py - 34.0;
            let row_right = (card.right - pad - 134.0).max(card.left + pad + 260.0);
            let avail_w = (row_right - (card.left + pad) - 6.0).max(160.0);
            let w_skip = (avail_w * 0.54).max(90.0);
            presets[2] = theme::rect(
                card.left + pad,
                toggle_y,
                card.left + pad + w_skip,
                toggle_y + 26.0,
            );
            presets[3] = theme::rect(
                card.left + pad + w_skip + 6.0,
                toggle_y,
                row_right,
                toggle_y + 26.0,
            );
            // Connected Visitors & Peers panel between status line and toggle chips
            presets[4] = theme::rect(
                card.left + pad,
                card.top + 178.0,
                row_right,
                (toggle_y - 8.0).max(card.top + 178.0),
            );
            // Dedicated "Copy Web Link" button under the QR code & URL caption
            presets[5] = theme::rect(
                card.right - pad - 134.0,
                (card.top + 228.0).min(py - 32.0),
                card.right - pad,
                (card.top + 256.0).min(py - 4.0),
            );
        } else if kind == FluentModalKind::PhoneWebRemote {
            // Connected Devices list box between Copy URL button and footer
            presets[0] = theme::rect(
                card.left + pad,
                card.top + 344.0,
                card.right - pad,
                (card.bottom - footer_h - 12.0).max(card.top + 344.0),
            );
        } else if kind == FluentModalKind::GoogleAccount {
            // [0] = Drive files list box, [1] = Refresh Drive button
            presets[0] = theme::rect(
                card.left + pad,
                card.top + 114.0,
                card.right - pad,
                (card.bottom - footer_h - 32.0).max(card.top + 180.0),
            );
            presets[1] = theme::rect(
                card.right - pad - 118.0,
                card.top + 78.0,
                card.right - pad,
                card.top + 104.0,
            );
        }
        (card, primary, secondary, extra, presets)
    }

    /// Renders Windows 11 Fluent `ContentDialog` overlays (Share Code WAN popup, Enter Share Code,
    /// Speed Limit, and Windows-style About) over a 55% dark dim scrim with GPU scale-in animation.
    fn draw_fluent_modal(&self, layout: &Layout, model: &UiModel) {
        let Some(target) = self.target.as_ref() else {
            return;
        };
        use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
        let (card, primary_rc, secondary_rc, extra_rc, presets) =
            Self::fluent_modal_rects(layout.client, model.modal_kind);
        if theme::is_empty(card) {
            return;
        }
        let t = model.modal_anim_t.clamp(0.0, 1.0);
        let eased = 1.0 - (1.0 - t).powi(3);

        // 1. 55% dark translucent dim scrim
        let scrim = D2D1_COLOR_F { r: 0.02, g: 0.03, b: 0.04, a: 0.58 * eased };
        unsafe {
            if let Ok(br) = target.CreateSolidColorBrush(&scrim, None) {
                target.FillRectangle(&layout.client, &br);
            }
        }

        // 2. GPU scale-in (0.94x -> 1.0x) around card center
        let scale_f = if model.reduced_motion { 1.0 } else { 0.94 + 0.06 * eased };
        let cx = (card.left + card.right) * 0.5;
        let cy = (card.top + card.bottom) * 0.5;
        let _modal_xform = if scale_f < 0.999 {
            let m = Matrix3x2 {
                M11: scale_f,
                M12: 0.0,
                M21: 0.0,
                M22: scale_f,
                M31: cx * (1.0 - scale_f),
                M32: cy * (1.0 - scale_f),
            };
            Some(TransformScope::new(target, m))
        } else {
            None
        };

        // 3. Drop shadow + two-tone Windows 11 ContentDialog card + footer bar
        let shadow = theme::rect(card.left + 4.0, card.top + 8.0, card.right + 4.0, card.bottom + 12.0);
        unsafe {
            let sh_col = D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.42 };
            if let Ok(sh_br) = target.CreateSolidColorBrush(&sh_col, None) {
                let rr = windows::Win32::Graphics::Direct2D::D2D1_ROUNDED_RECT {
                    rect: shadow,
                    radiusX: 12.0,
                    radiusY: 12.0,
                };
                target.FillRoundedRectangle(&rr, &sh_br);
            }
        }
        self.fill_round_rect(card, 10.0, ColorToken::SurfaceRaised);
        let footer_top = card.bottom - 68.0;
        let footer_rc = theme::rect(card.left + 1.0, footer_top, card.right - 1.0, card.bottom - 1.0);
        self.fill_round_rect(footer_rc, 9.0, ColorToken::SurfaceSunken);
        self.fill_rect(
            theme::rect(card.left + 1.0, footer_top, card.right - 1.0, footer_top + 1.0),
            ColorToken::BorderSubtle,
        );
        self.stroke_round_rect(card, 10.0, ColorToken::BorderControl, 1.0);

        let pad = 24.0f32;
        let tf = crate::ui::i18n::tf;
        match model.modal_kind {
            FluentModalKind::DirectCodeShow => {
                let code_box = Self::pairing_code_box_rect(layout.client, model.modal_kind);
                let has_pw = model.lan.hotspot_session && !model.modal_hotspot_password.is_empty();
                let title_right = if has_pw { extra_rc.left - 8.0 } else { card.right - pad };
                self.draw_string(if model.lan.hotspot_session { crate::ui::i18n::t("direct.hotspot") } else { "Wi-Fi Direct" }, FontRole::PageTitle, TextAlign::Leading,
                    theme::rect(card.left + pad, card.top + 14.0, title_right, card.top + 52.0),
                    ColorToken::TextPrimary, true, true);
                if has_pw {
                    let pw_lbl = crate::ui::i18n::t(if model.modal_hotspot_pw_copied {
                        "direct.password_copied"
                    } else {
                        "direct.copy_password"
                    });
                    let pw_hov = model.cursor_inside && theme::contains(extra_rc, model.cursor_x, model.cursor_y);
                    self.fill_round_rect(extra_rc, theme::RADIUS_SM, if pw_hov { ColorToken::SurfaceHover } else { ColorToken::Surface });
                    self.stroke_round_rect(extra_rc, theme::RADIUS_SM, if pw_hov { ColorToken::Accent } else { ColorToken::BorderControl }, 1.0);
                    self.draw_string_fit(pw_lbl, FontRole::CaptionStrong, TextAlign::Center, extra_rc, ColorToken::TextPrimary, FitMode::Shrink);
                }
                self.fill_round_rect(code_box, theme::RADIUS_MD, ColorToken::SurfaceSunken);
                self.stroke_round_rect(code_box, theme::RADIUS_MD, ColorToken::Accent, 1.0);
                self.draw_string_fit(&model.modal_share_code, FontRole::CaptionStrong, TextAlign::Center,
                    theme::rect(code_box.left + 8.0, code_box.top, code_box.right - 8.0, code_box.bottom),
                    ColorToken::TextPrimary, FitMode::Shrink);
                let body_top = code_box.bottom + 8.0;
                let body_bot = primary_rc.top - 6.0;
                if model.lan.hotspot_session && model.modal_share_qr.is_some() {
                    let qr_sz = (body_bot - body_top - 18.0).clamp(72.0, 108.0);
                    let qr_l = card.right - pad - qr_sz;
                    let qr_t = body_top;
                    let qr_card = theme::rect(qr_l, qr_t, qr_l + qr_sz, qr_t + qr_sz);
                    let has_mobile_qr = model.modal_hotspot_mobile_qr.is_some();
                    let show_mobile_qr = has_mobile_qr && model.modal_hotspot_qr_tab == 1;
                    let active_qr = if show_mobile_qr {
                        model.modal_hotspot_mobile_qr.as_ref()
                    } else {
                        model.modal_share_qr.as_ref()
                    };
                    self.fill_round_rect_color(qr_card, theme::RADIUS_SM, theme::Color::new(0xFFFFFF, 1.0));
                    if let Some(qr) = active_qr {
                        let quiet = 6.0f32;
                        let cell = ((qr_sz - quiet * 2.0) / qr.size.max(1) as f32).floor().max(1.0);
                        let total_w = cell * qr.size as f32;
                        let ox = qr_l + (qr_sz - total_w) * 0.5;
                        let oy = qr_t + (qr_sz - total_w) * 0.5;
                        if let Some(black) = self.overlay_brush(0x000000, 1.0) {
                            for r in 0..qr.size {
                                for c in 0..qr.size {
                                    if qr.get(r, c) {
                                        let mr = theme::rect(
                                            ox + c as f32 * cell,
                                            oy + r as f32 * cell,
                                            ox + (c + 1) as f32 * cell,
                                            oy + (r + 1) as f32 * cell,
                                        );
                                        unsafe { target.FillRectangle(&mr, &black) };
                                    }
                                }
                            }
                        }
                    }
                    self.draw_string_fit(
                        crate::ui::i18n::t(if show_mobile_qr {
                            "direct.mobile_qr_caption"
                        } else {
                            "direct.wifi_qr_caption"
                        }),
                        FontRole::Micro,
                        TextAlign::Center,
                        theme::rect(qr_l - 12.0, qr_card.bottom + 2.0, card.right - pad + 4.0, body_bot + 2.0),
                        ColorToken::TextSecondary,
                        FitMode::Shrink,
                    );
                    let text_r = qr_l - 14.0;
                    let status_top = if has_mobile_qr {
                        let (t0, t1) = Self::direct_qr_tab_rects(layout.client);
                        for (idx, (tr, key)) in [
                            (t0, "direct.qr_tab.wifi"),
                            (t1, "direct.qr_tab.mobile"),
                        ]
                        .into_iter()
                        .enumerate()
                        {
                            let active = model.modal_hotspot_qr_tab as usize == idx;
                            let hov = model.cursor_inside && theme::contains(tr, model.cursor_x, model.cursor_y);
                            self.fill_round_rect(
                                tr,
                                theme::RADIUS_SM,
                                if active {
                                    ColorToken::Accent
                                } else if hov {
                                    ColorToken::SurfaceHover
                                } else {
                                    ColorToken::Surface
                                },
                            );
                            if !active {
                                self.stroke_round_rect(tr, theme::RADIUS_SM, ColorToken::BorderControl, 1.0);
                            }
                            self.draw_string_fit(
                                crate::ui::i18n::t(key),
                                FontRole::Micro,
                                TextAlign::Center,
                                tr,
                                if active { ColorToken::TextOnAccent } else { ColorToken::TextPrimary },
                                FitMode::Shrink,
                            );
                        }
                        t0.bottom + 6.0
                    } else {
                        body_top
                    };
                    let mid_y = status_top + (body_bot - status_top) * 0.56;
                    self.draw_string_fit(&model.modal_direct_status, FontRole::CaptionStrong, TextAlign::Leading,
                        theme::rect(card.left + pad, status_top, text_r, mid_y),
                        ColorToken::TextPrimary, FitMode::Wrap);
                    self.draw_string_fit(crate::ui::i18n::t("direct.hotspot_mobile_hint"), FontRole::Micro, TextAlign::Leading,
                        theme::rect(card.left + pad, mid_y + 2.0, text_r, body_bot),
                        ColorToken::TextSecondary, FitMode::Wrap);
                } else {
                    self.draw_string_fit(&model.modal_direct_status, FontRole::Caption, TextAlign::Leading,
                        theme::rect(card.left + pad, body_top, card.right - pad, body_bot),
                        ColorToken::TextSecondary, FitMode::Wrap);
                }
                for (index, (rect, label, kind)) in [
                    (primary_rc, tf(if model.modal_share_copied { "modal.copied" } else { "modal.copy_code" }), ButtonKind::Primary),
                    (secondary_rc, tf("modal.stop_share"), ButtonKind::Danger),
                ].into_iter().enumerate() {
                    let enabled = index != 0 || !model.modal_share_code.is_empty();
                    self.draw_button(rect, label, kind, if enabled { UiState::Rest } else { UiState::Disabled },
                        model.modal_focused_btn == index, enabled, false);
                }
            }
            FluentModalKind::ShareCodeShow => {
                self.draw_string(
                    tf("fluent.share_code_wan"),
                    FontRole::PageTitle,
                    TextAlign::Leading,
                    theme::rect(card.left + pad, card.top + 18.0, extra_rc.left - 8.0, card.top + 48.0),
                    ColorToken::TextPrimary,
                    true,
                    false,
                );
                // Top-right Stop Sharing button
                self.fill_round_rect(extra_rc, theme::RADIUS_SM, ColorToken::Surface);
                self.stroke_round_rect(extra_rc, theme::RADIUS_SM, ColorToken::Danger, 1.0);
                self.draw_string(
                    tf("modal.stop_share"),
                    FontRole::CaptionStrong,
                    TextAlign::Center,
                    extra_rc,
                    ColorToken::Danger,
                    false,
                    false,
                );
                // Browser QR column (always reserved so the code box/status never jump when the
                // relay becomes ready and the QR appears).
                let qr_col_w = 142.0f32;
                let content_right = card.right - pad - qr_col_w;
                let qr_card = theme::rect(
                    card.right - pad - 134.0,
                    card.top + 56.0,
                    card.right - pad,
                    card.top + 190.0,
                );

                // Large full Share Code box. The label shrinks through the type scale instead of
                // being hard-clipped, and a dedicated right gutter holds the copy glyph so the two
                // never overlap (the shipped build drew the code under the icon).
                let code_box = theme::rect(card.left + pad, card.top + 60.0, content_right, card.top + 110.0);
                self.fill_round_rect(code_box, 8.0, ColorToken::SurfaceSunken);
                self.stroke_round_rect(code_box, 8.0, ColorToken::Accent, 1.4);
                let copy_gutter = 34.0f32;
                let code_text_rc = theme::rect(
                    code_box.left + 10.0,
                    code_box.top,
                    code_box.right - copy_gutter,
                    code_box.bottom,
                );
                self.draw_string_fit(
                    &model.modal_share_code,
                    FontRole::BodyStrong,
                    TextAlign::Center,
                    code_text_rc,
                    ColorToken::Accent,
                    FitMode::Shrink,
                );
                // Copy glyph inside the code box: clicking anywhere on the box copies (the
                // dedicated footer Copy button was removed; copy is automatic on open).
                let glyph = theme::rect(
                    code_box.right - copy_gutter + 6.0,
                    (code_box.top + code_box.bottom) * 0.5 - 8.0,
                    code_box.right - 10.0,
                    (code_box.top + code_box.bottom) * 0.5 + 8.0,
                );
                self.draw_copy_glyph(glyph, ColorToken::Accent);
                if model.modal_share_copied {
                    self.draw_string(
                        crate::ui::i18n::tf("modal.copied"),
                        FontRole::Micro,
                        TextAlign::Trailing,
                        theme::rect(
                            code_box.left + 6.0,
                            code_box.bottom + 1.0,
                            code_box.right - 6.0,
                            code_box.bottom + 16.0,
                        ),
                        ColorToken::Success,
                        false,
                        false,
                    );
                }
                // Transport metadata & live status (including the 180 s auto-close countdown).
                self.draw_string(
                    &model.modal_share_meta,
                    FontRole::Caption,
                    TextAlign::Leading,
                    theme::rect(card.left + pad, card.top + 118.0, content_right, card.top + 142.0),
                    ColorToken::TextSecondary,
                    true,
                    false,
                );
                self.draw_string(
                    &model.modal_share_status,
                    FontRole::Caption,
                    TextAlign::Leading,
                    theme::rect(card.left + pad, card.top + 144.0, content_right, card.top + 166.0),
                    ColorToken::Success,
                    true,
                    false,
                );

                // Connected Visitors & Peers live panel (presets[4])
                let vis_rc = presets[4];
                if !theme::is_empty(vis_rc) {
                    let hdr_txt = format!(
                        "{} ({})",
                        crate::ui::i18n::t("share.connected_visitors"),
                        model.modal_share_visitors.len()
                    );
                    self.draw_string(
                        &hdr_txt,
                        FontRole::Micro,
                        TextAlign::Leading,
                        theme::rect(vis_rc.left, vis_rc.top - 16.0, vis_rc.right, vis_rc.top - 1.0),
                        ColorToken::TextSecondary,
                        true,
                        false,
                    );
                    self.fill_round_rect(vis_rc, theme::RADIUS_SM, ColorToken::SurfaceSunken);
                    self.stroke_round_rect(vis_rc, theme::RADIUS_SM, ColorToken::BorderSubtle, 1.0);
                    if model.modal_share_visitors.is_empty() {
                        self.draw_string(
                            crate::ui::i18n::t("share.no_visitors"),
                            FontRole::Caption,
                            TextAlign::Center,
                            vis_rc,
                            ColorToken::TextSecondary,
                            true,
                            false,
                        );
                    } else {
                        let row_h = 28.0f32;
                        let max_rows = ((theme::height(vis_rc) - 6.0) / row_h).floor().max(1.0) as usize;
                        for (i, v) in model.modal_share_visitors.iter().take(max_rows).enumerate() {
                            let ry = vis_rc.top + 3.0 + i as f32 * row_h;
                            let block_rc = theme::rect(vis_rc.right - 74.0, ry + 2.0, vis_rc.right - 6.0, ry + row_h - 4.0);
                            let kick_rc = theme::rect(block_rc.left - 78.0, ry + 2.0, block_rc.left - 6.0, ry + row_h - 4.0);
                            let status_s = if v.blocked {
                                crate::ui::i18n::t("phone_remote.blocked_badge").to_owned()
                            } else {
                                match &v.state {
                                    crate::net_transfer::http_fallback::ShareVisitorState::Viewing => {
                                        crate::ui::i18n::t("share.visitor_viewing").to_owned()
                                    }
                                    crate::net_transfer::http_fallback::ShareVisitorState::Downloading(f) => {
                                        format!("{}: {}", crate::ui::i18n::t("share.visitor_downloading"), f)
                                    }
                                    crate::net_transfer::http_fallback::ShareVisitorState::Completed(f) => {
                                        format!("{}: {}", crate::ui::i18n::t("share.visitor_completed"), f)
                                    }
                                    crate::net_transfer::http_fallback::ShareVisitorState::P2pPeer => {
                                        crate::ui::i18n::t("share.visitor_p2p").to_owned()
                                    }
                                }
                            };
                            let label = format!("{} · {} ({}) — {}", v.device, v.browser, v.ip, status_s);
                            self.draw_string(
                                &label,
                                FontRole::Caption,
                                TextAlign::Leading,
                                theme::rect(vis_rc.left + 8.0, ry, kick_rc.left - 6.0, ry + row_h - 2.0),
                                if v.blocked { ColorToken::Danger } else { ColorToken::TextPrimary },
                                true,
                                false,
                            );
                            let kick_hov = model.cursor_inside && theme::contains(kick_rc, model.cursor_x, model.cursor_y);
                            self.fill_round_rect(kick_rc, 4.0, if kick_hov { ColorToken::SurfaceHover } else { ColorToken::Surface });
                            self.stroke_round_rect(kick_rc, 4.0, if kick_hov { ColorToken::Accent } else { ColorToken::BorderControl }, 1.0);
                            self.draw_string(
                                crate::ui::i18n::t("phone_remote.disconnect"),
                                FontRole::Micro,
                                TextAlign::Center,
                                kick_rc,
                                ColorToken::TextPrimary,
                                false,
                                true,
                            );
                            let blk_hov = model.cursor_inside && theme::contains(block_rc, model.cursor_x, model.cursor_y);
                            self.fill_round_rect(
                                block_rc,
                                4.0,
                                if blk_hov { ColorToken::SurfaceHover } else { ColorToken::Surface },
                            );
                            self.stroke_round_rect(
                                block_rc,
                                4.0,
                                if blk_hov { ColorToken::Danger } else { ColorToken::BorderControl },
                                1.0,
                            );
                            self.draw_string(
                                crate::ui::i18n::t(if v.blocked { "phone_remote.unblock" } else { "phone_remote.block" }),
                                FontRole::Micro,
                                TextAlign::Center,
                                block_rc,
                                if v.blocked { ColorToken::Accent } else { ColorToken::Danger },
                                false,
                                true,
                            );
                        }
                    }
                }

                // Direct2D QR Code card for zero-install phone/Mac browser downloads.
                // Only a browser-reachable URL is ever encoded; a private/LAN URL is captioned
                // honestly and an unavailable URL shows the reason instead of a dead QR.
                if let Some(qr) = model.modal_share_qr.as_ref() {
                    let qr_area = theme::width(qr_card);
                    let (cell, quiet) =
                        crate::net_transfer::http_fallback::qr_cell_and_quiet(qr_area, qr.size);
                    let code_w = cell * qr.size as f32;
                    let total_w = code_w + quiet * 2.0;
                    let ox = qr_card.left + ((qr_area - total_w) * 0.5).max(0.0) + quiet;
                    let oy = qr_card.top + ((theme::height(qr_card) - total_w) * 0.5).max(0.0) + quiet;
                    unsafe {
                        let white = D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };
                        let black = D2D1_COLOR_F { r: 0.05, g: 0.06, b: 0.08, a: 1.0 };
                        if let (Ok(w_br), Ok(b_br)) = (
                            target.CreateSolidColorBrush(&white, None),
                            target.CreateSolidColorBrush(&black, None),
                        ) {
                            let rr = windows::Win32::Graphics::Direct2D::D2D1_ROUNDED_RECT {
                                rect: qr_card,
                                radiusX: 8.0,
                                radiusY: 8.0,
                            };
                            target.FillRoundedRectangle(&rr, &w_br);
                            for y in 0..qr.size {
                                for x in 0..qr.size {
                                    if qr.get(x, y) {
                                        let r = theme::rect(
                                            ox + x as f32 * cell,
                                            oy + y as f32 * cell,
                                            ox + (x + 1) as f32 * cell,
                                            oy + (y + 1) as f32 * cell,
                                        );
                                        target.FillRectangle(&r, &b_br);
                                    }
                                }
                            }
                        }
                    }
                    self.draw_string(
                        if model.modal_share_url_private {
                            tf("share.qr_private_only")
                        } else {
                            tf("share.qr_scan_hint")
                        },
                        FontRole::Caption,
                        TextAlign::Center,
                        theme::rect(
                            qr_card.left - 4.0,
                            qr_card.bottom + 2.0,
                            qr_card.right + 4.0,
                            qr_card.bottom + 18.0,
                        ),
                        ColorToken::TextSecondary,
                        true,
                        false,
                    );
                    // The exact URL is shown so the user can read/type it when scanning fails.
                    // A long trycloudflare host is middle-ellipsized instead of hard-clipped.
                    let url_caption = if model.modal_share_url.chars().count() > 34 {
                        crate::ui::text_fit::ellipsize_middle(&model.modal_share_url, 34)
                    } else {
                        model.modal_share_url.clone()
                    };
                    self.draw_string(
                        &url_caption,
                        FontRole::Caption,
                        TextAlign::Center,
                        theme::rect(
                            qr_card.left - 10.0,
                            qr_card.bottom + 18.0,
                            qr_card.right + 10.0,
                            qr_card.bottom + 34.0,
                        ),
                        ColorToken::TextTertiary,
                        true,
                        true,
                    );
                } else {
                    let hint_pal = self.lan_palette();
                    self.draw_string_wrapped_color(
                        tf("share.web_link_preparing"),
                        FontRole::Caption,
                        TextAlign::Center,
                        theme::rect(
                            qr_card.left,
                            qr_card.top + 20.0,
                            qr_card.right,
                            qr_card.bottom,
                        ),
                        hint_pal.text_secondary,
                        1.4,
                        true,
                    );
                }
                // Dedicated "Copy Web Link" button right under the QR code
                if !theme::is_empty(presets[5]) {
                    let has_url = !model.modal_share_url.is_empty();
                    let btn_lbl = if model.modal_share_url_copied {
                        tf("modal.copied")
                    } else if has_url {
                        tf("share.copy_web_link")
                    } else {
                        tf("share.web_link_preparing")
                    };
                    self.fill_round_rect(
                        presets[5],
                        theme::RADIUS_SM,
                        if has_url {
                            ColorToken::Surface
                        } else {
                            ColorToken::SurfaceSunken
                        },
                    );
                    self.stroke_round_rect(
                        presets[5],
                        theme::RADIUS_SM,
                        if model.modal_share_url_copied {
                            ColorToken::Success
                        } else if has_url {
                            ColorToken::Accent
                        } else {
                            ColorToken::BorderSubtle
                        },
                        1.0,
                    );
                    self.draw_string(
                        btn_lbl,
                        FontRole::Micro,
                        TextAlign::Center,
                        presets[5],
                        if model.modal_share_url_copied {
                            ColorToken::Success
                        } else if has_url {
                            ColorToken::TextPrimary
                        } else {
                            ColorToken::TextSecondary
                        },
                        true,
                        false,
                    );
                }

                // Skip Build Cache (presets[2]) & Clipboard Portal Sync (presets[3]) toggle pills
                for (rect, enabled, key) in [
                    (presets[2], model.modal_share_skip_cache, "share.skip_build_cache"),
                    (presets[3], model.modal_share_clipboard_sync, "share.clipboard_sync"),
                ] {
                    if !theme::is_empty(rect) {
                        let bg = if enabled {
                            ColorToken::AccentSubtle
                        } else {
                            ColorToken::Surface
                        };
                        let border = if enabled {
                            ColorToken::Accent
                        } else {
                            ColorToken::BorderControl
                        };
                        self.fill_round_rect(rect, theme::RADIUS_SM, bg);
                        self.stroke_round_rect(rect, theme::RADIUS_SM, border, 1.0);
                        let label = format!("{} {}", if enabled { "☑" } else { "☐" }, tf(key));
                        self.draw_string(
                            &label,
                            FontRole::Caption,
                            TextAlign::Leading,
                            theme::rect(rect.left + 8.0, rect.top, rect.right - 6.0, rect.bottom),
                            ColorToken::TextPrimary,
                            true,
                            false,
                        );
                    }
                }
                for (i, key) in ["share.regenerate_code", "share.disconnect_peer"]
                    .iter()
                    .enumerate()
                {
                    if theme::is_empty(presets[i]) {
                        continue;
                    }
                    self.fill_round_rect(presets[i], theme::RADIUS_SM, ColorToken::Surface);
                    self.stroke_round_rect(
                        presets[i],
                        theme::RADIUS_SM,
                        ColorToken::BorderControl,
                        1.0,
                    );
                    self.draw_string(
                        tf(key),
                        FontRole::CaptionStrong,
                        TextAlign::Center,
                        presets[i],
                        ColorToken::TextPrimary,
                        false,
                        false,
                    );
                }
                // Footer 50/50 buttons: Close + Keep sharing in background. Copying is automatic
                // on open and a click on the code box copies again (no explicit Copy button).
                self.fill_round_rect(primary_rc, theme::RADIUS_SM, ColorToken::Accent);
                self.draw_string(
                    tf("modal.close"),
                    FontRole::BodyStrong,
                    TextAlign::Center,
                    primary_rc,
                    ColorToken::TextOnAccent,
                    false,
                    false,
                );
                self.fill_round_rect(secondary_rc, theme::RADIUS_SM, ColorToken::Surface);
                self.stroke_round_rect(secondary_rc, theme::RADIUS_SM, ColorToken::BorderControl, 1.0);
                self.draw_string(
                    tf("modal.keep_open"),
                    FontRole::Body,
                    TextAlign::Center,
                    secondary_rc,
                    ColorToken::TextPrimary,
                    false,
                    false,
                );
            }
            FluentModalKind::DirectPinEnter => {
                let title = if model.modal_direct_pin_peer.is_empty() {
                    "Enter 6-Digit PIN".to_owned()
                } else {
                    format!("Connect to {}", model.modal_direct_pin_peer)
                };
                self.draw_string(
                    &title,
                    FontRole::PageTitle,
                    TextAlign::Leading,
                    theme::rect(card.left + pad, card.top + 20.0, card.right - pad, card.top + 52.0),
                    ColorToken::TextPrimary,
                    true,
                    false,
                );
                self.draw_string(
                    "Enter the 6-digit PIN shown on the other PC (e.g. 482 917)",
                    FontRole::Caption,
                    TextAlign::Leading,
                    theme::rect(card.left + pad, card.top + 58.0, card.right - pad, card.top + 82.0),
                    ColorToken::TextSecondary,
                    true,
                    false,
                );
                let input_rc = theme::rect(card.left + pad, card.top + 92.0, card.right - pad, card.top + 128.0);
                self.fill_round_rect(input_rc, 6.0, ColorToken::SurfaceSunken);
                self.stroke_round_rect(input_rc, 6.0, ColorToken::Accent, 1.4);
                let display = if model.modal_input_text.is_empty() {
                    "000 000"
                } else {
                    model.modal_input_text.as_str()
                };
                self.draw_string(
                    display,
                    FontRole::Subtitle,
                    TextAlign::Center,
                    input_rc,
                    if model.modal_input_text.is_empty() {
                        ColorToken::TextTertiary
                    } else {
                        ColorToken::TextPrimary
                    },
                    true,
                    false,
                );
                let box_rc = theme::rect(extra_rc.left, extra_rc.top + 5.0, extra_rc.left + 18.0, extra_rc.top + 23.0);
                if model.modal_direct_pin_remember {
                    self.fill_round_rect(box_rc, 4.0, ColorToken::Accent);
                    self.draw_string("✓", FontRole::CaptionStrong, TextAlign::Center, box_rc, ColorToken::TextOnAccent, false, false);
                } else {
                    self.fill_round_rect(box_rc, 4.0, ColorToken::SurfaceSunken);
                    self.stroke_round_rect(box_rc, 4.0, ColorToken::BorderControl, 1.2);
                }
                self.draw_string(
                    "Remember this PC (skip PIN next time)",
                    FontRole::Body,
                    TextAlign::Leading,
                    theme::rect(box_rc.right + 10.0, extra_rc.top, extra_rc.right, extra_rc.bottom),
                    ColorToken::TextPrimary,
                    true,
                    false,
                );
                if !model.modal_input_error.is_empty() {
                    self.draw_string(
                        &model.modal_input_error,
                        FontRole::Caption,
                        TextAlign::Leading,
                        theme::rect(card.left + pad, extra_rc.bottom + 4.0, card.right - pad, primary_rc.top - 4.0),
                        ColorToken::Danger,
                        true,
                        true,
                    );
                }
                self.draw_button(
                    primary_rc,
                    tf("modal.connect"),
                    ButtonKind::Primary,
                    UiState::Rest,
                    model.modal_focused_btn == 0,
                    true,
                    false,
                );
                self.draw_button(
                    secondary_rc,
                    tf("modal.cancel"),
                    ButtonKind::Secondary,
                    UiState::Rest,
                    model.modal_focused_btn == 1,
                    true,
                    false,
                );
            }
            FluentModalKind::ShareCodeEnter => {
                self.draw_string(
                    tf("fluent.enter_share_code"),
                    FontRole::PageTitle,
                    TextAlign::Leading,
                    theme::rect(card.left + pad, card.top + 20.0, card.right - pad, card.top + 52.0),
                    ColorToken::TextPrimary,
                    true,
                    false,
                );
                self.draw_string(
                    "COPY-XXXX-XXXX-...",
                    FontRole::Caption,
                    TextAlign::Leading,
                    theme::rect(card.left + pad, card.top + 60.0, card.right - pad, card.top + 84.0),
                    ColorToken::TextSecondary,
                    false,
                    false,
                );
                let input_rc = theme::rect(card.left + pad, card.top + 96.0, extra_rc.left - 8.0, card.top + 130.0);
                self.fill_round_rect(input_rc, 6.0, ColorToken::SurfaceSunken);
                self.stroke_round_rect(input_rc, 6.0, ColorToken::Accent, 1.2);
                let display = if model.modal_input_text.is_empty() {
                    "COPY-..."
                } else {
                    model.modal_input_text.as_str()
                };
                self.draw_string(
                    display,
                    FontRole::Body,
                    TextAlign::Leading,
                    theme::rect(input_rc.left + 10.0, input_rc.top, input_rc.right - 8.0, input_rc.bottom),
                    if model.modal_input_text.is_empty() { ColorToken::TextTertiary } else { ColorToken::TextPrimary },
                    true,
                    false,
                );
                if !model.modal_input_error.is_empty() {
                    self.draw_string(
                        &model.modal_input_error,
                        FontRole::Caption,
                        TextAlign::Leading,
                        theme::rect(
                            card.left + pad,
                            card.top + 136.0,
                            card.right - pad,
                            card.top + 162.0,
                        ),
                        ColorToken::Danger,
                        true,
                        true,
                    );
                }
                self.fill_round_rect(extra_rc, theme::RADIUS_SM, ColorToken::Surface);
                self.stroke_round_rect(extra_rc, theme::RADIUS_SM, ColorToken::BorderControl, 1.0);
                self.draw_string(
                    tf("modal.paste"),
                    FontRole::CaptionStrong,
                    TextAlign::Center,
                    extra_rc,
                    ColorToken::TextPrimary,
                    false,
                    false,
                );
                // Footer 50/50 buttons
                self.fill_round_rect(primary_rc, theme::RADIUS_SM, ColorToken::Accent);
                self.draw_string(
                    tf("modal.connect_receive"),
                    FontRole::BodyStrong,
                    TextAlign::Center,
                    primary_rc,
                    ColorToken::TextOnAccent,
                    false,
                    false,
                );
                self.fill_round_rect(secondary_rc, theme::RADIUS_SM, ColorToken::Surface);
                self.stroke_round_rect(secondary_rc, theme::RADIUS_SM, ColorToken::BorderControl, 1.0);
                self.draw_string(
                    tf("modal.cancel"),
                    FontRole::Body,
                    TextAlign::Center,
                    secondary_rc,
                    ColorToken::TextPrimary,
                    false,
                    false,
                );
            }
            FluentModalKind::ShareCodeDetected => {
                self.draw_string(
                    tf("share.detected.title"),
                    FontRole::PageTitle,
                    TextAlign::Leading,
                    theme::rect(card.left + pad, card.top + 18.0, card.right - pad, card.top + 48.0),
                    ColorToken::TextPrimary,
                    true,
                    false,
                );
                self.draw_string_fit(
                    tf("share.detected.body"),
                    FontRole::Caption,
                    TextAlign::Leading,
                    theme::rect(card.left + pad, card.top + 50.0, card.right - pad, card.top + 86.0),
                    ColorToken::TextSecondary,
                    FitMode::Wrap,
                );
                let code_box = theme::rect(
                    card.left + pad,
                    card.top + 90.0,
                    card.right - pad,
                    card.top + 130.0,
                );
                self.fill_round_rect(code_box, 8.0, ColorToken::SurfaceSunken);
                self.stroke_round_rect(code_box, 8.0, ColorToken::Accent, 1.2);
                self.draw_string_fit(
                    &model.modal_input_text,
                    FontRole::BodyStrong,
                    TextAlign::Center,
                    code_box,
                    ColorToken::Accent,
                    FitMode::Shrink,
                );
                // Footer: Connect (primary) / Ignore (secondary).
                self.fill_round_rect(primary_rc, theme::RADIUS_SM, ColorToken::Accent);
                self.draw_string(
                    tf("modal.connect_receive"),
                    FontRole::BodyStrong,
                    TextAlign::Center,
                    primary_rc,
                    ColorToken::TextOnAccent,
                    false,
                    false,
                );
                self.fill_round_rect(secondary_rc, theme::RADIUS_SM, ColorToken::Surface);
                self.stroke_round_rect(
                    secondary_rc,
                    theme::RADIUS_SM,
                    ColorToken::BorderControl,
                    1.0,
                );
                self.draw_string(
                    tf("share.detected.ignore"),
                    FontRole::Body,
                    TextAlign::Center,
                    secondary_rc,
                    ColorToken::TextPrimary,
                    false,
                    false,
                );
            }
            FluentModalKind::SpeedLimit => {
                self.draw_string(
                    tf("modal.speed.title"),
                    FontRole::PageTitle,
                    TextAlign::Leading,
                    theme::rect(card.left + pad, card.top + 20.0, card.right - pad, card.top + 50.0),
                    ColorToken::TextPrimary,
                    true,
                    false,
                );
                self.draw_string(
                    tf("modal.speed.subtitle"),
                    FontRole::Caption,
                    TextAlign::Leading,
                    theme::rect(card.left + pad, card.top + 56.0, card.right - pad, card.top + 82.0),
                    ColorToken::TextSecondary,
                    true,
                    false,
                );
                let preset_vals: [u32; 6] = [0, 10, 25, 50, 100, 250];
                for (i, &val) in preset_vals.iter().enumerate() {
                    let active = model.modal_speed_mb == val;
                    self.fill_round_rect(
                        presets[i],
                        6.0,
                        if active { ColorToken::Accent } else { ColorToken::Surface },
                    );
                    if !active {
                        self.stroke_round_rect(presets[i], 6.0, ColorToken::BorderControl, 1.0);
                    }
                    let lbl = if val == 0 {
                        tf("modal.speed.unlimited").to_string()
                    } else {
                        format!("{val}")
                    };
                    self.draw_string(
                        &lbl,
                        FontRole::CaptionStrong,
                        TextAlign::Center,
                        presets[i],
                        if active { ColorToken::TextOnAccent } else { ColorToken::TextPrimary },
                        false,
                        false,
                    );
                }
                let custom_box = theme::rect(card.left + pad, card.top + 140.0, card.right - pad, card.top + 178.0);
                self.fill_round_rect(custom_box, 6.0, ColorToken::SurfaceSunken);
                self.stroke_round_rect(custom_box, 6.0, ColorToken::Accent, 1.2);
                let val_str = if model.modal_input_text.is_empty() {
                    if model.modal_speed_mb == 0 {
                        format!("0 ({})", tf("modal.speed.unlimited"))
                    } else {
                        format!("{} MB/s", model.modal_speed_mb)
                    }
                } else {
                    format!("{} MB/s", model.modal_input_text)
                };
                self.draw_string(
                    &val_str,
                    FontRole::BodyStrong,
                    TextAlign::Leading,
                    theme::rect(custom_box.left + 12.0, custom_box.top, custom_box.right - 12.0, custom_box.bottom),
                    ColorToken::TextPrimary,
                    false,
                    false,
                );
                // Footer 50/50 buttons
                self.fill_round_rect(primary_rc, theme::RADIUS_SM, ColorToken::Accent);
                self.draw_string(
                    tf("modal.apply"),
                    FontRole::BodyStrong,
                    TextAlign::Center,
                    primary_rc,
                    ColorToken::TextOnAccent,
                    false,
                    false,
                );
                self.fill_round_rect(secondary_rc, theme::RADIUS_SM, ColorToken::Surface);
                self.stroke_round_rect(secondary_rc, theme::RADIUS_SM, ColorToken::BorderControl, 1.0);
                self.draw_string(
                    tf("modal.cancel"),
                    FontRole::Body,
                    TextAlign::Center,
                    secondary_rc,
                    ColorToken::TextPrimary,
                    false,
                    false,
                );
            }
            FluentModalKind::LanIncomingOffer => {
                self.draw_string(
                    tf("lan.offer.title"),
                    FontRole::PageTitle,
                    TextAlign::Leading,
                    theme::rect(card.left + pad, card.top + 18.0, card.right - pad, card.top + 50.0),
                    ColorToken::TextPrimary,
                    true,
                    false,
                );
                let from = format!(
                    "{} · {}",
                    model.modal_offer_sender, model.modal_offer_ip
                );
                self.draw_string(
                    &from,
                    FontRole::Body,
                    TextAlign::Leading,
                    theme::rect(card.left + pad, card.top + 62.0, card.right - pad, card.top + 86.0),
                    ColorToken::TextSecondary,
                    true,
                    true,
                );
                let meta = format!(
                    "{} · {} · PIN [ {} ]",
                    model.modal_offer_count,
                    crate::core::browser::format_bytes(model.modal_offer_bytes),
                    model.modal_offer_pin
                );
                self.draw_string(
                    &meta,
                    FontRole::CaptionStrong,
                    TextAlign::Leading,
                    theme::rect(card.left + pad, card.top + 92.0, card.right - pad, card.top + 114.0),
                    ColorToken::Accent,
                    true,
                    false,
                );
                let list = theme::rect(
                    card.left + pad,
                    card.top + 126.0,
                    card.right - pad,
                    footer_top - 116.0,
                );
                self.fill_round_rect(list, theme::RADIUS_SM, ColorToken::SurfaceSunken);
                self.stroke_round_rect(list, theme::RADIUS_SM, ColorToken::BorderSubtle, 1.0);
                let max_rows = ((theme::height(list) - 8.0) / 24.0).floor().max(1.0) as usize;
                for (i, (name, size)) in model.modal_offer_files.iter().take(max_rows).enumerate() {
                    let ry = list.top + 4.0 + i as f32 * 24.0;
                    self.draw_string(
                        name,
                        FontRole::Body,
                        TextAlign::Leading,
                        theme::rect(list.left + 10.0, ry, list.right - 90.0, ry + 22.0),
                        ColorToken::TextPrimary,
                        true,
                        true,
                    );
                    self.draw_string(
                        size,
                        FontRole::Caption,
                        TextAlign::Trailing,
                        theme::rect(list.right - 86.0, ry, list.right - 10.0, ry + 22.0),
                        ColorToken::TextSecondary,
                        true,
                        false,
                    );
                }
                let dir = format!(
                    "{} {}",
                    tf("lan.recv_folder"),
                    model.modal_offer_dir
                );
                self.draw_string(
                    &dir,
                    FontRole::Caption,
                    TextAlign::Leading,
                    theme::rect(card.left + pad, footer_top - 100.0, card.right - pad, footer_top - 78.0),
                    ColorToken::TextSecondary,
                    true,
                    true,
                );
                self.fill_round_rect(extra_rc, theme::RADIUS_SM, ColorToken::Surface);
                self.stroke_round_rect(extra_rc, theme::RADIUS_SM, ColorToken::BorderControl, 1.0);
                self.draw_string(
                    tf("lan.offer.trust"),
                    FontRole::CaptionStrong,
                    TextAlign::Center,
                    extra_rc,
                    ColorToken::TextPrimary,
                    false,
                    false,
                );
                self.fill_round_rect(primary_rc, theme::RADIUS_SM, ColorToken::Accent);
                self.draw_string(
                    tf("lan.offer.accept"),
                    FontRole::BodyStrong,
                    TextAlign::Center,
                    primary_rc,
                    ColorToken::TextOnAccent,
                    false,
                    false,
                );
                self.fill_round_rect(secondary_rc, theme::RADIUS_SM, ColorToken::Surface);
                self.stroke_round_rect(secondary_rc, theme::RADIUS_SM, ColorToken::BorderControl, 1.0);
                self.draw_string(
                    tf("lan.offer.decline"),
                    FontRole::Body,
                    TextAlign::Center,
                    secondary_rc,
                    ColorToken::TextPrimary,
                    false,
                    false,
                );
            }
            FluentModalKind::About => {
                // Windows 11 winver / Settings -> About style header
                let icon_box = theme::rect(card.left + pad, card.top + 22.0, card.left + pad + 44.0, card.top + 66.0);
                self.fill_round_rect(icon_box, 10.0, ColorToken::Accent);
                self.draw_string(
                    "SC",
                    FontRole::BodyStrong,
                    TextAlign::Center,
                    icon_box,
                    ColorToken::TextOnAccent,
                    false,
                    false,
                );
                self.draw_string(
                    &model.app_title,
                    FontRole::PageTitle,
                    TextAlign::Leading,
                    theme::rect(icon_box.right + 14.0, card.top + 20.0, card.right - pad, card.top + 48.0),
                    ColorToken::TextPrimary,
                    true,
                    false,
                );
                self.draw_string(
                    "Fast, Native Direct2D File Transfer Engine for Windows",
                    FontRole::Caption,
                    TextAlign::Leading,
                    theme::rect(icon_box.right + 14.0, card.top + 48.0, card.right - pad, card.top + 68.0),
                    ColorToken::TextSecondary,
                    true,
                    false,
                );
                // Accent divider bar (Windows winver signature bar)
                self.fill_rect(
                    theme::rect(card.left + pad, card.top + 80.0, card.right - pad, card.top + 82.0),
                    ColorToken::Accent,
                );
                // Structured specification rows (Windows 11 Settings -> System -> About style)
                let mut ry = card.top + 96.0;
                for (k, v) in &model.modal_about_specs {
                    if ry + 26.0 > footer_top - 8.0 {
                        break;
                    }
                    self.draw_string(
                        k,
                        FontRole::CaptionStrong,
                        TextAlign::Leading,
                        theme::rect(card.left + pad, ry, card.left + pad + 120.0, ry + 24.0),
                        ColorToken::TextSecondary,
                        true,
                        false,
                    );
                    self.draw_string(
                        v,
                        FontRole::Caption,
                        TextAlign::Leading,
                        theme::rect(card.left + pad + 126.0, ry, card.right - pad, ry + 24.0),
                        ColorToken::TextPrimary,
                        true,
                        false,
                    );
                    ry += 28.0;
                }
                // Footer 50/50 buttons: Copy Specs + OK
                self.fill_round_rect(primary_rc, theme::RADIUS_SM, ColorToken::Surface);
                self.stroke_round_rect(primary_rc, theme::RADIUS_SM, ColorToken::BorderControl, 1.0);
                self.draw_string(
                    tf(if model.modal_about_copied { "modal.copied" } else { "about.copy_specs" }),
                    FontRole::Body,
                    TextAlign::Center,
                    primary_rc,
                    ColorToken::TextPrimary,
                    false,
                    false,
                );
                self.fill_round_rect(secondary_rc, theme::RADIUS_SM, ColorToken::Accent);
                self.draw_string(
                    tf("modal.ok"),
                    FontRole::BodyStrong,
                    TextAlign::Center,
                    secondary_rc,
                    ColorToken::TextOnAccent,
                    false,
                    false,
                );
            }
            FluentModalKind::ConfirmTransfer => {
                self.draw_string(
                    tf("modal.confirm_transfer.title"),
                    FontRole::Title,
                    TextAlign::Leading,
                    theme::rect(card.left + pad, card.top + 20.0, card.right - pad, card.top + 52.0),
                    ColorToken::TextPrimary,
                    true,
                    false,
                );
                self.draw_string(
                    &model.modal_confirm_prompt,
                    FontRole::Body,
                    TextAlign::Leading,
                    theme::rect(card.left + pad, card.top + 66.0, card.right - pad, footer_top - 16.0),
                    ColorToken::TextSecondary,
                    false,
                    false,
                );
                self.fill_round_rect(primary_rc, theme::RADIUS_SM, ColorToken::Accent);
                self.draw_string(
                    tf("modal.confirm_transfer.start"),
                    FontRole::BodyStrong,
                    TextAlign::Center,
                    primary_rc,
                    ColorToken::TextOnAccent,
                    false,
                    false,
                );
                self.fill_round_rect(secondary_rc, theme::RADIUS_SM, ColorToken::Surface);
                self.stroke_round_rect(secondary_rc, theme::RADIUS_SM, ColorToken::BorderControl, 1.0);
                self.draw_string(
                    tf("picker.cancel"),
                    FontRole::Body,
                    TextAlign::Center,
                    secondary_rc,
                    ColorToken::TextPrimary,
                    false,
                    false,
                );
            }
            FluentModalKind::ListEditor => {
                let le = &model.modal_list_editor;
                self.draw_string(
                    &le.title,
                    FontRole::Title,
                    TextAlign::Leading,
                    theme::rect(card.left + pad, card.top + 18.0, card.right - pad, card.top + 48.0),
                    ColorToken::TextPrimary,
                    true,
                    true,
                );
                // Input box + Add + Browse
                self.fill_round_rect(presets[0], theme::RADIUS_SM, ColorToken::SurfaceSunken);
                self.stroke_round_rect(presets[0], theme::RADIUS_SM, ColorToken::Accent, 1.5);
                let shown = if le.input.is_empty() {
                    if le.is_folder { "node_modules;target;.git" } else { "*.tmp;*.bak" }.to_owned()
                } else {
                    format!("{}|", le.input)
                };
                self.draw_string(
                    &shown,
                    FontRole::Body,
                    TextAlign::Leading,
                    theme::rect(presets[0].left + 10.0, presets[0].top, presets[0].right - 8.0, presets[0].bottom),
                    if le.input.is_empty() { ColorToken::TextSecondary } else { ColorToken::TextPrimary },
                    true,
                    true,
                );
                for (rc, lbl, accent) in [
                    (presets[1], "+", true),
                    (presets[2], tf("ui.browse"), false),
                    (presets[3], tf("ui.remove"), false),
                    (presets[4], "▲", false),
                    (presets[5], "▼", false),
                ] {
                    self.fill_round_rect(rc, theme::RADIUS_SM, if accent { ColorToken::Accent } else { ColorToken::Surface });
                    if !accent {
                        self.stroke_round_rect(rc, theme::RADIUS_SM, ColorToken::BorderControl, 1.0);
                    }
                    self.draw_string(
                        lbl,
                        FontRole::CaptionStrong,
                        TextAlign::Center,
                        rc,
                        if accent { ColorToken::TextOnAccent } else { ColorToken::TextPrimary },
                        false,
                        false,
                    );
                }
                let list_rc = theme::rect(
                    card.left + pad,
                    presets[0].bottom + 10.0,
                    presets[3].left - 10.0,
                    footer_top - 14.0,
                );
                self.fill_round_rect(list_rc, theme::RADIUS_MD, ColorToken::SurfaceSunken);
                self.stroke_round_rect(list_rc, theme::RADIUS_MD, ColorToken::BorderSubtle, 1.0);
                let row_h = 30.0f32;
                let max_rows = ((theme::height(list_rc) - 8.0) / row_h).floor().max(1.0) as usize;
                for (i, item) in le.items.iter().take(max_rows).enumerate() {
                    let ry = list_rc.top + 4.0 + i as f32 * row_h;
                    let r = theme::rect(list_rc.left + 6.0, ry, list_rc.right - 6.0, ry + row_h - 2.0);
                    let is_sel = le.selected == Some(i);
                    if is_sel {
                        self.fill_round_rect(r, theme::RADIUS_SM, ColorToken::Accent);
                    }
                    self.draw_string(
                        item,
                        FontRole::Body,
                        TextAlign::Leading,
                        theme::rect(r.left + 10.0, r.top, r.right - 8.0, r.bottom),
                        if is_sel { ColorToken::TextOnAccent } else { ColorToken::TextPrimary },
                        true,
                        true,
                    );
                }
                self.fill_round_rect(primary_rc, theme::RADIUS_SM, ColorToken::Accent);
                self.draw_string(
                    tf("modal.ok"),
                    FontRole::BodyStrong,
                    TextAlign::Center,
                    primary_rc,
                    ColorToken::TextOnAccent,
                    false,
                    false,
                );
                self.fill_round_rect(secondary_rc, theme::RADIUS_SM, ColorToken::Surface);
                self.stroke_round_rect(secondary_rc, theme::RADIUS_SM, ColorToken::BorderControl, 1.0);
                self.draw_string(
                    tf("picker.cancel"),
                    FontRole::Body,
                    TextAlign::Center,
                    secondary_rc,
                    ColorToken::TextPrimary,
                    false,
                    false,
                );
            }
            FluentModalKind::SmbSharePicker => {
                let sp = &model.modal_smb_picker;
                self.draw_string(
                    crate::ui::i18n::t("smb.picker.title"),
                    FontRole::Title,
                    TextAlign::Leading,
                    theme::rect(card.left + pad, card.top + 18.0, card.right - pad, card.top + 48.0),
                    ColorToken::TextPrimary,
                    true,
                    true,
                );
                let sub = format!("{} ({})", crate::ui::i18n::t("smb.picker.subtitle"), sp.host);
                self.draw_string(
                    &sub,
                    FontRole::Caption,
                    TextAlign::Leading,
                    theme::rect(card.left + pad, card.top + 50.0, card.right - pad, card.top + 88.0),
                    ColorToken::TextSecondary,
                    false,
                    false,
                );
                let list_rc = theme::rect(
                    card.left + pad,
                    card.top + 94.0,
                    card.right - pad,
                    footer_top - 14.0,
                );
                self.fill_round_rect(list_rc, theme::RADIUS_MD, ColorToken::SurfaceSunken);
                self.stroke_round_rect(list_rc, theme::RADIUS_MD, ColorToken::BorderSubtle, 1.0);
                let row_h = 34.0f32;
                let max_rows = ((theme::height(list_rc) - 8.0) / row_h).floor().max(1.0) as usize;
                for (i, share) in sp.shares.iter().take(max_rows).enumerate() {
                    let ry = list_rc.top + 4.0 + i as f32 * row_h;
                    let r = theme::rect(list_rc.left + 6.0, ry, list_rc.right - 6.0, ry + row_h - 2.0);
                    let is_sel = sp.selected == i;
                    if is_sel {
                        self.fill_round_rect(r, theme::RADIUS_SM, ColorToken::Accent);
                    }
                    let label = format!("📁  \\\\{}\\{}", sp.host, share);
                    self.draw_string(
                        &label,
                        FontRole::BodyStrong,
                        TextAlign::Leading,
                        theme::rect(r.left + 12.0, r.top, r.right - 10.0, r.bottom),
                        if is_sel { ColorToken::TextOnAccent } else { ColorToken::TextPrimary },
                        true,
                        true,
                    );
                }
                self.fill_round_rect(primary_rc, theme::RADIUS_SM, ColorToken::Accent);
                self.draw_string(
                    tf("modal.ok"),
                    FontRole::BodyStrong,
                    TextAlign::Center,
                    primary_rc,
                    ColorToken::TextOnAccent,
                    false,
                    false,
                );
                self.fill_round_rect(secondary_rc, theme::RADIUS_SM, ColorToken::Surface);
                self.stroke_round_rect(secondary_rc, theme::RADIUS_SM, ColorToken::BorderControl, 1.0);
                self.draw_string(
                    tf("picker.cancel"),
                    FontRole::Body,
                    TextAlign::Center,
                    secondary_rc,
                    ColorToken::TextPrimary,
                    false,
                    false,
                );
            }
            FluentModalKind::JobManager => {
                let jm = &model.modal_job_manager;
                self.draw_string(
                    crate::ui::i18n::t("job.title"),
                    FontRole::Title,
                    TextAlign::Leading,
                    theme::rect(card.left + pad, card.top + 18.0, extra_rc.left - 12.0, card.top + 48.0),
                    ColorToken::TextPrimary,
                    true,
                    true,
                );
                self.fill_round_rect(extra_rc, theme::RADIUS_SM, ColorToken::Surface);
                self.stroke_round_rect(extra_rc, theme::RADIUS_SM, ColorToken::BorderControl, 1.0);
                self.draw_string(
                    crate::ui::i18n::t("job.save"),
                    FontRole::CaptionStrong,
                    TextAlign::Center,
                    extra_rc,
                    ColorToken::TextPrimary,
                    true,
                    true,
                );
                // Left column: Registered jobs list
                let list_rc = theme::rect(
                    card.left + pad,
                    card.top + 60.0,
                    presets[5].right,
                    presets[5].top - 8.0,
                );
                self.fill_round_rect(list_rc, theme::RADIUS_MD, ColorToken::SurfaceSunken);
                self.stroke_round_rect(list_rc, theme::RADIUS_MD, ColorToken::BorderSubtle, 1.0);
                let row_h = 32.0f32;
                let max_rows = ((theme::height(list_rc) - 8.0) / row_h).floor().max(1.0) as usize;
                for (i, job) in jm.jobs.iter().take(max_rows).enumerate() {
                    let ry = list_rc.top + 4.0 + i as f32 * row_h;
                    let r = theme::rect(list_rc.left + 6.0, ry, list_rc.right - 6.0, ry + row_h - 2.0);
                    let is_sel = jm.selected == Some(i);
                    if is_sel {
                        self.fill_round_rect(r, theme::RADIUS_SM, ColorToken::Accent);
                    }
                    self.draw_string(
                        &job.name,
                        FontRole::Body,
                        TextAlign::Leading,
                        theme::rect(r.left + 10.0, r.top, r.right - 8.0, r.bottom),
                        if is_sel { ColorToken::TextOnAccent } else { ColorToken::TextPrimary },
                        true,
                        true,
                    );
                }
                // Delete Job button
                self.fill_round_rect(presets[5], theme::RADIUS_SM, ColorToken::Surface);
                self.stroke_round_rect(presets[5], theme::RADIUS_SM, ColorToken::BorderControl, 1.0);
                self.draw_string(
                    crate::ui::i18n::t("job.delete"),
                    FontRole::CaptionStrong,
                    TextAlign::Center,
                    presets[5],
                    ColorToken::Danger,
                    true,
                    true,
                );
                // Right column fields
                let fields = [
                    (0usize, presets[0], crate::ui::i18n::t("job.name"), jm.name.as_str()),
                    (1usize, presets[1], crate::ui::i18n::t("job.source"), jm.source.as_str()),
                    (2usize, presets[2], crate::ui::i18n::t("job.dest"), jm.dest.as_str()),
                ];
                for (fidx, rc, lbl, val) in fields {
                    self.draw_string(
                        lbl,
                        FontRole::Caption,
                        TextAlign::Leading,
                        theme::rect(rc.left, rc.top - 18.0, card.right - pad, rc.top - 1.0),
                        ColorToken::TextSecondary,
                        true,
                        true,
                    );
                    self.fill_round_rect(rc, theme::RADIUS_SM, ColorToken::SurfaceSunken);
                    self.stroke_round_rect(
                        rc,
                        theme::RADIUS_SM,
                        if jm.active_field == fidx { ColorToken::Accent } else { ColorToken::BorderControl },
                        if jm.active_field == fidx { 1.5 } else { 1.0 },
                    );
                    let display = if jm.active_field == fidx {
                        format!("{val}|")
                    } else {
                        val.to_owned()
                    };
                    self.draw_string(
                        &display,
                        FontRole::Body,
                        TextAlign::Leading,
                        theme::rect(rc.left + 8.0, rc.top, rc.right - 8.0, rc.bottom),
                        ColorToken::TextPrimary,
                        true,
                        true,
                    );
                }
                // Source buttons: File... | Folder... | Remote...
                let src_file = theme::rect(presets[1].right + 4.0, presets[1].top, presets[1].right + 66.0, presets[1].bottom);
                let src_dir = theme::rect(src_file.right + 4.0, presets[1].top, src_file.right + 66.0, presets[1].bottom);
                let src_rem = theme::rect(src_dir.right + 4.0, presets[1].top, card.right - pad, presets[1].bottom);
                // Dest buttons: Folder... | Remote...
                let dst_dir = theme::rect(presets[2].right + 4.0, presets[2].top, presets[2].right + 68.0, presets[2].bottom);
                let dst_rem = theme::rect(dst_dir.right + 4.0, presets[2].top, card.right - pad, presets[2].bottom);
                for (brc, blbl) in [
                    (src_file, crate::ui::i18n::t("job.browse_file")),
                    (src_dir, crate::ui::i18n::t("job.browse_folder")),
                    (src_rem, tf("job.btn.remote")),
                    (dst_dir, crate::ui::i18n::t("job.browse_folder")),
                    (dst_rem, tf("job.btn.remote")),
                ] {
                    self.fill_round_rect(brc, theme::RADIUS_SM, ColorToken::Surface);
                    self.stroke_round_rect(brc, theme::RADIUS_SM, ColorToken::BorderControl, 1.0);
                    self.draw_string(
                        blbl,
                        FontRole::Micro,
                        TextAlign::Center,
                        brc,
                        ColorToken::TextPrimary,
                        true,
                        true,
                    );
                }
                // Mode selector pill
                self.draw_string(
                    crate::ui::i18n::t("job.mode"),
                    FontRole::Caption,
                    TextAlign::Leading,
                    theme::rect(presets[3].left, presets[3].top - 18.0, presets[3].right, presets[3].top - 1.0),
                    ColorToken::TextSecondary,
                    true,
                    true,
                );
                self.fill_round_rect(presets[3], theme::RADIUS_SM, ColorToken::Surface);
                self.stroke_round_rect(presets[3], theme::RADIUS_SM, ColorToken::BorderControl, 1.0);
                self.draw_string(
                    &format!("{}  ▾", jm.mode_label),
                    FontRole::Body,
                    TextAlign::Leading,
                    theme::rect(presets[3].left + 10.0, presets[3].top, presets[3].right - 10.0, presets[3].bottom),
                    ColorToken::TextPrimary,
                    true,
                    true,
                );
                // Interactive Daily Time Picker: [🕐 02:00] [-] [+] [Add to Task Scheduler]
                self.draw_string(
                    crate::ui::i18n::t("job.time"),
                    FontRole::Caption,
                    TextAlign::Leading,
                    theme::rect(presets[4].left, presets[4].top - 18.0, card.right - pad, presets[4].top - 1.0),
                    ColorToken::TextSecondary,
                    true,
                    true,
                );
                self.fill_round_rect(presets[4], theme::RADIUS_SM, ColorToken::SurfaceSunken);
                self.stroke_round_rect(
                    presets[4],
                    theme::RADIUS_SM,
                    if jm.active_field == 3 || jm.time_picker_open { ColorToken::Accent } else { ColorToken::BorderControl },
                    if jm.active_field == 3 || jm.time_picker_open { 1.5 } else { 1.0 },
                );
                let sched_disp = if jm.active_field == 3 {
                    format!("🕒 {}|", jm.schedule)
                } else {
                    format!("🕒 {}", jm.schedule)
                };
                self.draw_string(
                    &sched_disp,
                    FontRole::BodyStrong,
                    TextAlign::Center,
                    presets[4],
                    ColorToken::TextPrimary,
                    true,
                    true,
                );
                let btn_minus = theme::rect(presets[4].right + 4.0, presets[4].top, presets[4].right + 32.0, presets[4].bottom);
                let btn_plus = theme::rect(btn_minus.right + 4.0, presets[4].top, btn_minus.right + 32.0, presets[4].bottom);
                let sched_btn = theme::rect(btn_plus.right + 6.0, presets[4].top, card.right - pad, presets[4].bottom);
                for (brc, blbl) in [(btn_minus, "−"), (btn_plus, "+")] {
                    self.fill_round_rect(brc, theme::RADIUS_SM, ColorToken::Surface);
                    self.stroke_round_rect(brc, theme::RADIUS_SM, ColorToken::BorderControl, 1.0);
                    self.draw_string(blbl, FontRole::BodyStrong, TextAlign::Center, brc, ColorToken::TextPrimary, false, false);
                }
                self.fill_round_rect(sched_btn, theme::RADIUS_SM, ColorToken::Surface);
                self.stroke_round_rect(sched_btn, theme::RADIUS_SM, ColorToken::BorderControl, 1.0);
                self.draw_string(
                    crate::ui::i18n::t("job.schedule"),
                    FontRole::CaptionStrong,
                    TextAlign::Center,
                    sched_btn,
                    ColorToken::TextPrimary,
                    true,
                    true,
                );
                // Bottom Windows Task Scheduler Section (full width)
                let sched_sec_top = presets[4].bottom + 14.0;
                self.fill_rect(
                    theme::rect(card.left + pad, sched_sec_top, card.right - pad, sched_sec_top + 1.0),
                    ColorToken::BorderSubtle,
                );
                self.draw_string(
                    crate::ui::i18n::t("job.sched.section"),
                    FontRole::CaptionStrong,
                    TextAlign::Leading,
                    theme::rect(card.left + pad, sched_sec_top + 6.0, card.right - pad - 200.0, sched_sec_top + 24.0),
                    ColorToken::TextSecondary,
                    true,
                    true,
                );
                let sched_list_rc = theme::rect(
                    card.left + pad,
                    sched_sec_top + 26.0,
                    card.right - pad - 150.0,
                    footer_top - 10.0,
                );
                self.fill_round_rect(sched_list_rc, theme::RADIUS_MD, ColorToken::SurfaceSunken);
                self.stroke_round_rect(sched_list_rc, theme::RADIUS_MD, ColorToken::BorderSubtle, 1.0);
                if jm.scheduled_tasks.is_empty() {
                    self.draw_string(
                        crate::ui::i18n::t("job.sched.empty"),
                        FontRole::Caption,
                        TextAlign::Center,
                        sched_list_rc,
                        ColorToken::TextSecondary,
                        true,
                        true,
                    );
                } else {
                    let srow_h = 24.0f32;
                    let max_s = ((theme::height(sched_list_rc) - 6.0) / srow_h).floor().max(1.0) as usize;
                    for (si, tname) in jm.scheduled_tasks.iter().take(max_s).enumerate() {
                        let sy = sched_list_rc.top + 3.0 + si as f32 * srow_h;
                        let sr = theme::rect(sched_list_rc.left + 4.0, sy, sched_list_rc.right - 4.0, sy + srow_h - 2.0);
                        let sel = jm.selected_task == Some(si);
                        if sel {
                            self.fill_round_rect(sr, theme::RADIUS_SM, ColorToken::Accent);
                        }
                        self.draw_string(
                            tname,
                            FontRole::Caption,
                            TextAlign::Leading,
                            theme::rect(sr.left + 8.0, sr.top, sr.right - 6.0, sr.bottom),
                            if sel { ColorToken::TextOnAccent } else { ColorToken::TextPrimary },
                            true,
                            true,
                        );
                    }
                }
                let btn_rm_task = theme::rect(
                    sched_list_rc.right + 8.0,
                    sched_list_rc.top,
                    card.right - pad,
                    sched_list_rc.top + 30.0,
                );
                self.fill_round_rect(btn_rm_task, theme::RADIUS_SM, ColorToken::Surface);
                self.stroke_round_rect(btn_rm_task, theme::RADIUS_SM, ColorToken::BorderControl, 1.0);
                self.draw_string(
                    crate::ui::i18n::t("job.sched.remove"),
                    FontRole::CaptionStrong,
                    TextAlign::Center,
                    btn_rm_task,
                    ColorToken::Danger,
                    true,
                    true,
                );
                if !jm.status.is_empty() {
                    self.draw_string(
                        &jm.status,
                        FontRole::Micro,
                        TextAlign::Leading,
                        theme::rect(sched_list_rc.right + 8.0, btn_rm_task.bottom + 6.0, card.right - pad, footer_top - 8.0),
                        ColorToken::Accent,
                        false,
                        false,
                    );
                }
                // Quick-pick time popup when user clicks [🕒 HH:MM]
                if jm.time_picker_open {
                    let tp = theme::rect(presets[4].left, presets[4].bottom + 4.0, presets[4].left + 216.0, presets[4].bottom + 76.0);
                    self.fill_round_rect(tp, theme::RADIUS_MD, ColorToken::SurfaceRaised);
                    self.stroke_round_rect(tp, theme::RADIUS_MD, ColorToken::Accent, 1.2);
                    let times = ["00:00", "02:00", "06:00", "12:00", "18:00", "22:00"];
                    for (ti, ts) in times.iter().enumerate() {
                        let col = (ti % 3) as f32;
                        let row = (ti / 3) as f32;
                        let tr = theme::rect(tp.left + 6.0 + col * 68.0, tp.top + 6.0 + row * 32.0, tp.left + 70.0 + col * 68.0, tp.top + 34.0 + row * 32.0);
                        let is_cur = jm.schedule == *ts;
                        self.fill_round_rect(tr, theme::RADIUS_SM, if is_cur { ColorToken::Accent } else { ColorToken::Surface });
                        self.draw_string(ts, FontRole::CaptionStrong, TextAlign::Center, tr, if is_cur { ColorToken::TextOnAccent } else { ColorToken::TextPrimary }, false, false);
                    }
                }
                self.fill_round_rect(primary_rc, theme::RADIUS_SM, ColorToken::Accent);
                self.draw_string(
                    crate::ui::i18n::t("job.load"),
                    FontRole::BodyStrong,
                    TextAlign::Center,
                    primary_rc,
                    ColorToken::TextOnAccent,
                    true,
                    true,
                );
                self.fill_round_rect(secondary_rc, theme::RADIUS_SM, ColorToken::Surface);
                self.stroke_round_rect(secondary_rc, theme::RADIUS_SM, ColorToken::BorderControl, 1.0);
                self.draw_string(
                    tf("picker.cancel"),
                    FontRole::Body,
                    TextAlign::Center,
                    secondary_rc,
                    ColorToken::TextPrimary,
                    false,
                    false,
                );
            }
            FluentModalKind::PhoneWebRemote => {
                let pr = &model.modal_phone_remote;
                let has_ios = pr.ios_qr.is_some();
                let show_ios = has_ios && pr.qr_tab == 1;
                self.draw_string(
                    crate::ui::i18n::t("phone_remote.title"),
                    FontRole::Title,
                    TextAlign::Center,
                    theme::rect(card.left + pad, card.top + 14.0, card.right - pad, card.top + 42.0),
                    ColorToken::TextPrimary,
                    true,
                    true,
                );
                if has_ios {
                    let (t0, t1) = Self::phone_remote_qr_tab_rects(layout.client);
                    for (idx, (tr, key)) in [
                        (t0, "phone_remote.tab.web"),
                        (t1, "phone_remote.tab.ios"),
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        let active = pr.qr_tab as usize == idx;
                        let hov = model.cursor_inside && theme::contains(tr, model.cursor_x, model.cursor_y);
                        self.fill_round_rect(
                            tr,
                            theme::RADIUS_SM,
                            if active {
                                ColorToken::Accent
                            } else if hov {
                                ColorToken::SurfaceHover
                            } else {
                                ColorToken::Surface
                            },
                        );
                        if !active {
                            self.stroke_round_rect(tr, theme::RADIUS_SM, ColorToken::BorderControl, 1.0);
                        }
                        self.draw_string_fit(
                            crate::ui::i18n::t(key),
                            FontRole::CaptionStrong,
                            TextAlign::Center,
                            tr,
                            if active { ColorToken::TextOnAccent } else { ColorToken::TextPrimary },
                            FitMode::Shrink,
                        );
                    }
                } else {
                    self.draw_string(
                        crate::ui::i18n::t("phone_remote.subtitle"),
                        FontRole::Caption,
                        TextAlign::Center,
                        theme::rect(card.left + pad, card.top + 46.0, card.right - pad, card.top + 74.0),
                        ColorToken::TextSecondary,
                        false,
                        false,
                    );
                }
                // Crisp Direct2D QR code on rounded white quiet-zone card
                let qr_box_sz = 148.0f32;
                let qr_l = (card.left + card.right - qr_box_sz) * 0.5;
                let qr_t = card.top + 78.0;
                let qr_card = theme::rect(qr_l, qr_t, qr_l + qr_box_sz, qr_t + qr_box_sz);
                self.fill_round_rect_color(qr_card, theme::RADIUS_MD, theme::Color::new(0xFFFFFF, 1.0));
                let active_qr = if show_ios { pr.ios_qr.as_ref() } else { pr.qr.as_ref() };
                if let Some(qr) = active_qr {
                    let quiet = 10.0f32;
                    let cell = ((qr_box_sz - quiet * 2.0) / qr.size.max(1) as f32).floor().max(1.0);
                    let total_w = cell * qr.size as f32;
                    let ox = qr_l + (qr_box_sz - total_w) * 0.5;
                    let oy = qr_t + (qr_box_sz - total_w) * 0.5;
                    if let Some(black) = self.overlay_brush(0x000000, 1.0) {
                        for r in 0..qr.size {
                            for c in 0..qr.size {
                                if qr.get(r, c) {
                                    let mr = theme::rect(
                                        ox + c as f32 * cell,
                                        oy + r as f32 * cell,
                                        ox + (c + 1) as f32 * cell,
                                        oy + (r + 1) as f32 * cell,
                                    );
                                    unsafe { target.FillRectangle(&mr, &black) };
                                }
                            }
                        }
                    }
                }
                let pin_txt = if show_ios {
                    crate::ui::i18n::t("phone_remote.ios_subtitle").to_owned()
                } else {
                    format!("PIN: {}", pr.pin)
                };
                self.draw_string_fit(
                    &pin_txt,
                    if show_ios { FontRole::Caption } else { FontRole::Subtitle },
                    TextAlign::Center,
                    theme::rect(card.left + pad, qr_card.bottom + 8.0, card.right - pad, qr_card.bottom + 32.0),
                    if show_ios { ColorToken::TextSecondary } else { ColorToken::Accent },
                    FitMode::Shrink,
                );
                let shown_url = if show_ios && !pr.ios_url.is_empty() {
                    &pr.ios_url
                } else {
                    &pr.url
                };
                self.draw_string(
                    shown_url,
                    FontRole::Caption,
                    TextAlign::Center,
                    theme::rect(card.left + pad, qr_card.bottom + 32.0, card.right - pad, qr_card.bottom + 52.0),
                    ColorToken::TextSecondary,
                    true,
                    true,
                );
                // Copy URL button (with hover highlight)
                let copy_hov = model.cursor_inside && theme::contains(extra_rc, model.cursor_x, model.cursor_y);
                self.fill_round_rect(
                    extra_rc,
                    theme::RADIUS_SM,
                    if copy_hov { ColorToken::SurfaceHover } else { ColorToken::Surface },
                );
                self.stroke_round_rect(
                    extra_rc,
                    theme::RADIUS_SM,
                    if copy_hov { ColorToken::Accent } else { ColorToken::BorderControl },
                    1.0,
                );
                self.draw_string(
                    crate::ui::i18n::t(if pr.copied { "phone_remote.copied" } else { "phone_remote.copy_url" }),
                    FontRole::BodyStrong,
                    TextAlign::Center,
                    extra_rc,
                    if pr.copied { ColorToken::Success } else { ColorToken::TextPrimary },
                    false,
                    false,
                );
                // Connected Devices panel (presets[0]) with Disconnect & Block/Unblock action buttons
                let dev_rc = presets[0];
                let dev_hdr = format!(
                    "{} ({})",
                    crate::ui::i18n::t("phone_remote.connected_devices"),
                    pr.clients.len()
                );
                self.draw_string(
                    &dev_hdr,
                    FontRole::Caption,
                    TextAlign::Leading,
                    theme::rect(dev_rc.left, dev_rc.top - 20.0, dev_rc.right, dev_rc.top - 2.0),
                    ColorToken::TextSecondary,
                    true,
                    false,
                );
                self.fill_round_rect(dev_rc, theme::RADIUS_SM, ColorToken::Canvas);
                self.stroke_round_rect(dev_rc, theme::RADIUS_SM, ColorToken::BorderSubtle, 1.0);
                if pr.clients.is_empty() {
                    self.draw_string(
                        crate::ui::i18n::t("phone_remote.no_devices"),
                        FontRole::Caption,
                        TextAlign::Center,
                        dev_rc,
                        ColorToken::TextSecondary,
                        true,
                        false,
                    );
                } else {
                    let row_h = 30.0f32;
                    let max_rows = ((theme::height(dev_rc) - 8.0) / row_h).floor().max(1.0) as usize;
                    for (i, c) in pr.clients.iter().take(max_rows).enumerate() {
                        let ry = dev_rc.top + 4.0 + i as f32 * row_h;
                        let block_rc = theme::rect(dev_rc.right - 76.0, ry + 2.0, dev_rc.right - 6.0, ry + row_h - 4.0);
                        let kick_rc = theme::rect(block_rc.left - 82.0, ry + 2.0, block_rc.left - 6.0, ry + row_h - 4.0);
                        let state_tag = if c.blocked {
                            crate::ui::i18n::t("phone_remote.blocked_badge")
                        } else if c.active_sse {
                            crate::ui::i18n::t("phone_remote.active_badge")
                        } else {
                            ""
                        };
                        let title = if state_tag.is_empty() {
                            format!("{} · {} ({})", c.device, c.browser, c.ip)
                        } else {
                            format!("{} · {} ({}) [{}]", c.device, c.browser, c.ip, state_tag)
                        };
                        self.draw_string(
                            &title,
                            FontRole::Caption,
                            TextAlign::Leading,
                            theme::rect(dev_rc.left + 8.0, ry, kick_rc.left - 6.0, ry + row_h - 2.0),
                            if c.blocked {
                                ColorToken::Danger
                            } else if c.active_sse {
                                ColorToken::Success
                            } else {
                                ColorToken::TextPrimary
                            },
                            true,
                            false,
                        );
                        let kick_hov = model.cursor_inside && theme::contains(kick_rc, model.cursor_x, model.cursor_y);
                        self.fill_round_rect(kick_rc, 4.0, if kick_hov { ColorToken::SurfaceHover } else { ColorToken::Surface });
                        self.stroke_round_rect(kick_rc, 4.0, if kick_hov { ColorToken::Accent } else { ColorToken::BorderControl }, 1.0);
                        self.draw_string(
                            crate::ui::i18n::t("phone_remote.disconnect"),
                            FontRole::Micro,
                            TextAlign::Center,
                            kick_rc,
                            ColorToken::TextPrimary,
                            false,
                            true,
                        );
                        let blk_hov = model.cursor_inside && theme::contains(block_rc, model.cursor_x, model.cursor_y);
                        self.fill_round_rect(block_rc, 4.0, if blk_hov { ColorToken::SurfaceHover } else { ColorToken::Surface });
                        self.stroke_round_rect(block_rc, 4.0, if blk_hov { ColorToken::Danger } else { ColorToken::BorderControl }, 1.0);
                        self.draw_string(
                            crate::ui::i18n::t(if c.blocked { "phone_remote.unblock" } else { "phone_remote.block" }),
                            FontRole::Micro,
                            TextAlign::Center,
                            block_rc,
                            if c.blocked { ColorToken::Accent } else { ColorToken::Danger },
                            false,
                            true,
                        );
                    }
                }
                // Footer: Close (Primary) + Stop Server (Secondary Danger) with hover lighting
                let pri_hov = model.cursor_inside && theme::contains(primary_rc, model.cursor_x, model.cursor_y);
                let sec_hov = model.cursor_inside && theme::contains(secondary_rc, model.cursor_x, model.cursor_y);
                self.fill_round_rect(
                    primary_rc,
                    theme::RADIUS_SM,
                    if pri_hov { ColorToken::AccentHover } else { ColorToken::Accent },
                );
                self.draw_string(
                    crate::ui::i18n::t("job.close"),
                    FontRole::BodyStrong,
                    TextAlign::Center,
                    primary_rc,
                    ColorToken::TextOnAccent,
                    false,
                    false,
                );
                self.fill_round_rect(
                    secondary_rc,
                    theme::RADIUS_SM,
                    if sec_hov { ColorToken::SurfaceHover } else { ColorToken::Surface },
                );
                self.stroke_round_rect(
                    secondary_rc,
                    theme::RADIUS_SM,
                    if sec_hov { ColorToken::Danger } else { ColorToken::BorderControl },
                    1.0,
                );
                self.draw_string(
                    crate::ui::i18n::t("phone_remote.stop"),
                    FontRole::Body,
                    TextAlign::Center,
                    secondary_rc,
                    ColorToken::Danger,
                    false,
                    false,
                );
            }
            FluentModalKind::QuickFolders => {
                let qf = &model.modal_quick_folders;
                self.draw_string(
                    crate::ui::i18n::tf("folders.quick.title"),
                    FontRole::Title,
                    TextAlign::Leading,
                    theme::rect(card.left + pad, card.top + 16.0, extra_rc.left - 8.0, card.top + 46.0),
                    ColorToken::TextPrimary,
                    true,
                    true,
                );
                // Top-right Clear Unpinned button
                self.fill_round_rect(extra_rc, theme::RADIUS_SM, ColorToken::Surface);
                self.stroke_round_rect(extra_rc, theme::RADIUS_SM, ColorToken::BorderControl, 1.0);
                self.draw_string(
                    crate::ui::i18n::tf("folders.btn.clear"),
                    FontRole::Caption,
                    TextAlign::Center,
                    extra_rc,
                    ColorToken::TextSecondary,
                    false,
                    true,
                );
                // Segmented tabs: Daily / Frequent vs Recent
                for (tab_idx, key) in [(0u8, "folders.tab.daily"), (1u8, "folders.tab.recent")] {
                    let trc = presets[tab_idx as usize];
                    let active = qf.tab == tab_idx;
                    self.fill_round_rect(
                        trc,
                        theme::RADIUS_SM,
                        if active { ColorToken::AccentSubtle } else { ColorToken::Surface },
                    );
                    self.stroke_round_rect(
                        trc,
                        theme::RADIUS_SM,
                        if active { ColorToken::Accent } else { ColorToken::BorderControl },
                        1.0,
                    );
                    self.draw_string(
                        crate::ui::i18n::tf(key),
                        if active { FontRole::BodyStrong } else { FontRole::Body },
                        TextAlign::Center,
                        trc,
                        if active { ColorToken::Accent } else { ColorToken::TextPrimary },
                        false,
                        true,
                    );
                }
                // List box
                let list_rc = presets[2];
                self.fill_round_rect(list_rc, theme::RADIUS_SM, ColorToken::Canvas);
                self.stroke_round_rect(list_rc, theme::RADIUS_SM, ColorToken::BorderSubtle, 1.0);
                if qf.entries.is_empty() {
                    self.draw_string(
                        crate::ui::i18n::tf("folders.empty"),
                        FontRole::Caption,
                        TextAlign::Center,
                        theme::inset(list_rc, 16.0),
                        ColorToken::TextSecondary,
                        false,
                        false,
                    );
                } else {
                    let row_h = 36.0f32;
                    let max_rows = (((list_rc.bottom - list_rc.top - 8.0) / row_h).floor() as usize).max(1);
                    for (i, entry) in qf.entries.iter().take(max_rows).enumerate() {
                        let ry = list_rc.top + 4.0 + i as f32 * row_h;
                        let rrc = theme::rect(list_rc.left + 4.0, ry, list_rc.right - 4.0, ry + row_h - 4.0);
                        let is_sel = qf.selected == Some(i);
                        if is_sel {
                            self.fill_round_rect(rrc, theme::RADIUS_SM, ColorToken::AccentSubtle);
                            self.stroke_round_rect(rrc, theme::RADIUS_SM, ColorToken::Accent, 1.0);
                        }
                        // Pin star button on right
                        let pin_rc = theme::rect(rrc.right - 34.0, rrc.top + 2.0, rrc.right - 4.0, rrc.bottom - 2.0);
                        self.draw_string(
                            if entry.pinned { "\u{2605}" } else { "\u{2606}" },
                            FontRole::BodyStrong,
                            TextAlign::Center,
                            pin_rc,
                            if entry.pinned { ColorToken::Accent } else { ColorToken::TextSecondary },
                            false,
                            false,
                        );
                        // Usage count badge
                        let badge_rc = theme::rect(pin_rc.left - 44.0, rrc.top + 5.0, pin_rc.left - 4.0, rrc.bottom - 5.0);
                        self.fill_round_rect(badge_rc, theme::RADIUS_SM, ColorToken::Surface);
                        let count_txt = format!("x{}", entry.use_count);
                        self.draw_string(
                            &count_txt,
                            FontRole::Caption,
                            TextAlign::Center,
                            badge_rc,
                            ColorToken::TextSecondary,
                            true,
                            false,
                        );
                        // Folder path
                        self.draw_string(
                            &entry.path,
                            FontRole::Body,
                            TextAlign::Leading,
                            theme::rect(rrc.left + 10.0, rrc.top, badge_rc.left - 8.0, rrc.bottom),
                            ColorToken::TextPrimary,
                            true,
                            true,
                        );
                    }
                }
                // Footer: Primary = Set as Destination, Secondary = Open in Browser
                let has_sel = qf.selected.and_then(|i| qf.entries.get(i)).is_some();
                self.fill_round_rect(
                    primary_rc,
                    theme::RADIUS_SM,
                    if has_sel { ColorToken::Accent } else { ColorToken::Surface },
                );
                if !has_sel {
                    self.stroke_round_rect(primary_rc, theme::RADIUS_SM, ColorToken::BorderSubtle, 1.0);
                }
                self.draw_string(
                    crate::ui::i18n::tf("folders.btn.set_dest"),
                    FontRole::BodyStrong,
                    TextAlign::Center,
                    primary_rc,
                    if has_sel { ColorToken::TextOnAccent } else { ColorToken::TextDisabled },
                    false,
                    true,
                );
                self.fill_round_rect(secondary_rc, theme::RADIUS_SM, ColorToken::Surface);
                self.stroke_round_rect(secondary_rc, theme::RADIUS_SM, ColorToken::BorderControl, 1.0);
                self.draw_string(
                    crate::ui::i18n::tf("folders.btn.open"),
                    FontRole::Body,
                    TextAlign::Center,
                    secondary_rc,
                    if has_sel { ColorToken::TextPrimary } else { ColorToken::TextDisabled },
                    false,
                    true,
                );
            }
            FluentModalKind::QuickMount => {
                let qm = &model.modal_quick_mount;
                self.draw_string(
                    crate::ui::i18n::t("mount.dialog.title"),
                    FontRole::Title,
                    TextAlign::Leading,
                    theme::rect(card.left + pad, card.top + 16.0, extra_rc.left - 10.0, card.top + 44.0),
                    ColorToken::TextPrimary,
                    true,
                    true,
                );
                // "Manage Sites ->" link button in header
                self.fill_round_rect(extra_rc, theme::RADIUS_SM, ColorToken::Surface);
                self.stroke_round_rect(extra_rc, theme::RADIUS_SM, ColorToken::BorderControl, 1.0);
                self.draw_string(
                    &format!("{} →", crate::ui::i18n::t("mount.manage")),
                    FontRole::CaptionStrong,
                    TextAlign::Center,
                    extra_rc,
                    ColorToken::Accent,
                    true,
                    true,
                );
                // 1. Quick-Connect URL bar
                self.draw_string(
                    "URL (smb://  ftps://  sftp://  webdav://  nfs://  \\\\server\\share)",
                    FontRole::Caption,
                    TextAlign::Leading,
                    theme::rect(presets[0].left, presets[0].top - 18.0, presets[0].right, presets[0].top - 1.0),
                    ColorToken::TextSecondary,
                    true,
                    true,
                );
                self.fill_round_rect(presets[0], theme::RADIUS_SM, ColorToken::SurfaceSunken);
                self.stroke_round_rect(
                    presets[0],
                    theme::RADIUS_SM,
                    if qm.active_field == 0 { ColorToken::Accent } else { ColorToken::BorderControl },
                    if qm.active_field == 0 { 1.5 } else { 1.0 },
                );
                let url_disp = if qm.url.is_empty() && qm.active_field != 0 {
                    "\\\\192.168.1.10\\share  /  ftps://host:21".to_owned()
                } else if qm.active_field == 0 {
                    format!("{}|", qm.url)
                } else {
                    qm.url.clone()
                };
                self.draw_string(
                    &url_disp,
                    FontRole::Body,
                    TextAlign::Leading,
                    theme::rect(presets[0].left + 10.0, presets[0].top, presets[0].right - 10.0, presets[0].bottom),
                    if qm.url.is_empty() && qm.active_field != 0 { ColorToken::TextSecondary } else { ColorToken::TextPrimary },
                    true,
                    true,
                );
                // 2. Compact 4-field Quick Form: Protocol | Host | Username | Password
                self.draw_string(
                    crate::ui::i18n::t("ftp.label.protocol"),
                    FontRole::Caption,
                    TextAlign::Leading,
                    theme::rect(presets[1].left, presets[1].top - 18.0, presets[1].right, presets[1].top - 1.0),
                    ColorToken::TextSecondary,
                    true,
                    true,
                );
                self.fill_round_rect(presets[1], theme::RADIUS_SM, ColorToken::Surface);
                self.stroke_round_rect(presets[1], theme::RADIUS_SM, ColorToken::BorderControl, 1.0);
                self.draw_string(
                    &format!("{}  ▾", qm.protocol_label),
                    FontRole::Body,
                    TextAlign::Leading,
                    theme::rect(presets[1].left + 10.0, presets[1].top, presets[1].right - 10.0, presets[1].bottom),
                    ColorToken::TextPrimary,
                    true,
                    true,
                );
                for (fidx, rc, lbl, val) in [
                    (1usize, presets[2], crate::ui::i18n::t("ftp.host"), qm.host.as_str()),
                    (2usize, presets[3], crate::ui::i18n::t("ftp.user"), qm.username.as_str()),
                    (3usize, presets[4], crate::ui::i18n::t("ftp.password"), qm.password_masked.as_str()),
                ] {
                    self.draw_string(
                        lbl,
                        FontRole::Caption,
                        TextAlign::Leading,
                        theme::rect(rc.left, rc.top - 18.0, rc.right, rc.top - 1.0),
                        ColorToken::TextSecondary,
                        true,
                        true,
                    );
                    self.fill_round_rect(rc, theme::RADIUS_SM, ColorToken::SurfaceSunken);
                    self.stroke_round_rect(
                        rc,
                        theme::RADIUS_SM,
                        if qm.active_field == fidx { ColorToken::Accent } else { ColorToken::BorderControl },
                        if qm.active_field == fidx { 1.5 } else { 1.0 },
                    );
                    let disp = if qm.active_field == fidx {
                        format!("{val}|")
                    } else {
                        val.to_owned()
                    };
                    self.draw_string(
                        &disp,
                        FontRole::Body,
                        TextAlign::Leading,
                        theme::rect(rc.left + 10.0, rc.top, rc.right - 10.0, rc.bottom),
                        ColorToken::TextPrimary,
                        true,
                        true,
                    );
                }
                // 3. Saved / Mounted Sites one-click chips
                self.draw_string(
                    tf("mount.saved_list_label"),
                    FontRole::Caption,
                    TextAlign::Leading,
                    theme::rect(presets[5].left, presets[5].top - 18.0, presets[5].right, presets[5].top - 1.0),
                    ColorToken::TextSecondary,
                    true,
                    true,
                );
                self.fill_round_rect(presets[5], theme::RADIUS_MD, ColorToken::SurfaceSunken);
                self.stroke_round_rect(presets[5], theme::RADIUS_MD, ColorToken::BorderSubtle, 1.0);
                if qm.saved_mounts.is_empty() {
                    self.draw_string(
                        tf("mount.saved_list_empty"),
                        FontRole::Caption,
                        TextAlign::Center,
                        presets[5],
                        ColorToken::TextSecondary,
                        true,
                        true,
                    );
                } else {
                    let row_h = 30.0f32;
                    let max_rows = ((theme::height(presets[5]) - 8.0) / row_h).floor().max(1.0) as usize;
                    for (i, (name, proto, ep)) in qm.saved_mounts.iter().take(max_rows).enumerate() {
                        let ry = presets[5].top + 4.0 + i as f32 * row_h;
                        let r = theme::rect(presets[5].left + 6.0, ry, presets[5].right - 6.0, ry + row_h - 2.0);
                        self.fill_round_rect(r, theme::RADIUS_SM, ColorToken::Surface);
                        self.stroke_round_rect(r, theme::RADIUS_SM, ColorToken::BorderSubtle, 1.0);
                        self.draw_string(
                            proto,
                            FontRole::Micro,
                            TextAlign::Leading,
                            theme::rect(r.left + 8.0, r.top, r.left + 58.0, r.bottom),
                            ColorToken::Accent,
                            true,
                            true,
                        );
                        self.draw_string(
                            name,
                            FontRole::BodyStrong,
                            TextAlign::Leading,
                            theme::rect(r.left + 62.0, r.top, r.left + 190.0, r.bottom),
                            ColorToken::TextPrimary,
                            true,
                            true,
                        );
                        self.draw_string(
                            ep,
                            FontRole::Caption,
                            TextAlign::Leading,
                            theme::rect(r.left + 196.0, r.top, r.right - 8.0, r.bottom),
                            ColorToken::TextSecondary,
                            true,
                            true,
                        );
                    }
                }
                if !qm.error.is_empty() {
                    self.draw_string(
                        &qm.error,
                        FontRole::Caption,
                        TextAlign::Leading,
                        theme::rect(card.left + pad, presets[5].bottom + 2.0, card.right - pad, footer_top - 2.0),
                        ColorToken::Danger,
                        true,
                        true,
                    );
                }
                self.fill_round_rect(primary_rc, theme::RADIUS_SM, ColorToken::Accent);
                self.draw_string(
                    crate::ui::i18n::t("mount.dialog.connect"),
                    FontRole::BodyStrong,
                    TextAlign::Center,
                    primary_rc,
                    ColorToken::TextOnAccent,
                    false,
                    false,
                );
                self.fill_round_rect(secondary_rc, theme::RADIUS_SM, ColorToken::Surface);
                self.stroke_round_rect(secondary_rc, theme::RADIUS_SM, ColorToken::BorderControl, 1.0);
                self.draw_string(
                    tf("picker.cancel"),
                    FontRole::Body,
                    TextAlign::Center,
                    secondary_rc,
                    ColorToken::TextPrimary,
                    false,
                    false,
                );
            }
            FluentModalKind::QuickShareQr => {
                let qv = &model.modal_qs_qr;
                self.draw_string(
                    crate::ui::i18n::t("qs_qr.title"),
                    FontRole::Title,
                    TextAlign::Center,
                    theme::rect(card.left + pad, card.top + 16.0, card.right - pad, card.top + 46.0),
                    ColorToken::TextPrimary,
                    true,
                    true,
                );
                self.draw_string_fit(
                    crate::ui::i18n::t("qs_qr.subtitle"),
                    FontRole::Caption,
                    TextAlign::Center,
                    theme::rect(card.left + pad, card.top + 48.0, card.right - pad, card.top + 84.0),
                    ColorToken::TextSecondary,
                    FitMode::Wrap,
                );
                let qr_sz = 180.0f32;
                let qr_l = (card.left + card.right - qr_sz) * 0.5;
                let qr_t = card.top + 92.0;
                let qr_card = theme::rect(qr_l, qr_t, qr_l + qr_sz, qr_t + qr_sz);
                self.fill_round_rect_color(qr_card, theme::RADIUS_MD, theme::Color::new(0xFFFFFF, 1.0));
                if let Some(qr) = &qv.qr {
                    let quiet = 10.0f32;
                    let cell = ((qr_sz - quiet * 2.0) / qr.size.max(1) as f32).floor().max(1.0);
                    let total_w = cell * qr.size as f32;
                    let ox = qr_l + (qr_sz - total_w) * 0.5;
                    let oy = qr_t + (qr_sz - total_w) * 0.5;
                    if let Some(black) = self.overlay_brush(0x000000, 1.0) {
                        for r in 0..qr.size {
                            for c in 0..qr.size {
                                if qr.get(r, c) {
                                    let mr = theme::rect(
                                        ox + c as f32 * cell,
                                        oy + r as f32 * cell,
                                        ox + (c + 1) as f32 * cell,
                                        oy + (r + 1) as f32 * cell,
                                    );
                                    unsafe { target.FillRectangle(&mr, &black) };
                                }
                            }
                        }
                    }
                }
                self.draw_string(
                    &qv.url,
                    FontRole::Micro,
                    TextAlign::Center,
                    theme::rect(card.left + pad, qr_card.bottom + 8.0, card.right - pad, qr_card.bottom + 28.0),
                    ColorToken::TextSecondary,
                    true,
                    true,
                );
                self.draw_button(
                    primary_rc,
                    crate::ui::i18n::t("qs_qr.regenerate"),
                    ButtonKind::Primary,
                    UiState::Rest,
                    model.modal_focused_btn == 0,
                    true,
                    false,
                );
                self.draw_button(
                    secondary_rc,
                    crate::ui::i18n::t("job.close"),
                    ButtonKind::Secondary,
                    UiState::Rest,
                    model.modal_focused_btn == 1,
                    true,
                    false,
                );
            }
            FluentModalKind::GoogleAccount => {
                let ga = &model.modal_google_account;
                self.draw_string(
                    crate::ui::i18n::t("google.modal.title"),
                    FontRole::Title,
                    TextAlign::Leading,
                    theme::rect(card.left + pad, card.top + 16.0, extra_rc.left - 8.0, card.top + 46.0),
                    ColorToken::TextPrimary,
                    true,
                    true,
                );
                let top_lbl = crate::ui::i18n::t(if ga.signed_in {
                    "google.modal.sign_out"
                } else {
                    "google.modal.import_json"
                });
                let top_hov = model.cursor_inside && theme::contains(extra_rc, model.cursor_x, model.cursor_y);
                self.fill_round_rect(
                    extra_rc,
                    theme::RADIUS_SM,
                    if top_hov { ColorToken::SurfaceHover } else { ColorToken::Surface },
                );
                self.stroke_round_rect(
                    extra_rc,
                    theme::RADIUS_SM,
                    if ga.signed_in { ColorToken::Danger } else { ColorToken::BorderControl },
                    1.0,
                );
                self.draw_string_fit(
                    top_lbl,
                    FontRole::CaptionStrong,
                    TextAlign::Center,
                    extra_rc,
                    if ga.signed_in { ColorToken::Danger } else { ColorToken::TextPrimary },
                    FitMode::Shrink,
                );
                if ga.signed_in {
                    let who = crate::ui::i18n::fill_template(
                        crate::ui::i18n::t("google.modal.signed_in_as"),
                        &[&ga.name, &ga.email],
                    );
                    self.draw_string(
                        &who,
                        FontRole::BodyStrong,
                        TextAlign::Leading,
                        theme::rect(card.left + pad, card.top + 52.0, card.right - pad, card.top + 74.0),
                        ColorToken::Accent,
                        true,
                        true,
                    );
                    let folder_hdr = format!("Google Drive / {} ({})", ga.folder_name, ga.files.len());
                    self.draw_string(
                        &folder_hdr,
                        FontRole::Caption,
                        TextAlign::Leading,
                        theme::rect(card.left + pad, card.top + 80.0, presets[1].left - 8.0, card.top + 104.0),
                        ColorToken::TextSecondary,
                        true,
                        true,
                    );
                    let ref_hov = model.cursor_inside && theme::contains(presets[1], model.cursor_x, model.cursor_y);
                    self.fill_round_rect(
                        presets[1],
                        theme::RADIUS_SM,
                        if ref_hov { ColorToken::SurfaceHover } else { ColorToken::Surface },
                    );
                    self.stroke_round_rect(presets[1], theme::RADIUS_SM, ColorToken::BorderControl, 1.0);
                    self.draw_string_fit(
                        crate::ui::i18n::t("google.modal.refresh_files"),
                        FontRole::CaptionStrong,
                        TextAlign::Center,
                        presets[1],
                        ColorToken::TextPrimary,
                        FitMode::Shrink,
                    );
                    let list_rc = presets[0];
                    self.fill_round_rect(list_rc, theme::RADIUS_MD, ColorToken::SurfaceSunken);
                    self.stroke_round_rect(list_rc, theme::RADIUS_MD, ColorToken::BorderSubtle, 1.0);
                    if ga.files.is_empty() {
                        self.draw_string_fit(
                            crate::ui::i18n::t("google.modal.empty_folder"),
                            FontRole::Caption,
                            TextAlign::Center,
                            theme::inset(list_rc, 14.0),
                            ColorToken::TextSecondary,
                            FitMode::Wrap,
                        );
                    } else {
                        let row_h = 30.0f32;
                        let max_rows = ((theme::height(list_rc) - 8.0) / row_h).floor().max(1.0) as usize;
                        for (i, f) in ga.files.iter().take(max_rows).enumerate() {
                            let ry = list_rc.top + 4.0 + i as f32 * row_h;
                            let r = theme::rect(list_rc.left + 6.0, ry, list_rc.right - 6.0, ry + row_h - 2.0);
                            let is_sel = ga.selected == Some(i);
                            if is_sel {
                                self.fill_round_rect(r, theme::RADIUS_SM, ColorToken::Accent);
                            }
                            let sz = crate::core::browser::format_bytes(f.size);
                            self.draw_string(
                                &f.name,
                                FontRole::Body,
                                TextAlign::Leading,
                                theme::rect(r.left + 10.0, r.top, r.right - 88.0, r.bottom),
                                if is_sel { ColorToken::TextOnAccent } else { ColorToken::TextPrimary },
                                true,
                                true,
                            );
                            self.draw_string(
                                &sz,
                                FontRole::Caption,
                                TextAlign::Trailing,
                                theme::rect(r.right - 84.0, r.top, r.right - 10.0, r.bottom),
                                if is_sel { ColorToken::TextOnAccent } else { ColorToken::TextSecondary },
                                true,
                                false,
                            );
                        }
                    }
                    if !ga.status.is_empty() {
                        self.draw_string(
                            &ga.status,
                            FontRole::Caption,
                            TextAlign::Leading,
                            theme::rect(card.left + pad, list_rc.bottom + 4.0, card.right - pad, primary_rc.top - 6.0),
                            ColorToken::TextSecondary,
                            true,
                            true,
                        );
                    }
                    let can_pull = ga.selected.is_some() && !ga.files.is_empty();
                    self.draw_button(
                        primary_rc,
                        crate::ui::i18n::t("google.modal.pull_selected"),
                        ButtonKind::Primary,
                        if can_pull { UiState::Rest } else { UiState::Disabled },
                        model.modal_focused_btn == 0,
                        can_pull,
                        false,
                    );
                    self.draw_button(
                        secondary_rc,
                        crate::ui::i18n::t("job.close"),
                        ButtonKind::Secondary,
                        UiState::Rest,
                        model.modal_focused_btn == 1,
                        true,
                        false,
                    );
                } else {
                    self.draw_string_fit(
                        crate::ui::i18n::t("google.modal.subtitle_off"),
                        FontRole::Body,
                        TextAlign::Leading,
                        theme::rect(card.left + pad, card.top + 56.0, card.right - pad, card.top + 106.0),
                        ColorToken::TextSecondary,
                        FitMode::Wrap,
                    );
                    let badge_rc = theme::rect(card.left + pad, card.top + 118.0, card.right - pad, card.top + 150.0);
                    self.fill_round_rect(badge_rc, theme::RADIUS_SM, ColorToken::SurfaceSunken);
                    self.stroke_round_rect(
                        badge_rc,
                        theme::RADIUS_SM,
                        if ga.client_configured { ColorToken::Success } else { ColorToken::BorderControl },
                        1.0,
                    );
                    self.draw_string(
                        crate::ui::i18n::t(if ga.client_configured {
                            "google.modal.client_ready"
                        } else {
                            "google.modal.client_missing"
                        }),
                        FontRole::BodyStrong,
                        TextAlign::Center,
                        badge_rc,
                        if ga.client_configured { ColorToken::Success } else { ColorToken::TextSecondary },
                        true,
                        true,
                    );
                    self.draw_string_fit(
                        crate::ui::i18n::t("google.modal.setup_hint"),
                        FontRole::Caption,
                        TextAlign::Leading,
                        theme::rect(card.left + pad, card.top + 166.0, card.right - pad, card.top + 260.0),
                        ColorToken::TextSecondary,
                        FitMode::Wrap,
                    );
                    if !ga.status.is_empty() {
                        self.draw_string_fit(
                            &ga.status,
                            FontRole::CaptionStrong,
                            TextAlign::Leading,
                            theme::rect(card.left + pad, card.top + 270.0, card.right - pad, primary_rc.top - 10.0),
                            ColorToken::Accent,
                            FitMode::Wrap,
                        );
                    }
                    let primary_lbl = if ga.signing_in {
                        crate::ui::i18n::t("google.modal.signing_in")
                    } else if ga.client_configured {
                        crate::ui::i18n::t("google.modal.sign_in")
                    } else {
                        crate::ui::i18n::t("google.modal.import_json")
                    };
                    self.draw_button(
                        primary_rc,
                        primary_lbl,
                        ButtonKind::Primary,
                        if ga.signing_in { UiState::Disabled } else { UiState::Rest },
                        model.modal_focused_btn == 0,
                        !ga.signing_in,
                        false,
                    );
                    self.draw_button(
                        secondary_rc,
                        crate::ui::i18n::t("job.close"),
                        ButtonKind::Secondary,
                        UiState::Rest,
                        model.modal_focused_btn == 1,
                        true,
                        false,
                    );
                }
            }
            FluentModalKind::DiagnosticsTroubleshooter => {
                use crate::platform::troubleshooter::{CheckStatus, TroubleshooterFix};
                use crate::ui::i18n::t;
                let dm = &model.modal_diagnostics;
                self.draw_string(
                    t("diag.title"),
                    FontRole::Subtitle,
                    TextAlign::Leading,
                    theme::rect(card.left + pad, card.top + 16.0, extra_rc.left - 12.0, card.top + 44.0),
                    ColorToken::TextPrimary,
                    true,
                    true,
                );
                self.draw_string(
                    t("diag.subtitle"),
                    FontRole::Caption,
                    TextAlign::Leading,
                    theme::rect(card.left + pad, card.top + 44.0, card.right - pad, card.top + 64.0),
                    ColorToken::TextSecondary,
                    true,
                    true,
                );
                self.draw_button(
                    extra_rc,
                    t("diag.rescan"),
                    ButtonKind::Secondary,
                    UiState::Rest,
                    false,
                    !dm.running,
                    false,
                );
                let body_t = card.top + 72.0;
                let body_b = primary_rc.top - 28.0;
                if dm.running {
                    self.draw_string(
                        t("diag.running"),
                        FontRole::Body,
                        TextAlign::Center,
                        theme::rect(card.left + pad, body_t, card.right - pad, body_b),
                        ColorToken::TextSecondary,
                        false,
                        false,
                    );
                } else {
                    let row_h = 52.0f32;
                    for (idx, item) in dm.items.iter().take(6).enumerate() {
                        let ry = body_t + (idx as f32) * (row_h + 6.0);
                        if ry + row_h > body_b {
                            break;
                        }
                        let row_rc = theme::rect(card.left + pad, ry, card.right - pad, ry + row_h);
                        self.fill_round_rect(row_rc, theme::RADIUS_MD, ColorToken::Surface);
                        self.stroke_round_rect(row_rc, theme::RADIUS_MD, ColorToken::BorderSubtle, 1.0);
                        let dot_tok = match item.status {
                            CheckStatus::Ok => ColorToken::Success,
                            CheckStatus::Warning => ColorToken::Warning,
                            CheckStatus::Error => ColorToken::Danger,
                        };
                        self.fill_round_rect(
                            theme::rect(row_rc.left + 12.0, ry + 18.0, row_rc.left + 22.0, ry + 28.0),
                            5.0,
                            dot_tok,
                        );
                        let has_fix = item.fix != TroubleshooterFix::None;
                        let text_r = if has_fix { row_rc.right - 154.0 } else { row_rc.right - 12.0 };
                        self.draw_string(
                            t(item.title_key),
                            FontRole::BodyStrong,
                            TextAlign::Leading,
                            theme::rect(row_rc.left + 32.0, ry + 6.0, text_r, ry + 26.0),
                            ColorToken::TextPrimary,
                            true,
                            true,
                        );
                        self.draw_string(
                            &item.detail,
                            FontRole::Caption,
                            TextAlign::Leading,
                            theme::rect(row_rc.left + 32.0, ry + 26.0, text_r, ry + 46.0),
                            ColorToken::TextSecondary,
                            true,
                            true,
                        );
                        if has_fix {
                            let fix_lbl = match item.fix {
                                TroubleshooterFix::ResetRenderCache => t("diag.fix.reset_render"),
                                TroubleshooterFix::SwitchCpuSafeMode => t("diag.fix.cpu_safe"),
                                TroubleshooterFix::FixFirewall => t("diag.fix.firewall"),
                                TroubleshooterFix::ClearSmbCache => t("diag.fix.clear_smb"),
                                TroubleshooterFix::BackupResetCorruptConfig => t("diag.fix.reset_config"),
                                TroubleshooterFix::RelaunchElevated => t("diag.fix.elevate"),
                                TroubleshooterFix::OpenLogFolder => t("diag.fix.open_logs"),
                                TroubleshooterFix::None => "",
                            };
                            let fix_rc = theme::rect(row_rc.right - 146.0, ry + 11.0, row_rc.right - 10.0, ry + 41.0);
                            self.draw_button(
                                fix_rc,
                                fix_lbl,
                                ButtonKind::Secondary,
                                self.state_for(UiHit::DiagFixItem(idx), true, model),
                                false,
                                true,
                                false,
                            );
                        }
                    }
                }
                if !dm.status_line.is_empty() {
                    self.draw_string(
                        &dm.status_line,
                        FontRole::Caption,
                        TextAlign::Leading,
                        theme::rect(card.left + pad, primary_rc.top - 24.0, card.right - pad, primary_rc.top - 4.0),
                        ColorToken::Accent,
                        true,
                        true,
                    );
                }
                self.draw_button(
                    primary_rc,
                    t("diag.export_zip"),
                    ButtonKind::Primary,
                    UiState::Rest,
                    model.modal_focused_btn == 0,
                    !dm.running,
                    false,
                );
                self.draw_button(
                    secondary_rc,
                    t("job.close"),
                    ButtonKind::Secondary,
                    UiState::Rest,
                    model.modal_focused_btn == 1,
                    true,
                    false,
                );
            }
            FluentModalKind::ShortcutsHelp => {
                use crate::ui::i18n::t;
                self.draw_string(
                    t("shortcuts.title"),
                    FontRole::Subtitle,
                    TextAlign::Leading,
                    theme::rect(card.left + pad, card.top + 16.0, card.right - pad, card.top + 44.0),
                    ColorToken::TextPrimary,
                    true,
                    true,
                );
                self.draw_string(
                    t("shortcuts.hint"),
                    FontRole::Caption,
                    TextAlign::Leading,
                    theme::rect(card.left + pad, card.top + 44.0, card.right - pad, card.top + 64.0),
                    ColorToken::TextSecondary,
                    true,
                    true,
                );
                let shortcuts = [
                    ("Ctrl + K", "Command Palette / Search"),
                    ("Ctrl + /", "Keyboard Shortcuts"),
                    ("Ctrl + Shift + M", "Toggle Compact Mini-Mode"),
                    ("Ctrl + V", "Paste Files / Remote URLs into Queue"),
                    ("Ctrl + R", "Quick & Recent Folders"),
                    ("Ctrl + H", "Toggle Hidden Files in Browser"),
                    ("Space", "Toggle Quick File Inspector in Browser"),
                    ("Esc", "Close Modal / Popover / Dropdown"),
                ];
                for (i, (keys, desc)) in shortcuts.iter().enumerate() {
                    let y = card.top + 74.0 + (i as f32) * 34.0;
                    if y + 30.0 > primary_rc.top - 10.0 {
                        break;
                    }
                    let row = theme::rect(card.left + pad, y, card.right - pad, y + 30.0);
                    if i % 2 == 0 {
                        self.fill_round_rect(row, theme::RADIUS_SM, ColorToken::Surface);
                    }
                    let key_rc = theme::rect(row.left + 8.0, y + 3.0, row.left + 150.0, y + 27.0);
                    self.fill_round_rect(key_rc, theme::RADIUS_SM, ColorToken::AccentSubtle);
                    self.draw_string(keys, FontRole::CaptionStrong, TextAlign::Center, key_rc, ColorToken::Accent, false, true);
                    self.draw_string(
                        desc,
                        FontRole::Body,
                        TextAlign::Leading,
                        theme::rect(key_rc.right + 12.0, y, row.right - 8.0, y + 30.0),
                        ColorToken::TextPrimary,
                        true,
                        true,
                    );
                }
                self.draw_button(
                    secondary_rc,
                    t("job.close"),
                    ButtonKind::Primary,
                    UiState::Rest,
                    true,
                    true,
                    false,
                );
            }
            FluentModalKind::None => {}
        }

        // Keyboard focus ring inside Fluent Modals (Tab / Left / Right)
        if model.focus_visible {
            let focus_rc = match model.modal_kind {
                FluentModalKind::SpeedLimit => match model.modal_focused_btn {
                    0 => Some(primary_rc),
                    1 => Some(secondary_rc),
                    n if (2..7).contains(&n) => presets.get(n - 2).copied(),
                    _ => Some(primary_rc),
                },
                FluentModalKind::About => Some(secondary_rc),
                FluentModalKind::DirectCodeShow => Some(if model.modal_focused_btn == 0 { primary_rc } else { secondary_rc }),
                FluentModalKind::ShareCodeShow | FluentModalKind::LanIncomingOffer => {
                    match model.modal_focused_btn {
                        0 => Some(primary_rc),
                        1 => Some(secondary_rc),
                        2 => Some(extra_rc),
                        _ => Some(primary_rc),
                    }
                }
                FluentModalKind::ShareCodeEnter
                | FluentModalKind::DirectPinEnter
                | FluentModalKind::ShareCodeDetected
                | FluentModalKind::ConfirmTransfer
                | FluentModalKind::ListEditor
                | FluentModalKind::SmbSharePicker
                | FluentModalKind::JobManager
                | FluentModalKind::QuickMount
                | FluentModalKind::PhoneWebRemote
                | FluentModalKind::QuickFolders
                | FluentModalKind::QuickShareQr
                | FluentModalKind::GoogleAccount
                | FluentModalKind::DiagnosticsTroubleshooter
                | FluentModalKind::ShortcutsHelp => {
                    match model.modal_focused_btn {
                        0 => Some(primary_rc),
                        _ => Some(secondary_rc),
                    }
                }
                FluentModalKind::None => None,
            };
            if let Some(rc) = focus_rc {
                if !theme::is_empty(rc) {
                    self.draw_focus_ring(theme::inset(rc, -2.0), theme::RADIUS_SM);
                }
            }
        }
    }

    /// Windows 11 / DirectX Fluent Reveal Lighting: uses a cached GPU `ID2D1RadialGradientBrush`
    /// clipped via `PushAxisAlignedClip` with zero per-frame allocations (`SetCenter` +
    /// `SetOpacity`) plus a subtle pointer-following border highlight.
    fn draw_fluent_reveal_glow(&self, bounds: D2D_RECT_F, radius: f32, model: &UiModel, peak_alpha: f32) {
        if model.reduced_motion || !model.cursor_inside || theme::is_empty(bounds) {
            return;
        }
        let margin = 110.0;
        if model.cursor_x < bounds.left - margin
            || model.cursor_x > bounds.right + margin
            || model.cursor_y < bounds.top - margin
            || model.cursor_y > bounds.bottom + margin
        {
            return;
        }
        let (Some(target), Some(brush)) = (self.target.as_ref(), self.reveal_brush.as_ref()) else {
            return;
        };
        let _clip = AxisClip::new(target, bounds);
        unsafe {
            brush.SetCenter(D2D_POINT_2F {
                x: model.cursor_x,
                y: model.cursor_y,
            });
            brush.SetOpacity(peak_alpha.clamp(0.0, 1.0));
            let rr = windows::Win32::Graphics::Direct2D::D2D1_ROUNDED_RECT {
                rect: bounds,
                radiusX: radius,
                radiusY: radius,
            };
            target.FillRoundedRectangle(&rr, brush);
            // Subtle Reveal border highlight clipped to the control bounds.
            brush.SetOpacity((peak_alpha * 1.65).clamp(0.0, 0.55));
            target.DrawRoundedRectangle(&rr, brush, 1.2, None);
        }
    }

    /// Computes the onboarding callout card and interactive button rects for hit-testing and drawing.
    pub fn onboarding_card_rects(client: D2D_RECT_F, spotlight: D2D_RECT_F) -> (D2D_RECT_F, D2D_RECT_F, D2D_RECT_F, D2D_RECT_F, [D2D_RECT_F; 6]) {
        let cw = (client.right - client.left).max(320.0);
        let ch = (client.bottom - client.top).max(260.0);
        let card_w = (cw * 0.48).clamp(340.0, 480.0);
        let card_h = 214.0f32;
        let spot_cy = if theme::is_empty(spotlight) {
            ch * 0.25
        } else {
            (spotlight.top + spotlight.bottom) * 0.5
        };
        let card_x = (client.left + (cw - card_w) * 0.5).max(client.left + 20.0);
        // Place callout below spotlight if spotlight is in top half, otherwise above/center
        let card_y = if spot_cy < ch * 0.48 {
            (spotlight.bottom + 74.0).clamp(client.top + 110.0, client.bottom - card_h - 32.0)
        } else {
            (spotlight.top - card_h - 74.0).clamp(client.top + 64.0, client.bottom - card_h - 32.0)
        };
        let card = theme::rect(card_x, card_y, card_x + card_w, card_y + card_h);
        let btn_y1 = card.bottom - 42.0;
        let btn_y2 = card.bottom - 14.0;
        let skip_rc = theme::rect(card.left + 16.0, btn_y1, card.left + 84.0, btn_y2);
        let next_rc = theme::rect(card.right - 104.0, btn_y1, card.right - 16.0, btn_y2);
        let prev_rc = theme::rect(next_rc.left - 84.0, btn_y1, next_rc.left - 8.0, btn_y2);
        let dots_total_w = 6.0 * 16.0;
        let dots_start_x = (card.left + card.right - dots_total_w) * 0.5;
        let dots_y = card.bottom - 62.0;
        let mut dots = [theme::EMPTY_RECT; 6];
        for i in 0..6 {
            let x = dots_start_x + i as f32 * 16.0;
            dots[i] = theme::rect(x, dots_y, x + 12.0, dots_y + 12.0);
        }
        (card, skip_rc, prev_rc, next_rc, dots)
    }

    /// First-Start Interactive Coach-Mark Spotlight Onboarding Guide (Direct2D dark scrim cutout,
    /// breathing Accent halo, curved Bezier arrow, callout card, and 6 clickable pagination dots).
    fn draw_fluent_onboarding_guide(&self, layout: &Layout, model: &UiModel) {
        let (Some(target), Some(factory)) = (self.target.as_ref(), self.factory.as_ref()) else {
            return;
        };
        let client = layout.client;
        let spot = if theme::is_empty(model.onboarding_spotlight) {
            layout.new_transfer_btn
        } else {
            model.onboarding_spotlight
        };
        let pad = 6.0f32;
        let cutout = theme::rect(
            (spot.left - pad).max(client.left + 2.0),
            (spot.top - pad).max(client.top + 2.0),
            (spot.right + pad).min(client.right - 2.0),
            (spot.bottom + pad).min(client.bottom - 2.0),
        );

        // 1. Dark 74% scrim with real Direct2D rounded-rect spotlight cutout (CombineWithGeometry EXCLUDE)
        use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
        let scrim_color = D2D1_COLOR_F {
            r: 0.04,
            g: 0.05,
            b: 0.07,
            a: 0.74,
        };
        unsafe {
            if let (Ok(scrim_brush), Ok(full_geo), Ok(cut_geo), Ok(combined)) = (
                target.CreateSolidColorBrush(&scrim_color, None),
                factory.CreateRectangleGeometry(&client),
                factory.CreateRoundedRectangleGeometry(
                    &windows::Win32::Graphics::Direct2D::D2D1_ROUNDED_RECT {
                        rect: cutout,
                        radiusX: 10.0,
                        radiusY: 10.0,
                    },
                ),
                factory.CreatePathGeometry(),
            ) {
                if let Ok(sink) = combined.Open() {
                    let _ = full_geo.CombineWithGeometry(
                        &cut_geo,
                        windows::Win32::Graphics::Direct2D::D2D1_COMBINE_MODE_EXCLUDE,
                        None,
                        0.25,
                        &sink,
                    );
                    let _ = sink.Close();
                    target.FillGeometry(&combined, &scrim_brush, None);
                }
            }

            // 2. Breathing Accent halo ring around spotlight cutout
            let pulse = 0.5 + 0.5 * (model.onboarding_pulse_phase * std::f32::consts::TAU).sin();
            let accent = self
                .brush(ColorToken::Accent)
                .map(|b| b.GetColor())
                .unwrap_or(D2D1_COLOR_F { r: 0.2, g: 0.65, b: 1.0, a: 1.0 });
            let halo_color = D2D1_COLOR_F {
                r: accent.r,
                g: accent.g,
                b: accent.b,
                a: 0.55 + 0.40 * pulse,
            };
            if let Ok(halo_brush) = target.CreateSolidColorBrush(&halo_color, None) {
                let expand = 2.0 + 3.0 * pulse;
                let rr = windows::Win32::Graphics::Direct2D::D2D1_ROUNDED_RECT {
                    rect: theme::rect(
                        cutout.left - expand,
                        cutout.top - expand,
                        cutout.right + expand,
                        cutout.bottom + expand,
                    ),
                    radiusX: 12.0,
                    radiusY: 12.0,
                };
                target.DrawRoundedRectangle(&rr, &halo_brush, 2.2, None);
            }
        }

        // 3. Callout card + curved Direct2D Quadratic Bezier arrow pointing to spotlight
        let (card, skip_rc, prev_rc, next_rc, dots) = Self::onboarding_card_rects(client, cutout);
        let spot_cx = (cutout.left + cutout.right) * 0.5;
        let spot_cy = (cutout.top + cutout.bottom) * 0.5;
        let card_cx = (card.left + card.right) * 0.5;
        let start_pt = if spot_cy < card.top {
            D2D_POINT_2F { x: card_cx, y: card.top - 4.0 }
        } else {
            D2D_POINT_2F { x: card_cx, y: card.bottom + 4.0 }
        };
        let end_pt = if spot_cy < card.top {
            D2D_POINT_2F { x: spot_cx, y: cutout.bottom + 10.0 }
        } else {
            D2D_POINT_2F { x: spot_cx, y: cutout.top - 10.0 }
        };
        let ctrl_pt = D2D_POINT_2F {
            x: start_pt.x + (end_pt.x - start_pt.x) * 0.25,
            y: end_pt.y + (start_pt.y - end_pt.y) * 0.35,
        };

        unsafe {
            let arrow_color = D2D1_COLOR_F { r: 0.96, g: 0.98, b: 1.0, a: 0.95 };
            if let (Ok(arrow_brush), Ok(path_geo)) = (
                target.CreateSolidColorBrush(&arrow_color, None),
                factory.CreatePathGeometry(),
            ) {
                if let Ok(sink) = path_geo.Open() {
                    sink.BeginFigure(
                        start_pt,
                        windows::Win32::Graphics::Direct2D::Common::D2D1_FIGURE_BEGIN_HOLLOW,
                    );
                    sink.AddQuadraticBezier(&windows::Win32::Graphics::Direct2D::D2D1_QUADRATIC_BEZIER_SEGMENT {
                        point1: ctrl_pt,
                        point2: end_pt,
                    });
                    sink.EndFigure(windows::Win32::Graphics::Direct2D::Common::D2D1_FIGURE_END_OPEN);
                    let _ = sink.Close();
                    target.DrawGeometry(&path_geo, &arrow_brush, 2.6, None);
                }
                // Arrowhead triangle aligned to tangent (end_pt - ctrl_pt)
                let dx = end_pt.x - ctrl_pt.x;
                let dy = end_pt.y - ctrl_pt.y;
                let len = (dx * dx + dy * dy).sqrt().max(1.0);
                let ux = dx / len;
                let uy = dy / len;
                let px = -uy;
                let py = ux;
                let tip = end_pt;
                let left_wing = D2D_POINT_2F {
                    x: tip.x - ux * 11.0 + px * 6.0,
                    y: tip.y - uy * 11.0 + py * 6.0,
                };
                let right_wing = D2D_POINT_2F {
                    x: tip.x - ux * 11.0 - px * 6.0,
                    y: tip.y - uy * 11.0 - py * 6.0,
                };
                if let Ok(head_geo) = factory.CreatePathGeometry() {
                    if let Ok(sink) = head_geo.Open() {
                        sink.BeginFigure(
                            tip,
                            windows::Win32::Graphics::Direct2D::Common::D2D1_FIGURE_BEGIN_FILLED,
                        );
                        sink.AddLine(left_wing);
                        sink.AddLine(right_wing);
                        sink.EndFigure(windows::Win32::Graphics::Direct2D::Common::D2D1_FIGURE_END_CLOSED);
                        let _ = sink.Close();
                        target.FillGeometry(&head_geo, &arrow_brush, None);
                    }
                }
            }
        }

        // 4. Floating callout card
        self.fill_round_rect(card, theme::RADIUS_LG, ColorToken::SurfaceRaised);
        self.stroke_round_rect(card, theme::RADIUS_LG, ColorToken::Accent, 1.4);

        let step = model.onboarding_step.min(5);
        let step_badge = format!("{} / 6", step + 1);
        let (title_key, body_key) = match step {
            0 => ("guide.step1.title", "guide.step1.body"),
            1 => ("guide.step2.title", "guide.step2.body"),
            2 => ("guide.step3.title", "guide.step3.body"),
            3 => ("guide.step4.title", "guide.step4.body"),
            4 => ("guide.step5.title", "guide.step5.body"),
            _ => ("guide.step6.title", "guide.step6.body"),
        };

        self.draw_string(
            &step_badge,
            FontRole::Micro,
            TextAlign::Leading,
            theme::rect(card.left + 18.0, card.top + 12.0, card.left + 80.0, card.top + 28.0),
            ColorToken::Accent,
            false,
            false,
        );
        self.draw_string(
            crate::ui::i18n::tf(title_key),
            FontRole::BodyStrong,
            TextAlign::Leading,
            theme::rect(card.left + 18.0, card.top + 30.0, card.right - 18.0, card.top + 56.0),
            ColorToken::TextPrimary,
            true,
            false,
        );
        self.draw_string_fit(
            crate::ui::i18n::tf(body_key),
            FontRole::Body,
            TextAlign::Leading,
            theme::rect(card.left + 18.0, card.top + 60.0, card.right - 18.0, card.bottom - 70.0),
            ColorToken::TextSecondary,
            FitMode::Wrap,
        );

        // 5. Pagination dots (6 steps, hover-responsive)
        for (i, dot_rc) in dots.iter().enumerate() {
            let active = i == step;
            let dot_hov = model.onboarding_hover == 10 + i as u8;
            let r = if active {
                4.5
            } else if dot_hov {
                4.2
            } else {
                3.0
            };
            let cx = (dot_rc.left + dot_rc.right) * 0.5;
            let cy = (dot_rc.top + dot_rc.bottom) * 0.5;
            self.fill_round_rect(
                theme::rect(cx - r, cy - r, cx + r, cy + r),
                r,
                if active {
                    ColorToken::Accent
                } else if dot_hov {
                    ColorToken::AccentHover
                } else {
                    ColorToken::BorderControl
                },
            );
        }

        // 6. Action buttons: Skip, Back (if step > 0), Next / Get Started (with clear hover/press lighting)
        let skip_hov = model.onboarding_hover == 1;
        let skip_press = model.onboarding_pressed == 1;
        self.fill_round_rect(
            skip_rc,
            theme::RADIUS_SM,
            if skip_press {
                ColorToken::SurfaceRaised
            } else if skip_hov {
                ColorToken::SurfaceHover
            } else {
                ColorToken::Surface
            },
        );
        if skip_hov || skip_press {
            self.stroke_round_rect(skip_rc, theme::RADIUS_SM, ColorToken::BorderControl, 1.0);
            self.draw_fluent_reveal_glow(skip_rc, theme::RADIUS_SM, model, 0.16);
        }
        self.draw_string(
            crate::ui::i18n::tf("guide.skip"),
            FontRole::Body,
            TextAlign::Center,
            skip_rc,
            if skip_hov {
                ColorToken::TextPrimary
            } else {
                ColorToken::TextSecondary
            },
            false,
            false,
        );
        if step > 0 {
            let prev_hov = model.onboarding_hover == 2;
            let prev_press = model.onboarding_pressed == 2;
            self.fill_round_rect(
                prev_rc,
                theme::RADIUS_SM,
                if prev_press {
                    ColorToken::SurfaceRaised
                } else if prev_hov {
                    ColorToken::SurfaceHover
                } else {
                    ColorToken::Surface
                },
            );
            self.stroke_round_rect(
                prev_rc,
                theme::RADIUS_SM,
                if prev_hov {
                    ColorToken::Accent
                } else {
                    ColorToken::BorderControl
                },
                if prev_hov { 1.4 } else { 1.0 },
            );
            if prev_hov {
                self.draw_fluent_reveal_glow(prev_rc, theme::RADIUS_SM, model, 0.16);
            }
            self.draw_string(
                crate::ui::i18n::tf("guide.prev"),
                FontRole::Body,
                TextAlign::Center,
                prev_rc,
                ColorToken::TextPrimary,
                false,
                false,
            );
        }
        let next_hov = model.onboarding_hover == 3;
        let next_press = model.onboarding_pressed == 3;
        self.fill_round_rect(
            next_rc,
            theme::RADIUS_SM,
            if next_press {
                ColorToken::AccentPressed
            } else if next_hov {
                ColorToken::AccentHover
            } else {
                ColorToken::Accent
            },
        );
        if next_hov {
            self.stroke_round_rect(next_rc, theme::RADIUS_SM, ColorToken::TextOnAccent, 1.0);
            self.draw_fluent_reveal_glow(next_rc, theme::RADIUS_SM, model, 0.22);
        }
        self.draw_string(
            crate::ui::i18n::tf(if step >= 5 { "guide.done" } else { "guide.next" }),
            FontRole::BodyStrong,
            TextAlign::Center,
            next_rc,
            ColorToken::TextOnAccent,
            false,
            false,
        );
    }

    fn draw_fluent_history(&self, layout: &Layout, model: &UiModel) {
        self.draw_string(
            crate::ui::i18n::tf("fluent.nav.history"),
            FontRole::PageTitle,
            TextAlign::Leading,
            layout.content_title,
            ColorToken::TextPrimary,
            false,
            false,
        );
        self.draw_string(
            crate::ui::i18n::tf("fluent.history.subtitle"),
            FontRole::Body,
            TextAlign::Leading,
            layout.content_subtitle,
            ColorToken::TextSecondary,
            false,
            false,
        );

        // 5 History Filter Chips (All / Local / Remote / LAN / Failed)
        let filter_keys = [
            "history.filter.all",
            "history.filter.local",
            "history.filter.remote",
            "history.filter.lan",
            "history.filter.failed",
        ];
        for (i, key) in filter_keys.iter().enumerate() {
            let rc = layout.history_filter_chips[i];
            if theme::is_empty(rc) {
                continue;
            }
            let active = model.history_filter == i as u8;
            let hov = model.hovered == UiHit::HistoryFilter(i as u8);
            self.fill_round_rect(
                rc,
                13.0,
                if active {
                    ColorToken::Accent
                } else if hov {
                    ColorToken::SurfaceHover
                } else {
                    ColorToken::Surface
                },
            );
            if !active {
                self.stroke_round_rect(rc, 13.0, ColorToken::BorderSubtle, 1.0);
            }
            self.draw_string(
                crate::ui::i18n::t(key),
                FontRole::Micro,
                TextAlign::Center,
                rc,
                if active { ColorToken::TextOnAccent } else { ColorToken::TextPrimary },
                true,
                false,
            );
        }

        let card_top = (layout.history_filter_chips[0].bottom + 8.0).max(layout.fluent_empty_zone.top);
        let card = theme::rect(
            layout.fluent_empty_zone.left,
            card_top,
            layout.fluent_empty_zone.right,
            layout.fluent_empty_zone.bottom,
        );
        self.fill_round_rect(card, theme::RADIUS_LG, ColorToken::Surface);
        self.stroke_round_rect(
            card,
            theme::RADIUS_LG,
            ColorToken::BorderSubtle,
            theme::STROKE_CONTROL,
        );
        let filtered_history: Vec<&FluentHistoryRow> = model
            .history_rows
            .iter()
            .filter(|r| match model.history_filter {
                1 => !r.target_path.contains("://") && !r.detail.to_ascii_lowercase().contains("lan"),
                2 => r.target_path.contains("://") || r.target_path.starts_with("\\\\"),
                3 => r.detail.to_ascii_lowercase().contains("lan") || r.detail.to_ascii_lowercase().contains("p2p"),
                4 => r.status.to_ascii_lowercase().contains("fail") || r.status.to_ascii_lowercase().contains("err"),
                _ => true,
            })
            .collect();
        let row_h = theme::K_FLUENT_QUEUE_ROW_HEIGHT;
        let history_anim_playing =
            model.history_clear_anim_active || !model.history_removing_rows.is_empty();
        if filtered_history.is_empty() && !history_anim_playing {
            let center_y = (card.top + card.bottom) * 0.5;
            self.draw_string(
                crate::ui::i18n::tf("fluent.history.empty.title"),
                FontRole::Subtitle,
                TextAlign::Center,
                theme::rect(card.left + 24.0, center_y - 30.0, card.right - 24.0, center_y),
                ColorToken::TextPrimary,
                false,
                false,
            );
            self.draw_string(
                crate::ui::i18n::tf("fluent.history.empty.body"),
                FontRole::Body,
                TextAlign::Center,
                theme::rect(card.left + 24.0, center_y + 2.0, card.right - 24.0, center_y + 28.0),
                ColorToken::TextSecondary,
                false,
                false,
            );
        } else if !filtered_history.is_empty() {
            let _clip = {
                let Some(target) = self.target.as_ref() else {
                    return;
                };
                AxisClip::new(target, card)
            };
            let rows = ((theme::height(card) - 16.0) / row_h).floor().max(0.0) as usize;
            for (index, entry) in filtered_history.into_iter().take(rows).enumerate() {
                let top = card.top + 8.0 + index as f32 * row_h;
                let row = theme::rect(card.left, top, card.right, top + row_h);
                let is_selected = model.selected_history_row == index as i32;
                let is_hovered = matches!(
                    model.hovered,
                    UiHit::HistoryRow(i) | UiHit::HistoryOpenExplorer(i) if i == index
                );
                if is_selected {
                    self.fill_rect(row, ColorToken::Selection);
                } else if is_hovered {
                    self.fill_rect(row, ColorToken::SurfaceHover);
                }
                if index > 0 {
                    self.fill_rect(
                        theme::rect(row.left, row.top, row.right, row.top + 1.0),
                        ColorToken::BorderSubtle,
                    );
                }
                let open_btn = theme::rect(row.right - 134.0, row.top + 14.0, row.right - 14.0, row.top + 42.0);
                let has_target = !entry.target_path.is_empty();
                let right_reserve = if has_target { 148.0 } else { 16.0 };
                self.draw_string(
                    &entry.name,
                    FontRole::BodyStrong,
                    TextAlign::Leading,
                    theme::rect(row.left + 16.0, row.top + 8.0, row.right - right_reserve - 260.0, row.top + 30.0),
                    ColorToken::TextPrimary,
                    true,
                    false,
                );
                self.draw_string(
                    &entry.detail,
                    FontRole::Caption,
                    TextAlign::Leading,
                    theme::rect(row.left + 16.0, row.top + 30.0, row.right - right_reserve - 260.0, row.top + 50.0),
                    ColorToken::TextSecondary,
                    true,
                    false,
                );
                let status_right = row.right - right_reserve;
                let size_right = if entry.verified {
                    status_right - 150.0
                } else {
                    status_right - 90.0
                };
                self.draw_string(
                    &entry.size_text,
                    FontRole::Body,
                    TextAlign::Trailing,
                    theme::rect(size_right - 100.0, row.top + 16.0, size_right, row.top + 42.0),
                    ColorToken::TextPrimary,
                    false,
                    false,
                );
                if entry.verified {
                    let badge = theme::rect(status_right - 142.0, row.top + 18.0, status_right - 84.0, row.top + 40.0);
                    self.fill_round_rect(badge, theme::RADIUS_SM, ColorToken::AccentSubtle);
                    self.stroke_round_rect(badge, theme::RADIUS_SM, ColorToken::Accent, 1.0);
                    self.draw_string(
                        crate::ui::i18n::tf("fluent.badge.verified"),
                        FontRole::Caption,
                        TextAlign::Center,
                        badge,
                        ColorToken::Accent,
                        false,
                        false,
                    );
                }
                self.draw_string(
                    &entry.status,
                    FontRole::Body,
                    TextAlign::Trailing,
                    theme::rect(status_right - 80.0, row.top + 16.0, status_right - 4.0, row.top + 42.0),
                    ColorToken::TextSecondary,
                    false,
                    false,
                );
                if has_target {
                    let btn_state = self.state_for(UiHit::HistoryOpenExplorer(index), true, model);
                    self.draw_button(
                        open_btn,
                        crate::ui::i18n::tf("history.ctx.reveal"),
                        ButtonKind::Secondary,
                        btn_state,
                        false,
                        true,
                        false,
                    );
                }
            }
        }

        // Slide-out-right animation for removed history rows (always paints even if list is now empty).
        if !model.history_removing_rows.is_empty() {
            if let Some(target) = self.target.as_ref() {
                let _clip = AxisClip::new(target, card);
                let card_w = theme::width(card);
                let danger_rgb = self.palette_colors[self.active_palette].colors
                    [ColorToken::Danger as usize]
                .rgb;
                for rem in &model.history_removing_rows {
                    let t = rem.t.clamp(0.0, 1.0);
                    let ease = 1.0 - (1.0 - t).powi(3);
                    let alpha = (1.0 - ease).clamp(0.0, 1.0);
                    if alpha <= 0.01 {
                        continue;
                    }
                    let dx = ease * (card_w.min(300.0) + 64.0);
                    let top = card.top + 8.0 + rem.visual_row.max(0) as f32 * row_h;
                    if top >= card.bottom {
                        continue;
                    }
                    let shifted = theme::rect(card.left + 8.0 + dx, top + 2.0, card.right - 8.0 + dx, top + row_h - 2.0);
                    if let Some(br) = self.overlay_brush(danger_rgb, 0.16 * alpha) {
                        let rr = D2D1_ROUNDED_RECT { rect: shifted, radiusX: theme::RADIUS_MD, radiusY: theme::RADIUS_MD };
                        unsafe { target.FillRoundedRectangle(&rr, &br); }
                    }
                    self.draw_string(
                        &rem.name,
                        FontRole::Body,
                        TextAlign::Leading,
                        theme::rect(shifted.left + 16.0, shifted.top + 8.0, shifted.right - 16.0, shifted.bottom - 8.0),
                        ColorToken::TextSecondary,
                        true,
                        false,
                    );
                }
            }
        }

        // Centered broom + airflow sweep animation when clearing or removing history (~1.1s timing).
        // Always paints even over the empty state so removing the last item still shows the sweep.
        if model.history_clear_anim_active {
            if let Some(target) = self.target.as_ref() {
                let _clip = AxisClip::new(target, card);
                let t = model.history_clear_anim_t.clamp(0.0, 1.0);
                let ease = if t < 0.5 { 2.0 * t * t } else { 1.0 - (-2.0 * t + 2.0).powi(2) * 0.5 };
                let pal_rgb = |tok: ColorToken| -> u32 {
                    self.palette_colors[self.active_palette].colors[tok as usize].rgb
                };
                // Full-card Surface veil is shown ONLY for bulk Clear (modes 0/1/2).
                // Single-item Remove (mode 255) leaves remaining rows visible beneath the broom.
                if model.history_clear_mode != 255 {
                    let veil_x = card.left + ease * theme::width(card);
                    if veil_x > card.left {
                        if let Some(vb) = self.overlay_brush(pal_rgb(ColorToken::Surface), 0.92) {
                            unsafe { target.FillRectangle(&theme::rect(card.left, card.top, veil_x, card.bottom), &vb); }
                        }
                    }
                }
                // Center the halo, broom, sparkles, and balanced wind streaks visually at (cx, cy).
                let cx = (card.left + card.right) * 0.5;
                let cy = (card.top + card.bottom) * 0.5;
                let alpha = if t < 0.12 {
                    t / 0.12
                } else if t > 0.85 {
                    (1.0 - t) / 0.15
                } else {
                    1.0
                }
                .clamp(0.0, 1.0);
                let sweep_x = cx + (t * std::f32::consts::TAU * 1.35).sin() * 22.0;
                let halo_r = 56.0f32;
                let halo_rc = theme::rect(cx - halo_r, cy - halo_r, cx + halo_r, cy + halo_r);
                let rr = D2D1_ROUNDED_RECT { rect: halo_rc, radiusX: halo_r, radiusY: halo_r };
                if let Some(bg_br) = self.overlay_brush(pal_rgb(ColorToken::AccentSubtle), 0.46 * alpha) {
                    unsafe { target.FillRoundedRectangle(&rr, &bg_br); }
                }
                if let Some(bd_br) = self.overlay_brush(pal_rgb(ColorToken::Accent), 0.56 * alpha) {
                    unsafe { target.DrawRoundedRectangle(&rr, &bd_br, 1.5, None); }
                }
                // Balanced wind flow streaks symmetrically flanking the centered broom.
                if let Some(ab) = self.overlay_brush(pal_rgb(ColorToken::Accent), 0.74 * alpha) {
                    for i in 0..4 {
                        let phase_w = (t * 9.0 + i as f32 * 1.1).sin();
                        let y_off = (i as f32 - 1.5) * 14.0 + phase_w * 3.0;
                        let y = cy + y_off;
                        let lx1 = sweep_x - 16.0 - (i as f32 * 3.0);
                        let lx0 = lx1 - (24.0 + (i as f32 % 2.0) * 10.0);
                        let rx0 = sweep_x + 18.0 + (i as f32 * 3.0);
                        let rx1 = rx0 + (16.0 + (i as f32 % 2.0) * 8.0);
                        unsafe {
                            target.DrawLine(
                                D2D_POINT_2F { x: lx0, y: y + 1.5 },
                                D2D_POINT_2F { x: lx1, y: y - 1.5 },
                                &ab,
                                2.2,
                                self.round_stroke.as_ref(),
                            );
                            if i % 2 == 0 {
                                target.DrawLine(
                                    D2D_POINT_2F { x: rx0, y: y - 1.5 },
                                    D2D_POINT_2F { x: rx1, y: y + 1.5 },
                                    &ab,
                                    1.8,
                                    self.round_stroke.as_ref(),
                                );
                            }
                        }
                    }
                }
                // 3 pulsing four-point sparkles balanced around the broom.
                let sparkle_specs = [
                    (sweep_x - 26.0, cy - 4.0, 8.5f32, 0.0f32),
                    (sweep_x + 24.0, cy - 20.0, 5.5f32, 1.2f32),
                    (sweep_x - 18.0, cy + 18.0, 4.5f32, 2.4f32),
                ];
                if let Some(sb) = self.overlay_brush(pal_rgb(ColorToken::Warning), 0.96 * alpha) {
                    for (sx, sy, base_r, ph) in sparkle_specs {
                        let pulse = 0.72 + 0.35 * (t * 14.0 + ph).sin().abs();
                        let r = base_r * pulse;
                        unsafe {
                            target.DrawLine(D2D_POINT_2F { x: sx - r, y: sy }, D2D_POINT_2F { x: sx + r, y: sy }, &sb, 2.2, None);
                            target.DrawLine(D2D_POINT_2F { x: sx, y: sy - r }, D2D_POINT_2F { x: sx, y: sy + r }, &sb, 2.2, None);
                            let d = r * 0.42;
                            target.DrawLine(D2D_POINT_2F { x: sx - d, y: sy - d }, D2D_POINT_2F { x: sx + d, y: sy + d }, &sb, 1.5, None);
                            target.DrawLine(D2D_POINT_2F { x: sx - d, y: sy + d }, D2D_POINT_2F { x: sx + d, y: sy - d }, &sb, 1.5, None);
                        }
                    }
                }
                // Curved sweeping broom centered on `sweep_x`.
                let tilt = (t * std::f32::consts::TAU * 1.35).cos() * 7.0;
                let hx0 = sweep_x + 10.0 + tilt * 0.7;
                let hy0 = cy - 38.0;
                let hx1 = sweep_x;
                let hy1 = cy - 4.0;
                if let Some(hb) = self.overlay_brush(pal_rgb(ColorToken::TextPrimary), 0.95 * alpha) {
                    unsafe {
                        target.DrawLine(
                            D2D_POINT_2F { x: hx0, y: hy0 },
                            D2D_POINT_2F { x: hx1, y: hy1 },
                            &hb,
                            5.2,
                            self.round_stroke.as_ref(),
                        );
                    }
                }
                if let Some(fb) = self.overlay_brush(pal_rgb(ColorToken::Warning), 0.95 * alpha) {
                    unsafe {
                        target.DrawLine(
                            D2D_POINT_2F { x: hx1 - 11.0, y: hy1 + 3.0 },
                            D2D_POINT_2F { x: hx1 + 11.0, y: hy1 + 6.0 },
                            &fb,
                            5.8,
                            self.round_stroke.as_ref(),
                        );
                    }
                }
                if let Some(bb) = self.overlay_brush(pal_rgb(ColorToken::Accent), 0.95 * alpha) {
                    unsafe {
                        for b in -4..=4 {
                            let bf = b as f32;
                            let top_x = hx1 + bf * 2.3;
                            let top_y = hy1 + 6.0 + bf * 0.4;
                            let curve_left = -6.0 - (4.0 - bf).max(0.0) * 2.8;
                            let bot_x = top_x + curve_left + bf * 3.8 - tilt * 0.85;
                            let bot_y = hy1 + 32.0 - (4.0 - bf).max(0.0) * 1.1 + bf * 0.8;
                            target.DrawLine(
                                D2D_POINT_2F { x: top_x, y: top_y },
                                D2D_POINT_2F { x: bot_x, y: bot_y },
                                &bb,
                                3.0,
                                self.round_stroke.as_ref(),
                            );
                        }
                    }
                }
            }
        }
    }

    /// Computes the clamped DIP rectangle for the draggable Developer Mode HUD.
    pub fn developer_hud_rect(layout: &Layout, hud_pos: Option<(f32, f32)>) -> D2D_RECT_F {
        let hud_w = 446.0f32.min((layout.client.right - layout.client.left - 28.0).max(260.0));
        let hud_h = 116.0f32;
        let max_left = (layout.client.right - hud_w - 8.0).max(8.0);
        let max_top = (layout.client.bottom - hud_h - 8.0).max(8.0);
        let (left, top) = match hud_pos {
            Some((x, y)) => (x.clamp(8.0, max_left), y.clamp(8.0, max_top)),
            None => (
                (layout.client.right - 14.0 - hud_w).max(8.0),
                (layout.client.bottom - 44.0 - hud_h).clamp(46.0, max_top),
            ),
        };
        theme::rect(left, top, left + hud_w, top + hud_h)
    }

    /// Draws the live, draggable, Light/Dark-aware Developer Mode HUD showing verified
    /// Direct2D tier, DXGI adapter, Compute API + live GPU/SIMD dispatch counts, CPU/L3 profile, and DPI.
    fn draw_developer_hud(&self, layout: &Layout, model: &UiModel) {
        let Some(target) = self.target.as_ref() else {
            return;
        };
        let box_rc = Self::developer_hud_rect(layout, model.hud_pos);
        let is_dark = self.active_palette == 1;
        let (bg_rgb, bg_a, bd_rgb, bd_a) = if is_dark {
            (0x0F141Cu32, 0.92f32, 0x4DC2FFu32, 0.78f32)
        } else {
            (0xF5F7FCu32, 0.95f32, 0x0070CCu32, 0.80f32)
        };
        let rr = D2D1_ROUNDED_RECT {
            rect: box_rc,
            radiusX: 8.0,
            radiusY: 8.0,
        };
        if let Some(bg_br) = self.overlay_brush(bg_rgb, bg_a) {
            unsafe { target.FillRoundedRectangle(&rr, &bg_br) };
        }
        if let Some(bd_br) = self.overlay_brush(bd_rgb, bd_a) {
            unsafe { target.DrawRoundedRectangle(&rr, &bd_br, 1.0, None) };
        }

        let edition = if cfg!(feature = "no-activation") {
            "No-Key"
        } else {
            "Standard"
        };
        let sw_tag = if self.is_software_or_remote { " [SW/RDP]" } else { "" };
        let mica_tag = if self
            .d2d_backend
            .as_ref()
            .map(|b| b.uses_composition_alpha)
            .unwrap_or(false)
        {
            " · Mica"
        } else {
            ""
        };
        let compute_api = match crate::platform::gpu_compute::compute_mode() {
            crate::platform::gpu_compute::ComputeMode::Gpu => "D3D11 GPU",
            crate::platform::gpu_compute::ComputeMode::Hybrid => "D3D11 + CPU SIMD",
            crate::platform::gpu_compute::ComputeMode::Cpu => "100% CPU SIMD",
        };
        let gpu_ops = crate::platform::gpu_compute::gpu_dispatch_count();
        let simd_ops = crate::core::simd::simd_dispatch_count();
        let ui_api = if self.dc_target.is_some() {
            "Win32 GDI Blit + DirectWrite"
        } else if self.d2d_backend.is_some() {
            "DXGI SwapChain1 + DirectWrite + DWM"
        } else {
            "Win32 + DirectWrite + DWM"
        };
        let cpu_summary = crate::platform::cpu_info::cpu_capabilities().hud_summary();
        let dpi_pct = ((self.dpi as f32 / 96.0) * 100.0).round() as u32;
        let lines = [
            format!(
                "DEV HUD · SuperCopy v{} ({}) · {}  [drag]",
                env!("SUPERCOPY_VERSION"),
                edition,
                std::env::consts::ARCH
            ),
            format!(
                "Graphics: {} · {}{}{} (#{})",
                self.active_tier.label(),
                self.adapter_name,
                sw_tag,
                mica_tag,
                self.rt_recreate_count
            ),
            format!(
                "Compute:  {} · GPU Ops:{} · SIMD Ops:{}",
                compute_api, gpu_ops, simd_ops
            ),
            format!("CPU/SIMD: {}", cpu_summary),
            format!(
                "UI API:   {} · {}x{} @ {}% · {:.2} ms",
                ui_api, self.pixel_width, self.pixel_height, dpi_pct, self.last_frame_ms
            ),
        ];
        for (i, line) in lines.iter().enumerate() {
            let y = box_rc.top + 8.0 + i as f32 * 20.0;
            let tok = if i == 0 {
                ColorToken::Accent
            } else {
                ColorToken::TextPrimary
            };
            self.draw_string(
                line,
                if i == 0 {
                    FontRole::CaptionStrong
                } else {
                    FontRole::Caption
                },
                TextAlign::Leading,
                theme::rect(box_rc.left + 10.0, y, box_rc.right - 10.0, y + 18.0),
                tok,
                true,
                false,
            );
        }
    }

    /// Composer page: the legacy form/list/options code drawn into the sheet with a translation.
    fn draw_fluent_composer(&self, layout: &Layout, model: &UiModel, rows: &dyn RowSource) {
        let sheet = layout.composer_sheet;
        if theme::is_empty(sheet) {
            return;
        }
        // Dim the full underlying client (including footer) so background controls never distract.
        if let (Some(target), Some(scrim)) = (self.target.as_ref(), self.overlay_brush(0x000000, 0.48)) {
            unsafe { target.FillRectangle(&layout.client, &scrim) };
        }
        self.fill_round_rect(sheet, theme::RADIUS_LG, ColorToken::Surface);
        self.stroke_round_rect(
            sheet,
            theme::RADIUS_LG,
            ColorToken::BorderControl,
            theme::STROKE_CONTROL,
        );

        // Header: page title + Pre-Transfer Space Runway 3-color bar + close control.
        let header_h = theme::K_FLUENT_COMPOSER_HEADER_HEIGHT;
        let title_r = if !model.runway_text.is_empty() {
            sheet.left + 220.0
        } else {
            sheet.right - 60.0
        };
        self.draw_string(
            crate::ui::i18n::tf("fluent.composer.title"),
            FontRole::Subtitle,
            TextAlign::Leading,
            theme::rect(sheet.left + 20.0, sheet.top + 4.0, title_r, sheet.top + header_h),
            ColorToken::TextPrimary,
            true,
            true,
        );
        if !model.runway_text.is_empty() && sheet.right - 64.0 > sheet.left + 320.0 {
            let rw_l = (sheet.right - 330.0).max(sheet.left + 224.0);
            let rw_r = sheet.right - 56.0;
            let bar_rc = theme::rect(rw_l, sheet.top + 26.0, rw_r, sheet.top + 33.0);
            self.draw_string(
                &model.runway_text,
                FontRole::Micro,
                TextAlign::Trailing,
                theme::rect(rw_l - 80.0, sheet.top + 7.0, rw_r, sheet.top + 23.0),
                if model.runway_insufficient {
                    ColorToken::Danger
                } else {
                    ColorToken::TextSecondary
                },
                true,
                false,
            );
            // 3-segment Space Runway bar: Used (neutral) + Queued (Accent or Danger) + Free (track)
            self.fill_round_rect(bar_rc, 3.0, ColorToken::SurfaceSunken);
            let bw = theme::width(bar_rc).max(1.0);
            let used_w = (bw * model.runway_used01.clamp(0.0, 1.0)).min(bw);
            if used_w > 1.0 {
                self.fill_round_rect(
                    theme::rect(bar_rc.left, bar_rc.top, bar_rc.left + used_w, bar_rc.bottom),
                    3.0,
                    ColorToken::TextTertiary,
                );
            }
            let tx_w = (bw * model.runway_transfer01.clamp(0.0, 1.0 - model.runway_used01)).max(if model.runway_insufficient { 10.0 } else { 0.0 });
            if tx_w > 1.0 {
                let tx_l = (bar_rc.left + used_w).min(bar_rc.right - 4.0);
                let tx_r = (tx_l + tx_w).min(bar_rc.right);
                self.fill_round_rect(
                    theme::rect(tx_l, bar_rc.top, tx_r, bar_rc.bottom),
                    3.0,
                    if model.runway_insufficient {
                        ColorToken::Danger
                    } else {
                        ColorToken::Accent
                    },
                );
            }
        }
        self.fill_rect(
            theme::rect(sheet.left, sheet.top + header_h - 1.0, sheet.right, sheet.top + header_h),
            ColorToken::BorderSubtle,
        );
        if !theme::is_empty(layout.composer_close) {
            self.draw_caption_button(
                layout.composer_close,
                UiHit::ComposerClose,
                CaptionGlyph::Close,
                model,
            );
        }

        let Some(composer) = self.composer_layout.as_ref() else {
            return;
        };

        let Some(target) = self.target.as_ref() else {
            return;
        };
        let _clip = AxisClip::new(
            target,
            theme::rect(
                sheet.left,
                sheet.top + header_h,
                sheet.right,
                sheet.bottom,
            ),
        );
        // SAFETY: translating into the sheet keeps every legacy rectangle meaningful as-is.
        let _transform = TransformScope::new(
            target,
            Matrix3x2::translation(sheet.left, sheet.top + header_h),
        );
        self.draw_command_row(composer, model);
        self.draw_form(composer, model);
        self.draw_list(composer, model, rows);
        self.draw_options_rail(composer, model);
        self.draw_composer_footer(composer, model);
    }

    fn draw_composer_footer(&self, layout: &Layout, model: &UiModel) {
        let strip = if !theme::is_empty(layout.action_strip) {
            layout.action_strip
        } else {
            layout.status_strip
        };
        if theme::is_empty(strip) {
            return;
        }
        self.fill_rect(
            theme::rect(
                strip.left,
                strip.top,
                strip.right,
                strip.top + theme::STROKE_DIVIDER,
            ),
            ColorToken::BorderSubtle,
        );

        let action_rect = if !theme::is_empty(layout.action_move) && !theme::is_empty(layout.action_copy) {
            theme::rect(
                layout.action_copy.left,
                layout.action_copy.top,
                layout.action_move.right,
                layout.action_copy.bottom,
            )
        } else {
            layout.action_copy
        };

        let text_r = if !theme::is_empty(action_rect) {
            (action_rect.left - 12.0).max(strip.left + 40.0)
        } else {
            strip.right - 20.0
        };
        let summary_rect = theme::rect(strip.left + 20.0, strip.top + 8.0, text_r, strip.bottom - 8.0);
        if model.running {
            self.draw_string(
                crate::ui::i18n::tf("fluent.composer.running_hint"),
                FontRole::Caption,
                TextAlign::Leading,
                summary_rect,
                ColorToken::Warning,
                true,
                true,
            );
        } else if model.row_count > 0 {
            let summary = format!("{} · {}", model.source_summary, model.transfer_mode_label);
            self.draw_string(
                &summary,
                FontRole::Caption,
                TextAlign::Leading,
                summary_rect,
                ColorToken::TextSecondary,
                true,
                true,
            );
        }

        if !theme::is_empty(action_rect) {
            let (label, kind, enabled) = if model.running {
                (
                    crate::ui::i18n::tf("fluent.composer.add_to_queue"),
                    ButtonKind::Primary,
                    model.row_count > 0 && (!model.destination.trim().is_empty() || model.is_delete || model.is_verify),
                )
            } else if model.is_delete {
                let s = crate::ui::i18n::t("ui.delete");
                (if s.is_empty() { "Delete" } else { s }, ButtonKind::Danger, model.can_start)
            } else if model.is_verify {
                let s = crate::ui::i18n::t("ui.verify_action");
                (if s.is_empty() { "Verify" } else { s }, ButtonKind::Primary, model.can_start)
            } else if model.is_sync {
                let s = crate::ui::i18n::t("ui.sync_action");
                (if s.is_empty() { "Sync" } else { s }, ButtonKind::Primary, model.can_start)
            } else if model.is_move_mode {
                (
                    crate::ui::i18n::tf("fluent.composer.start_move"),
                    ButtonKind::Primary,
                    model.can_start,
                )
            } else {
                (
                    crate::ui::i18n::tf("fluent.composer.start_copy"),
                    ButtonKind::Primary,
                    model.can_start,
                )
            };
            self.draw_button(
                action_rect,
                label,
                kind,
                self.state_for(UiHit::Copy, enabled, model),
                self.is_focused(UiHit::Copy, model),
                enabled,
                false,
            );
        }
    }

    /// Draws the branded `"SuperCopy Pro"` app title with a theme-aware seasonal shimmer accent,
    /// a Nano Banana 3D holiday hat perched over `"S"` (with hover wiggle + click bounce), and a
    /// gently bobbing trailing charm after `"Pro"`. Used in both the title bar and startup splash.
    #[allow(clippy::too_many_arguments)]
    fn draw_branded_app_title(
        &self,
        title: &str,
        font: FontRole,
        align: TextAlign,
        rect: D2D_RECT_F,
        model: &UiModel,
        is_hero: bool,
    ) {
        use crate::ui::seasonal_decor::SeasonalDecorSlot;
        use windows::Win32::Graphics::Direct2D::D2D1_BITMAP_INTERPOLATION_MODE_LINEAR;

        let accessory = model.title_accessory_theme;
        // Draw the brand text cleanly
        self.draw_string(
            title,
            font,
            align,
            rect,
            ColorToken::TextPrimary,
            !is_hero,
            false,
        );

        let Some(acc_theme) = accessory else {
            return;
        };
        let Some(target) = self.target.as_ref() else {
            return;
        };

        // Measure actual rendered title width via DirectWrite when available (fallback to proportional estimate)
        let text_w = self
            .measure_text_width_dip(title, font)
            .unwrap_or_else(|| (title.chars().count() as f32) * if is_hero { 26.0 } else { 8.0 });
        let text_left = match align {
            TextAlign::Center => ((rect.left + rect.right) * 0.5 - text_w * 0.5).max(rect.left),
            TextAlign::Trailing => (rect.right - text_w).max(rect.left),
            TextAlign::Leading => rect.left,
        };
        let cy = (rect.top + rect.bottom) * 0.5;
        let t = if model.reduced_motion {
            0.0
        } else {
            model.seasonal_anim_phase
        };

        // Subtle seasonal shimmer underline beneath the brand wordmark
        let (c1, c2) = acc_theme.accent_shimmer_colors();
        let shim_u = 0.5 + 0.5 * (t * 2.1).sin();
        let shim_rgb = theme::mix_rgb(c1, c2, shim_u);
        if let Some(br) = self.overlay_brush(shim_rgb, if is_hero { 0.45 } else { 0.58 }) {
            let line_y = if is_hero { cy + 28.0 } else { cy + 10.5 };
            let line_r = (text_left + text_w).min(rect.right - 2.0);
            if line_r > text_left + 12.0 {
                unsafe {
                    target.DrawLine(
                        D2D_POINT_2F { x: text_left, y: line_y },
                        D2D_POINT_2F { x: line_r, y: line_y },
                        &br,
                        if is_hero { 2.4 } else { 1.6 },
                        self.round_stroke.as_ref(),
                    );
                }
            }
        }

        let mut cache = self.seasonal_cache.borrow_mut();
        let hat_bmp = cache
            .get_or_decode(target, acc_theme, SeasonalDecorSlot::Hat)
            .cloned();
        let charm_bmp = cache
            .get_or_decode(target, acc_theme, SeasonalDecorSlot::Charm)
            .cloned();
        drop(cache);

        // 1. 3D Hat perched over the capital "S" with hover wiggle & joyful click bounce
        if let Some(bmp) = hat_bmp {
            let hat_sz = if is_hero { 44.0f32 } else { 22.0f32 };
            let bounce_y = if model.reduced_motion {
                0.0
            } else {
                -(model.title_hat_bounce_t * std::f32::consts::PI).sin() * if is_hero { 10.0 } else { 6.0 }
            };
            let wiggle_deg = if model.reduced_motion {
                -11.0
            } else {
                -11.0
                    + (t * 2.0).sin() * 2.5
                    + model.title_hat_wiggle_t * (t * 14.0).sin() * 9.0
                    + model.title_hat_bounce_t * 18.0
            };
            let pivot_x = text_left + if is_hero { 12.0 } else { 5.5 };
            let pivot_y = if is_hero { cy - 22.0 } else { cy - 9.5 } + bounce_y;
            let rad = wiggle_deg.to_radians();
            let (s, c) = rad.sin_cos();
            let xf = Matrix3x2 {
                M11: c,
                M12: s,
                M21: -s,
                M22: c,
                M31: pivot_x - c * pivot_x + s * pivot_y,
                M32: pivot_y - s * pivot_x - c * pivot_y,
            };
            let _scope = TransformScope::new(target, xf);
            let dst = theme::rect(
                pivot_x - hat_sz * 0.52,
                pivot_y - hat_sz * 0.62,
                pivot_x + hat_sz * 0.48,
                pivot_y + hat_sz * 0.38,
            );
            unsafe {
                target.DrawBitmap(
                    &bmp,
                    Some(&dst),
                    1.0,
                    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                    None,
                );
            }
        }

        // 2. Trailing 3D mini charm floating gently after "Pro"
        if let Some(bmp) = charm_bmp {
            let charm_sz = if is_hero { 32.0f32 } else { 18.0f32 };
            let charm_x = text_left + text_w + if is_hero { 10.0 } else { 6.0 };
            if charm_x + charm_sz <= rect.right + 16.0 {
                let bob = if model.reduced_motion {
                    0.0
                } else {
                    (t * 2.4 + 1.1).sin() * if is_hero { 4.0 } else { 2.0 }
                };
                let dst = theme::rect(
                    charm_x,
                    cy - charm_sz * 0.5 + bob,
                    charm_x + charm_sz,
                    cy + charm_sz * 0.5 + bob,
                );
                unsafe {
                    target.DrawBitmap(
                        &bmp,
                        Some(&dst),
                        0.96,
                        D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                        None,
                    );
                }
            }
        }
    }

    fn measure_text_width_dip(&self, text: &str, font: FontRole) -> Option<f32> {
        let wf = self.write_factory.as_ref()?;
        let fmt = self.formats[font as usize][TextAlign::Leading as usize].as_ref()?;
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let layout = wf.CreateTextLayout(&wide, fmt, 1000.0, 120.0).ok()?;
            let mut metrics = windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut metrics).ok()?;
            Some(metrics.widthIncludingTrailingWhitespace)
        }
    }

    /// Pure geometry helper shared by `draw_quick_theme_popover` and `MainWindow` hit-testing.
    /// Dynamically adapts row count and popover height to `visible_holiday_count` (`0..=6`) so
    /// in-season surprise cards fit cleanly without text truncation or wasted blank rows.
    /// Returns `(effective_pop, mode_rects[3], holiday_auto_rect, holiday_rects, standard_rects[6], deco_toggle, bg_toggle, hat_rects)`.
    pub fn quick_theme_popover_rects(
        pop: D2D_RECT_F,
        visible_holiday_count: usize,
    ) -> (
        D2D_RECT_F,
        [D2D_RECT_F; 3],
        D2D_RECT_F,
        Vec<D2D_RECT_F>,
        [D2D_RECT_F; 6],
        D2D_RECT_F,
        D2D_RECT_F,
        Vec<D2D_RECT_F>,
    ) {
        let count = visible_holiday_count.min(6);
        let pad = 12.0f32;
        let inner_l = pop.left + pad;
        let inner_r = pop.right - pad;
        let inner_w = (inner_r - inner_l).max(180.0);
        let gap = 6.0f32;

        // Row 1: Light / Dark / System pills
        let mut mode_rects = [theme::EMPTY_RECT; 3];
        let mw = (inner_w - gap * 2.0) / 3.0;
        let y_mode = pop.top + 34.0;
        for i in 0..3 {
            let l = inner_l + (i as f32) * (mw + gap);
            mode_rects[i] = theme::rect(l, y_mode, l + mw, y_mode + 26.0);
        }

        // Row 2: Holiday surprise section — Auto chip + 0 / 1 / 2 dynamic rows
        let y_hol_hdr = y_mode + 34.0;
        let holiday_auto_rect =
            theme::rect(inner_r - 126.0, y_hol_hdr - 2.0, inner_r, y_hol_hdr + 20.0);
        let y_hol = y_hol_hdr + 24.0;
        let mut holiday_rects = Vec::with_capacity(count);
        let y_after_hol = if count == 0 {
            y_hol + 22.0 // room for surprise hint caption
        } else if count <= 3 {
            let cols = count as f32;
            let hw = (inner_w - gap * (cols - 1.0)) / cols;
            let hh = 34.0f32;
            for i in 0..count {
                let l = inner_l + (i as f32) * (hw + gap);
                holiday_rects.push(theme::rect(l, y_hol, l + hw, y_hol + hh));
            }
            y_hol + hh + 6.0
        } else {
            let hw = (inner_w - gap * 2.0) / 3.0;
            let hh = 32.0f32;
            for i in 0..count {
                let col = i % 3;
                let row = i / 3;
                let l = inner_l + (col as f32) * (hw + gap);
                let t = y_hol + (row as f32) * (hh + gap);
                holiday_rects.push(theme::rect(l, t, l + hw, t + hh));
            }
            y_hol + (hh + gap) * 2.0
        };

        // Row 3: 6 Popular Standard Theme Pills (2x3)
        let mut standard_rects = [theme::EMPTY_RECT; 6];
        let y_std = y_after_hol + 18.0;
        let sw = (inner_w - gap * 2.0) / 3.0;
        let sh = 24.0f32;
        for i in 0..6 {
            let col = i % 3;
            let row = i / 3;
            let l = inner_l + (col as f32) * (sw + gap);
            let t = y_std + (row as f32) * (sh + 5.0);
            standard_rects[i] = theme::rect(l, t, l + sw, t + sh);
        }

        // Row 4: Decorations toggle & Backdrop toggle
        let y_tog = y_std + (sh + 5.0) * 2.0 + 10.0;
        let tw = (inner_w - gap) * 0.5;
        let deco_toggle = theme::rect(inner_l, y_tog, inner_l + tw, y_tog + 26.0);
        let bg_toggle = theme::rect(inner_l + tw + gap, y_tog, inner_r, y_tog + 26.0);

        // Row 5: Title Hat Mix-and-Match Strip (Auto, None, + visible holiday hats)
        let hat_count = 2 + count;
        let mut hat_rects = Vec::with_capacity(hat_count);
        let y_hat = y_tog + 48.0;
        let hat_gap = 5.0f32;
        let hat_w = ((inner_w - hat_gap * (hat_count.saturating_sub(1) as f32))
            / (hat_count as f32))
            .min(44.0);
        for i in 0..hat_count {
            let l = inner_l + (i as f32) * (hat_w + hat_gap);
            hat_rects.push(theme::rect(l, y_hat, l + hat_w, y_hat + 32.0));
        }

        let effective_pop = theme::rect(pop.left, pop.top, pop.right, y_hat + 44.0);
        (
            effective_pop,
            mode_rects,
            holiday_auto_rect,
            holiday_rects,
            standard_rects,
            deco_toggle,
            bg_toggle,
            hat_rects,
        )
    }

    fn draw_quick_theme_popover(&self, layout: &Layout, model: &UiModel) {
        use crate::ui::i18n::t;
        use crate::ui::seasonal_decor::SeasonalDecorSlot;
        use windows::Win32::Graphics::Direct2D::D2D1_BITMAP_INTERPOLATION_MODE_LINEAR;

        let base_pop = layout.theme_popover_rect;
        if theme::is_empty(base_pop) {
            return;
        }
        let visible_holidays = &model.visible_seasonal_themes;
        let (
            pop,
            mode_rects,
            holiday_auto_rect,
            holiday_rects,
            standard_rects,
            deco_toggle,
            bg_toggle,
            hat_rects,
        ) = Self::quick_theme_popover_rects(base_pop, visible_holidays.len());
        let is_hov = |rc: D2D_RECT_F| {
            model.cursor_inside && theme::contains(rc, model.cursor_x, model.cursor_y)
        };

        // Subtle backdrop scrim over the underlying page so modal focus & z-order are unmistakable
        if let (Some(target), Some(scrim)) = (self.target.as_ref(), self.overlay_brush(0x000000, 0.16)) {
            unsafe { target.FillRectangle(&layout.client, &scrim) };
        }
        // Subtle drop shadow + raised Fluent surface
        if let (Some(target), Some(sh)) = (self.target.as_ref(), self.overlay_brush(0x000000, 0.28)) {
            let srect = theme::rect(pop.left + 2.0, pop.top + 4.0, pop.right + 2.0, pop.bottom + 6.0);
            let rr = windows::Win32::Graphics::Direct2D::D2D1_ROUNDED_RECT {
                rect: srect,
                radiusX: theme::RADIUS_LG,
                radiusY: theme::RADIUS_LG,
            };
            unsafe { target.FillRoundedRectangle(&rr, &sh) };
        }
        self.fill_round_rect(pop, theme::RADIUS_LG, ColorToken::SurfaceRaised);
        self.stroke_round_rect(pop, theme::RADIUS_LG, ColorToken::BorderControl, 1.0);

        self.draw_string(
            t("theme.popover_title"),
            FontRole::BodyStrong,
            TextAlign::Leading,
            theme::rect(pop.left + 12.0, pop.top + 8.0, pop.right - 12.0, pop.top + 28.0),
            ColorToken::TextPrimary,
            true,
            false,
        );

        // Row 1: Light / Dark / System
        let mode_labels = [
            (t("settings.theme.light"), model.theme == ThemeMode::Light),
            (t("settings.theme.dark"), model.theme == ThemeMode::Dark),
            (t("settings.theme.system"), model.theme == ThemeMode::System),
        ];
        for (i, (lbl, active)) in mode_labels.iter().enumerate() {
            let rc = mode_rects[i];
            let hov = is_hov(rc);
            self.fill_round_rect(
                rc,
                theme::RADIUS_SM,
                if *active {
                    ColorToken::Accent
                } else if hov {
                    ColorToken::SurfaceHover
                } else {
                    ColorToken::SurfaceSunken
                },
            );
            self.draw_string(
                lbl,
                FontRole::CaptionStrong,
                TextAlign::Center,
                rc,
                if *active { ColorToken::TextOnAccent } else { ColorToken::TextPrimary },
                true,
                false,
            );
        }

        // Row 2: Holiday Surprise Themes + Auto Seasonal chip
        let y_hol_hdr = holiday_auto_rect.top;
        self.draw_string(
            t("theme.holiday_section"),
            FontRole::Micro,
            TextAlign::Leading,
            theme::rect(pop.left + 12.0, y_hol_hdr, holiday_auto_rect.left - 6.0, y_hol_hdr + 20.0),
            ColorToken::TextSecondary,
            true,
            false,
        );
        let auto_hov = is_hov(holiday_auto_rect);
        self.fill_round_rect(
            holiday_auto_rect,
            10.0,
            if auto_hov { ColorToken::SurfaceHover } else { ColorToken::SurfaceSunken },
        );
        self.stroke_round_rect(
            holiday_auto_rect,
            10.0,
            if auto_hov { ColorToken::Accent } else { ColorToken::BorderSubtle },
            1.0,
        );
        self.draw_string(
            t("settings.style.theme_auto_seasonal"),
            FontRole::Micro,
            TextAlign::Center,
            holiday_auto_rect,
            ColorToken::TextPrimary,
            true,
            false,
        );

        let month = theme::current_local_month();
        let dark = self.active_palette == 1;
        if visible_holidays.is_empty() {
            self.draw_string(
                t("theme.surprise_hint"),
                FontRole::Micro,
                TextAlign::Leading,
                theme::rect(pop.left + 12.0, y_hol_hdr + 24.0, pop.right - 12.0, y_hol_hdr + 44.0),
                ColorToken::TextTertiary,
                true,
                false,
            );
        } else {
            for (idx, st) in visible_holidays.iter().enumerate() {
                let Some(&rc) = holiday_rects.get(idx) else {
                    break;
                };
                let active = model.seasonal_theme == Some(*st);
                let hov = is_hov(rc);
                let colors = theme::preset_theme_colors(st.id(), dark);
                self.fill_round_rect(
                    rc,
                    theme::RADIUS_SM,
                    if active {
                        ColorToken::AccentSubtle
                    } else if hov {
                        ColorToken::SurfaceHover
                    } else {
                        ColorToken::SurfaceSunken
                    },
                );
                self.stroke_round_rect(
                    rc,
                    theme::RADIUS_SM,
                    if active || hov { ColorToken::Accent } else { ColorToken::BorderSubtle },
                    if active { 1.5 } else { 1.0 },
                );
                if let Some(target) = self.target.as_ref() {
                    let mut cache = self.seasonal_cache.borrow_mut();
                    if let Some(bmp) = cache.get_or_decode(target, *st, SeasonalDecorSlot::Hat) {
                        let dst = theme::rect(rc.left + 6.0, rc.top + 6.0, rc.left + 26.0, rc.top + 26.0);
                        unsafe {
                            target.DrawBitmap(
                                bmp,
                                Some(&dst),
                                1.0,
                                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                                None,
                            );
                        }
                    } else if let Some(br) = self.overlay_brush(colors.accent, 1.0) {
                        let ell = D2D1_ELLIPSE {
                            point: D2D_POINT_2F { x: rc.left + 14.0, y: (rc.top + rc.bottom) * 0.5 },
                            radiusX: 5.5,
                            radiusY: 5.5,
                        };
                        unsafe { target.FillEllipse(&ell, &br) };
                    }
                    if st.is_in_season(month) {
                        if let Some(dot) = self.overlay_brush(colors.accent, 0.95) {
                            let ell = D2D1_ELLIPSE {
                                point: D2D_POINT_2F { x: rc.right - 7.0, y: rc.top + 7.0 },
                                radiusX: 3.0,
                                radiusY: 3.0,
                            };
                            unsafe { target.FillEllipse(&ell, &dot) };
                        }
                    }
                }
                self.draw_string(
                    t(st.i18n_key()),
                    FontRole::Micro,
                    TextAlign::Leading,
                    theme::rect(rc.left + 30.0, rc.top + 2.0, rc.right - 10.0, rc.bottom - 2.0),
                    if active { ColorToken::Accent } else { ColorToken::TextPrimary },
                    true,
                    false,
                );
            }
        }

        // Row 3: 6 Popular Standard Themes
        let std_presets = [
            ("Fluent", "default", 0x0F6CBDu32),
            ("Nord", "nord", 0x88C0D0u32),
            ("Dracula", "dracula", 0xBD93F9u32),
            ("Catppuccin", "catppuccin", 0x89B4FAu32),
            ("Tokyo Night", "tokyo_night", 0x7AA2F7u32),
            ("Ocean", "ocean", 0x38BDF8u32),
        ];
        self.draw_string(
            t("theme.standard_section"),
            FontRole::Micro,
            TextAlign::Leading,
            theme::rect(pop.left + 12.0, standard_rects[0].top - 16.0, pop.right - 12.0, standard_rects[0].top),
            ColorToken::TextSecondary,
            true,
            false,
        );
        for (i, (name, _id, swatch)) in std_presets.iter().enumerate() {
            let rc = standard_rects[i];
            let hov = is_hov(rc);
            self.fill_round_rect(
                rc,
                theme::RADIUS_SM,
                if hov { ColorToken::SurfaceHover } else { ColorToken::SurfaceSunken },
            );
            self.stroke_round_rect(
                rc,
                theme::RADIUS_SM,
                if hov { ColorToken::Accent } else { ColorToken::BorderSubtle },
                1.0,
            );
            if let (Some(target), Some(br)) = (self.target.as_ref(), self.overlay_brush(*swatch, 1.0)) {
                let ell = D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: rc.left + 10.0, y: (rc.top + rc.bottom) * 0.5 },
                    radiusX: 4.0,
                    radiusY: 4.0,
                };
                unsafe { target.FillEllipse(&ell, &br) };
            }
            self.draw_string(
                name,
                FontRole::Micro,
                TextAlign::Leading,
                theme::rect(rc.left + 18.0, rc.top, rc.right - 4.0, rc.bottom),
                ColorToken::TextPrimary,
                true,
                false,
            );
        }

        // Row 4: Decorations & Backdrop Quick Toggles
        for (rc, lbl, on) in [
            (deco_toggle, t("theme.decorations_toggle"), model.seasonal_decorations_enabled),
            (bg_toggle, t("theme.backdrop_toggle"), model.seasonal_backdrop_enabled),
        ] {
            let hov = is_hov(rc);
            self.fill_round_rect(
                rc,
                theme::RADIUS_SM,
                if on {
                    ColorToken::AccentSubtle
                } else if hov {
                    ColorToken::SurfaceHover
                } else {
                    ColorToken::SurfaceSunken
                },
            );
            self.stroke_round_rect(
                rc,
                theme::RADIUS_SM,
                if on || hov { ColorToken::Accent } else { ColorToken::BorderSubtle },
                1.0,
            );
            let txt = format!("{} {}", if on { "✓" } else { "○" }, lbl);
            self.draw_string(
                &txt,
                FontRole::Micro,
                TextAlign::Center,
                theme::inset(rc, 2.0),
                if on { ColorToken::Accent } else { ColorToken::TextSecondary },
                true,
                false,
            );
        }

        // Row 5: Title Hat Mix-and-Match Strip (Auto, None, + visible holiday hats)
        self.draw_string(
            t("theme.title_hat_label"),
            FontRole::Micro,
            TextAlign::Leading,
            theme::rect(pop.left + 12.0, hat_rects[0].top - 16.0, pop.right - 12.0, hat_rects[0].top),
            ColorToken::TextSecondary,
            true,
            false,
        );
        for (i, &rc) in hat_rects.iter().enumerate() {
            let active = match i {
                0 => false,
                1 => model.title_accessory_theme.is_none(),
                idx => model.title_accessory_theme == visible_holidays.get(idx - 2).copied(),
            };
            let hov = is_hov(rc);
            self.fill_round_rect(
                rc,
                theme::RADIUS_SM,
                if active {
                    ColorToken::AccentSubtle
                } else if hov {
                    ColorToken::SurfaceHover
                } else {
                    ColorToken::SurfaceSunken
                },
            );
            self.stroke_round_rect(
                rc,
                theme::RADIUS_SM,
                if active || hov { ColorToken::Accent } else { ColorToken::BorderSubtle },
                if active { 1.4 } else { 1.0 },
            );
            if i == 0 {
                self.draw_string("A", FontRole::CaptionStrong, TextAlign::Center, rc, ColorToken::TextPrimary, false, false);
            } else if i == 1 {
                self.draw_string("∅", FontRole::CaptionStrong, TextAlign::Center, rc, ColorToken::TextSecondary, false, false);
            } else if let (Some(target), Some(st)) = (
                self.target.as_ref(),
                visible_holidays.get(i - 2),
            ) {
                let mut cache = self.seasonal_cache.borrow_mut();
                if let Some(bmp) = cache.get_or_decode(target, *st, SeasonalDecorSlot::Hat) {
                    let dst = theme::inset(rc, 4.0);
                    unsafe {
                        target.DrawBitmap(
                            bmp,
                            Some(&dst),
                            1.0,
                            D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                            None,
                        );
                    }
                }
            }
        }
    }

    fn draw_recovery_banner(&self, layout: &Layout, model: &UiModel) {
        use crate::ui::i18n::t;
        let rc = layout.recovery_banner_rect;
        if theme::is_empty(rc) {
            return;
        }
        self.fill_round_rect(rc, theme::RADIUS_MD, ColorToken::SurfaceRaised);
        self.stroke_round_rect(rc, theme::RADIUS_MD, ColorToken::Warning, 1.5);
        let msg = if model.recovery_banner.summary.is_empty() {
            t("diag.safe_mode_banner").to_string()
        } else {
            format!("{} ({})", t("diag.safe_mode_banner"), model.recovery_banner.summary)
        };
        self.draw_string(
            &msg,
            FontRole::CaptionStrong,
            TextAlign::Leading,
            theme::rect(
                rc.left + 14.0,
                rc.top,
                (layout.recovery_btn_safe.left - 10.0).max(rc.left + 40.0),
                rc.bottom,
            ),
            ColorToken::TextPrimary,
            true,
            true,
        );
        self.draw_button(
            layout.recovery_btn_safe,
            t("diag.safe_mode_btn"),
            ButtonKind::Secondary,
            self.state_for(UiHit::RecoveryBannerSafeMode, true, model),
            false,
            true,
            false,
        );
        self.draw_button(
            layout.recovery_btn_diag,
            t("diag.open_troubleshooter"),
            ButtonKind::Primary,
            self.state_for(UiHit::RecoveryBannerTroubleshooter, true, model),
            false,
            true,
            false,
        );
        self.draw_button(
            layout.recovery_btn_dismiss,
            "×",
            ButtonKind::Secondary,
            self.state_for(UiHit::RecoveryBannerDismiss, true, model),
            false,
            true,
            false,
        );
    }

    fn draw_p2p_fallback_hint_card(&self, layout: &Layout, model: &UiModel) {
        use crate::ui::i18n::t;
        let hint = &model.p2p_hint;
        if !hint.visible || theme::is_empty(layout.p2p_hint_card) {
            return;
        }
        let visible_actions = if hint.expanded {
            hint.actions.len().min(4)
        } else {
            hint.actions.len().min(1)
        };
        let card_h = 98.0 + (visible_actions as f32) * 32.0;
        let card = theme::rect(
            layout.p2p_hint_card.left,
            layout.p2p_hint_card.bottom - card_h,
            layout.p2p_hint_card.right,
            layout.p2p_hint_card.bottom,
        );
        self.fill_round_rect(card, theme::RADIUS_LG, ColorToken::SurfaceRaised);
        self.stroke_round_rect(card, theme::RADIUS_LG, ColorToken::Accent, 1.2);
        let close_rc = theme::rect(card.right - 30.0, card.top + 8.0, card.right - 8.0, card.top + 30.0);
        self.draw_string(
            t("p2p.hint.title"),
            FontRole::BodyStrong,
            TextAlign::Leading,
            theme::rect(card.left + 12.0, card.top + 8.0, close_rc.left - 6.0, card.top + 30.0),
            ColorToken::TextPrimary,
            true,
            true,
        );
        self.draw_button(
            close_rc,
            "×",
            ButtonKind::Secondary,
            self.state_for(UiHit::P2pHintClose, true, model),
            false,
            true,
            false,
        );
        if !hint.detail.is_empty() {
            self.draw_string(
                &hint.detail,
                FontRole::Caption,
                TextAlign::Leading,
                theme::rect(card.left + 12.0, card.top + 30.0, card.right - 12.0, card.top + 50.0),
                ColorToken::TextSecondary,
                true,
                true,
            );
        }
        for (i, (label, _)) in hint.actions.iter().take(visible_actions).enumerate() {
            let ay = card.top + 56.0 + (i as f32) * 32.0;
            let rc = theme::rect(card.left + 12.0, ay, card.right - 12.0, ay + 28.0);
            self.draw_button(
                rc,
                label,
                if i == 0 { ButtonKind::Primary } else { ButtonKind::Secondary },
                self.state_for(UiHit::P2pHintAction(i), true, model),
                false,
                true,
                false,
            );
        }
        if hint.actions.len() > 1 {
            let exp_rc = theme::rect(card.left + 12.0, card.bottom - 30.0, card.left + 132.0, card.bottom - 8.0);
            self.draw_button(
                exp_rc,
                if hint.expanded { t("p2p.hint.collapse") } else { t("p2p.hint.expand") },
                ButtonKind::Secondary,
                self.state_for(UiHit::P2pHintExpand, true, model),
                false,
                true,
                false,
            );
        }
        let dis_rc = theme::rect(card.left + 140.0, card.bottom - 30.0, card.right - 12.0, card.bottom - 8.0);
        self.draw_checkbox(
            dis_rc,
            t("p2p.hint.dismiss_session"),
            hint.dismiss_session,
            true,
            false,
            self.state_for(UiHit::P2pHintDismissSession, true, model),
        );
    }

    fn draw_fluent_snackbar(&self, layout: &Layout, model: &UiModel) {
        let sb = &model.snackbar;
        if !sb.visible || theme::is_empty(layout.snackbar_rect) {
            return;
        }
        let rc = layout.snackbar_rect;
        self.fill_round_rect(rc, theme::RADIUS_MD, ColorToken::SurfaceRaised);
        self.stroke_round_rect(
            rc,
            theme::RADIUS_MD,
            if sb.is_error { ColorToken::Danger } else { ColorToken::Accent },
            1.2,
        );
        let has_action = !sb.action_label.is_empty();
        let text_r = if has_action {
            layout.snackbar_action_btn.left - 8.0
        } else {
            layout.snackbar_close_btn.left - 8.0
        };
        self.draw_string(
            &sb.message,
            FontRole::CaptionStrong,
            TextAlign::Leading,
            theme::rect(rc.left + 14.0, rc.top + 4.0, text_r.max(rc.left + 40.0), rc.bottom - 6.0),
            ColorToken::TextPrimary,
            true,
            true,
        );
        if has_action {
            self.draw_button(
                layout.snackbar_action_btn,
                &sb.action_label,
                ButtonKind::Primary,
                self.state_for(UiHit::SnackbarAction, true, model),
                false,
                true,
                false,
            );
        }
        self.draw_button(
            layout.snackbar_close_btn,
            "×",
            ButtonKind::Secondary,
            self.state_for(UiHit::SnackbarDismiss, true, model),
            false,
            true,
            false,
        );
        // Thin countdown bar along the bottom edge
        let p = sb.progress01.clamp(0.0, 1.0);
        if p > 0.01 {
            let bar_w = (rc.right - rc.left - 12.0) * p;
            self.fill_round_rect(
                theme::rect(rc.left + 6.0, rc.bottom - 3.5, rc.left + 6.0 + bar_w, rc.bottom - 1.0),
                1.2,
                if sb.is_error { ColorToken::Danger } else { ColorToken::Accent },
            );
        }
    }

    fn draw_fluent_footer(&self, layout: &Layout, model: &UiModel) {
        if theme::is_empty(layout.footer_status) {
            return;
        }
        if let Some(target) = self.target.as_ref() {
            let bar_left = if theme::is_empty(layout.sidebar) {
                layout.client.left
            } else {
                layout.sidebar.right
            };
            let bar_rect = theme::rect(
                bar_left,
                (layout.footer_status.top - 4.0).max(layout.title_bar.bottom),
                layout.client.right,
                layout.client.bottom,
            );
            if self.liquid_glass.draw_panel(target, bar_rect, self.dpi) {
                self.fill_rect(
                    theme::rect(bar_rect.left, bar_rect.top, bar_rect.right, bar_rect.top + 1.0),
                    ColorToken::BorderSubtle,
                );
            }
        }
        // Left side: live mini progress + pause during active transfers, selection summary when
        // items are selected, or default background info + counts.
        if model.running {
            let mut text_l = layout.footer_left.left;
            if !theme::is_empty(layout.footer_mini_bar) {
                let bar_fill = if model.paused {
                    ColorToken::Warning
                } else {
                    ColorToken::Accent
                };
                self.draw_progress_bar(layout.footer_mini_bar, model.progress01, bar_fill);
                text_l = layout.footer_mini_bar.right + 8.0;
            }
            let text_r = if !theme::is_empty(layout.footer_mini_pause) {
                layout.footer_mini_pause.left - 8.0
            } else {
                layout.footer_speed_pill.left - 10.0
            };
            let info = if model.active_eta_text.is_empty() {
                format!("{}% · {}", model.active_percent, model.active_speed_text)
            } else {
                format!(
                    "{}% · {} · {}",
                    model.active_percent, model.active_speed_text, model.active_eta_text
                )
            };
            if text_r > text_l + 24.0 {
                self.draw_string(
                    &info,
                    FontRole::Caption,
                    TextAlign::Leading,
                    theme::rect(text_l, layout.footer_status.top, text_r, layout.footer_status.bottom),
                    ColorToken::TextPrimary,
                    true,
                    true,
                );
            }
            if !theme::is_empty(layout.footer_mini_pause) {
                let btn = layout.footer_mini_pause;
                let hovered = model.hovered == UiHit::FooterMiniPause;
                self.fill_round_rect(
                    btn,
                    theme::RADIUS_SM,
                    if hovered { ColorToken::SurfaceHover } else { ColorToken::Surface },
                );
                self.stroke_round_rect(btn, theme::RADIUS_SM, ColorToken::BorderSubtle, 1.0);
                let lbl = if model.paused {
                    crate::ui::i18n::tf("footer.resume")
                } else {
                    crate::ui::i18n::tf("footer.pause")
                };
                self.draw_string(
                    lbl,
                    FontRole::Micro,
                    TextAlign::Center,
                    btn,
                    ColorToken::TextPrimary,
                    false,
                    true,
                );
            }
        } else if !model.footer_selection_text.is_empty() {
            self.draw_string(
                &model.footer_selection_text,
                FontRole::CaptionStrong,
                TextAlign::Leading,
                theme::rect(
                    layout.footer_left.left,
                    layout.footer_status.top,
                    (layout.footer_speed_pill.left - 10.0).max(layout.footer_left.left + 40.0),
                    layout.footer_status.bottom,
                ),
                ColorToken::TextPrimary,
                true,
                true,
            );
        } else {
            self.draw_string(
                crate::ui::i18n::tf("fluent.footer.background"),
                FontRole::Caption,
                TextAlign::Leading,
                layout.footer_left,
                ColorToken::TextSecondary,
                true,
                false,
            );
            // "{} active · {} queued" only fits when the content column is wide enough; on a narrow
            // window the truncated "0 個…" reads worse than omitting the counts entirely.
            if theme::width(layout.content_area) >= K_FOOTER_COUNTS_MIN_CONTENT_DIP
                && theme::width(layout.footer_center) >= 80.0
            {
                let counts_text = if !model.running && model.active_status.is_failed() {
                    crate::ui::i18n::fill_template(
                        crate::ui::i18n::tf("fluent.footer.counts_failed"),
                        &[&model.active_failed_count.max(1).to_string()],
                    )
                } else {
                    crate::ui::i18n::fill_template(
                        crate::ui::i18n::tf("fluent.footer.counts"),
                        &[
                            &model.active_count.to_string(),
                            &model.queued_count.to_string(),
                        ],
                    )
                };
                self.draw_string(
                    &counts_text,
                    FontRole::Caption,
                    TextAlign::Center,
                    layout.footer_center,
                    if !model.running && model.active_status.is_failed() {
                        ColorToken::Danger
                    } else {
                        ColorToken::TextSecondary
                    },
                    true,
                    false,
                );
            }
        }

        // Right side: clickable speed limit pill
        let limit_text = if model.speed_limit_text.is_empty() {
            format!("{} ▾", crate::ui::i18n::tf("fluent.footer.no_limit"))
        } else {
            format!(
                "{} ▾",
                crate::ui::i18n::fill_template(
                    crate::ui::i18n::tf("fluent.footer.limit"),
                    &[&model.speed_limit_text],
                )
            )
        };
        if !theme::is_empty(layout.footer_speed_pill) {
            let pill = layout.footer_speed_pill;
            let limited = !model.speed_limit_text.is_empty();
            let hovered = model.hovered == UiHit::FooterSpeedLimit;
            if limited {
                self.fill_glass_accent_round_rect(pill, theme::RADIUS_MD, hovered);
            } else {
                let bg = if hovered {
                    ColorToken::SurfaceHover
                } else {
                    ColorToken::Surface
                };
                self.fill_round_rect(pill, theme::RADIUS_MD, bg);
            }
            self.stroke_round_rect(
                pill,
                theme::RADIUS_MD,
                if limited {
                    ColorToken::Accent
                } else {
                    ColorToken::BorderSubtle
                },
                1.0,
            );
            self.draw_string(
                &limit_text,
                FontRole::Body,
                TextAlign::Center,
                pill,
                if limited {
                    ColorToken::Accent
                } else {
                    ColorToken::TextSecondary
                },
                true,
                true,
            );
            if self.is_focused(UiHit::FooterSpeedLimit, model) {
                self.draw_focus_ring(pill, theme::RADIUS_MD);
            }
        } else {
            self.draw_string(
                &limit_text,
                FontRole::Caption,
                TextAlign::Trailing,
                layout.footer_right,
                ColorToken::TextSecondary,
                true,
                false,
            );
        }
    }

    fn draw_fluent_folder_icon(&self, rect: D2D_RECT_F) {
        if theme::is_empty(rect) {
            return;
        }
        let (Some(target), Some(brush)) = (self.target.as_ref(), self.brush(ColorToken::FolderFill)) else {
            return;
        };
        let x = rect.left;
        let y = rect.top;
        let w = (rect.right - rect.left).max(1.0);
        let h = (rect.bottom - rect.top).max(1.0);
        let pad_x = (w * 0.04).min(1.0);
        let tab_top = y + h * 0.08;
        let tab_bottom = y + h * 0.36;
        let tab_right = x + pad_x + (w - pad_x * 2.0) * 0.42;
        let body_top = y + h * 0.24;
        let body_bottom = rect.bottom - (h * 0.06).min(1.0);
        let radius = (h * 0.10).clamp(1.5, 2.5);
        // Tab, then body: softened amber folder strictly bounded within `rect`.
        // SAFETY: the target and brush are alive.
        unsafe {
            let _ = target.FillRoundedRectangle(
                &windows::Win32::Graphics::Direct2D::D2D1_ROUNDED_RECT {
                    rect: theme::rect(x + pad_x, tab_top, tab_right, tab_bottom),
                    radiusX: radius * 0.6,
                    radiusY: radius * 0.6,
                },
                brush,
            );
            let _ = target.FillRoundedRectangle(
                &windows::Win32::Graphics::Direct2D::D2D1_ROUNDED_RECT {
                    rect: theme::rect(x + pad_x, body_top, rect.right - pad_x, body_bottom),
                    radiusX: radius,
                    radiusY: radius,
                },
                brush,
            );
        }
    }

    fn draw_fluent_file_icon(&self, rect: D2D_RECT_F, name: &str) {
        if theme::is_empty(rect) {
            return;
        }
        let ext = name
            .rsplit_once('.')
            .map(|(_, e)| e.to_ascii_lowercase())
            .unwrap_or_default();
        enum FileKind {
            Image,
            Audio,
            Video,
            Archive,
            Disk,
            Doc,
            Generic,
        }
        let kind = match ext.as_str() {
            "jpg" | "jpeg" | "png" | "gif" | "bmp" | "webp" | "heic" | "heif" | "raw"
            | "cr2" | "nef" | "arw" | "tiff" | "tif" | "svg" | "avif" => FileKind::Image,
            "mp3" | "flac" | "wav" | "aac" | "ogg" | "m4a" | "opus" | "wma" => FileKind::Audio,
            "mkv" | "mp4" | "avi" | "mov" | "wmv" | "webm" | "m4v" | "flv" | "ts" | "m2ts" => FileKind::Video,
            "zip" | "7z" | "rar" | "tar" | "gz" | "bz2" | "xz" | "zst" | "tgz" => FileKind::Archive,
            "iso" | "img" | "vhd" | "vhdx" | "dmg" | "wim" | "bin" => FileKind::Disk,
            "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "txt" | "md" | "json"
            | "xml" | "csv" | "log" | "rs" | "toml" | "yaml" | "yml" | "ini" => FileKind::Doc,
            _ => FileKind::Generic,
        };
        let inner = theme::inset(rect, 1.5);
        let cx = (inner.left + inner.right) * 0.5;
        let cy = (inner.top + inner.bottom) * 0.5;
        let Some(target) = self.target.as_ref() else {
            return;
        };
        match kind {
            FileKind::Image => {
                self.stroke_round_rect(inner, 2.5, ColorToken::Accent, 1.3);
                if let Some(b) = self.brush(ColorToken::Accent) {
                    unsafe {
                        let _ = target.DrawLine(
                            D2D_POINT_2F { x: inner.left + 2.5, y: inner.bottom - 3.0 },
                            D2D_POINT_2F { x: cx - 1.5, y: cy },
                            b,
                            1.3,
                            self.round_stroke.as_ref(),
                        );
                        let _ = target.DrawLine(
                            D2D_POINT_2F { x: cx - 1.5, y: cy },
                            D2D_POINT_2F { x: cx + 1.5, y: inner.bottom - 4.0 },
                            b,
                            1.3,
                            self.round_stroke.as_ref(),
                        );
                        let _ = target.DrawLine(
                            D2D_POINT_2F { x: cx + 1.0, y: inner.bottom - 4.5 },
                            D2D_POINT_2F { x: inner.right - 2.5, y: inner.bottom - 3.0 },
                            b,
                            1.3,
                            self.round_stroke.as_ref(),
                        );
                    }
                }
            }
            FileKind::Audio => {
                self.stroke_round_rect(inner, 2.5, ColorToken::BadgeVideo, 1.3);
                if let Some(b) = self.brush(ColorToken::BadgeVideo) {
                    unsafe {
                        for (dx, half_h) in [(-3.0f32, 2.5f32), (0.0, 4.5), (3.0, 3.0)] {
                            let _ = target.DrawLine(
                                D2D_POINT_2F { x: cx + dx, y: cy - half_h },
                                D2D_POINT_2F { x: cx + dx, y: cy + half_h },
                                b,
                                1.4,
                                self.round_stroke.as_ref(),
                            );
                        }
                    }
                }
            }
            FileKind::Video => {
                self.stroke_round_rect(inner, 2.5, ColorToken::BadgeVideo, 1.3);
                if let Some(b) = self.brush(ColorToken::BadgeVideo) {
                    unsafe {
                        let _ = target.DrawLine(
                            D2D_POINT_2F { x: cx - 2.0, y: cy - 3.0 },
                            D2D_POINT_2F { x: cx + 3.0, y: cy },
                            b,
                            1.5,
                            self.round_stroke.as_ref(),
                        );
                        let _ = target.DrawLine(
                            D2D_POINT_2F { x: cx + 3.0, y: cy },
                            D2D_POINT_2F { x: cx - 2.0, y: cy + 3.0 },
                            b,
                            1.5,
                            self.round_stroke.as_ref(),
                        );
                        let _ = target.DrawLine(
                            D2D_POINT_2F { x: cx - 2.0, y: cy + 3.0 },
                            D2D_POINT_2F { x: cx - 2.0, y: cy - 3.0 },
                            b,
                            1.5,
                            self.round_stroke.as_ref(),
                        );
                    }
                }
            }
            FileKind::Archive => {
                // Crisp ZIP archive package with central alternating zipper teeth and slider tab.
                self.stroke_round_rect(inner, 2.5, ColorToken::BadgeArchive, 1.3);
                if let Some(b) = self.brush(ColorToken::BadgeArchive) {
                    let h = theme::height(inner);
                    let tooth_w = (theme::width(inner) * 0.14).clamp(1.6, 3.2);
                    let tooth_h = (h * 0.09).clamp(1.2, 2.2);
                    let step = (h * 0.16).clamp(2.2, 4.0);
                    let mut y = inner.top + 2.5;
                    let mut left_side = true;
                    // Draw alternating zipper teeth down the center column.
                    while y + tooth_h < inner.bottom - 5.5 {
                        let tx = if left_side { cx - tooth_w - 0.3 } else { cx + 0.3 };
                        let tooth = theme::rect(tx, y, tx + tooth_w, y + tooth_h);
                        unsafe {
                            target.FillRectangle(&tooth, b);
                        }
                        left_side = !left_side;
                        y += step;
                    }
                    // Draw the zipper pull tab near the bottom of the track.
                    let tab_w = (tooth_w * 1.9).clamp(3.2, 6.0);
                    let tab_h = (h * 0.18).clamp(2.8, 5.0);
                    let tab = theme::rect(
                        cx - tab_w * 0.5,
                        (inner.bottom - tab_h - 2.0).max(inner.top + 4.0),
                        cx + tab_w * 0.5,
                        inner.bottom - 2.0,
                    );
                    self.stroke_round_rect(tab, 1.2, ColorToken::BadgeArchive, 1.2);
                }
            }
            FileKind::Disk => {
                if let Some(b) = self.brush(ColorToken::BadgeDisk) {
                    let r = (theme::width(inner).min(theme::height(inner)) * 0.45).max(3.0);
                    unsafe {
                        let _ = target.DrawEllipse(
                            &windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
                                point: D2D_POINT_2F { x: cx, y: cy },
                                radiusX: r,
                                radiusY: r,
                            },
                            b,
                            1.4,
                            None::<&ID2D1StrokeStyle>,
                        );
                        let _ = target.DrawEllipse(
                            &windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
                                point: D2D_POINT_2F { x: cx, y: cy },
                                radiusX: 1.8,
                                radiusY: 1.8,
                            },
                            b,
                            1.2,
                            None::<&ID2D1StrokeStyle>,
                        );
                    }
                }
            }
            FileKind::Doc => {
                self.stroke_round_rect(inner, 2.0, ColorToken::BadgeDoc, 1.3);
                if let Some(b) = self.brush(ColorToken::BadgeDoc) {
                    unsafe {
                        for dy in [-2.5f32, 0.5, 3.5] {
                            let _ = target.DrawLine(
                                D2D_POINT_2F { x: inner.left + 3.0, y: cy + dy },
                                D2D_POINT_2F { x: inner.right - 3.0, y: cy + dy },
                                b,
                                1.1,
                                None::<&ID2D1StrokeStyle>,
                            );
                        }
                    }
                }
            }
            FileKind::Generic => {
                self.stroke_round_rect(inner, 2.0, ColorToken::TextSecondary, 1.2);
                if let Some(b) = self.brush(ColorToken::TextSecondary) {
                    unsafe {
                        let _ = target.DrawLine(
                            D2D_POINT_2F { x: inner.right - 5.0, y: inner.top },
                            D2D_POINT_2F { x: inner.right, y: inner.top + 5.0 },
                            b,
                            1.1,
                            None::<&ID2D1StrokeStyle>,
                        );
                    }
                }
            }
        }
    }

    fn draw_fluent_nav_icon(&self, rect: D2D_RECT_F, index: usize, token: ColorToken) {
        let (Some(target), Some(brush)) = (self.target.as_ref(), self.brush(token)) else {
            return;
        };
        let cx = (rect.left + rect.right) * 0.5;
        let cy = (rect.top + rect.bottom) * 0.5;
        let style = self.round_stroke.as_ref();
        // SAFETY: target and brush are alive.
        unsafe {
            match index {
                0 => {
                    // Transfers: bidirectional arrows
                    let _ = target.DrawLine(
                        D2D_POINT_2F { x: rect.left + 1.0, y: cy - 3.0 },
                        D2D_POINT_2F { x: rect.right - 1.5, y: cy - 3.0 },
                        brush,
                        1.4,
                        style,
                    );
                    let _ = target.DrawLine(
                        D2D_POINT_2F { x: rect.right - 4.0, y: cy - 5.5 },
                        D2D_POINT_2F { x: rect.right - 1.5, y: cy - 3.0 },
                        brush,
                        1.4,
                        style,
                    );
                    let _ = target.DrawLine(
                        D2D_POINT_2F { x: rect.right - 1.0, y: cy + 3.0 },
                        D2D_POINT_2F { x: rect.left + 1.5, y: cy + 3.0 },
                        brush,
                        1.4,
                        style,
                    );
                    let _ = target.DrawLine(
                        D2D_POINT_2F { x: rect.left + 4.0, y: cy + 5.5 },
                        D2D_POINT_2F { x: rect.left + 1.5, y: cy + 3.0 },
                        brush,
                        1.4,
                        style,
                    );
                }
                1 => {
                    // History: clock circle + hands
                    let _ = target.DrawEllipse(
                        &windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
                            point: D2D_POINT_2F { x: cx, y: cy },
                            radiusX: 5.5,
                            radiusY: 5.5,
                        },
                        brush,
                        1.4,
                        None::<&ID2D1StrokeStyle>,
                    );
                    let _ = target.DrawLine(
                        D2D_POINT_2F { x: cx, y: cy - 3.0 },
                        D2D_POINT_2F { x: cx, y: cy },
                        brush,
                        1.4,
                        style,
                    );
                    let _ = target.DrawLine(
                        D2D_POINT_2F { x: cx, y: cy },
                        D2D_POINT_2F { x: cx + 2.8, y: cy + 1.5 },
                        brush,
                        1.4,
                        style,
                    );
                }
                3 => {
                    // Remote Sites: server globe / cloud nodes
                    let _ = target.DrawEllipse(
                        &windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
                            point: D2D_POINT_2F { x: cx, y: cy },
                            radiusX: 5.5,
                            radiusY: 5.5,
                        },
                        brush,
                        1.3,
                        None::<&ID2D1StrokeStyle>,
                    );
                    let _ = target.DrawLine(
                        D2D_POINT_2F { x: cx - 5.2, y: cy },
                        D2D_POINT_2F { x: cx + 5.2, y: cy },
                        brush,
                        1.2,
                        style,
                    );
                    let _ = target.DrawLine(
                        D2D_POINT_2F { x: cx, y: cy - 5.2 },
                        D2D_POINT_2F { x: cx, y: cy + 5.2 },
                        brush,
                        1.2,
                        style,
                    );
                }
                4 => {
                    // LAN Transfer: P2P linked nodes
                    let _ = target.DrawEllipse(
                        &windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
                            point: D2D_POINT_2F { x: cx - 4.0, y: cy + 2.5 },
                            radiusX: 2.3,
                            radiusY: 2.3,
                        },
                        brush,
                        1.4,
                        None::<&ID2D1StrokeStyle>,
                    );
                    let _ = target.DrawEllipse(
                        &windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
                            point: D2D_POINT_2F { x: cx + 4.0, y: cy - 2.5 },
                            radiusX: 2.3,
                            radiusY: 2.3,
                        },
                        brush,
                        1.4,
                        None::<&ID2D1StrokeStyle>,
                    );
                    let _ = target.DrawLine(
                        D2D_POINT_2F { x: cx - 2.0, y: cy + 1.2 },
                        D2D_POINT_2F { x: cx + 2.0, y: cy - 1.2 },
                        brush,
                        1.4,
                        style,
                    );
                }
                5 => {
                    // Home: roof triangle + body
                    let _ = target.DrawLine(
                        D2D_POINT_2F { x: cx - 6.0, y: cy - 1.0 },
                        D2D_POINT_2F { x: cx, y: cy - 6.5 },
                        brush,
                        1.5,
                        style,
                    );
                    let _ = target.DrawLine(
                        D2D_POINT_2F { x: cx, y: cy - 6.5 },
                        D2D_POINT_2F { x: cx + 6.0, y: cy - 1.0 },
                        brush,
                        1.5,
                        style,
                    );
                    let _ = target.DrawLine(
                        D2D_POINT_2F { x: cx - 4.5, y: cy - 0.5 },
                        D2D_POINT_2F { x: cx - 4.5, y: cy + 6.0 },
                        brush,
                        1.5,
                        style,
                    );
                    let _ = target.DrawLine(
                        D2D_POINT_2F { x: cx + 4.5, y: cy - 0.5 },
                        D2D_POINT_2F { x: cx + 4.5, y: cy + 6.0 },
                        brush,
                        1.5,
                        style,
                    );
                    let _ = target.DrawLine(
                        D2D_POINT_2F { x: cx - 4.5, y: cy + 6.0 },
                        D2D_POINT_2F { x: cx + 4.5, y: cy + 6.0 },
                        brush,
                        1.5,
                        style,
                    );
                }
                6 => {
                    // Jobs: briefcase body + handle
                    let body = windows::Win32::Graphics::Direct2D::D2D1_ROUNDED_RECT {
                        rect: theme::rect(cx - 6.0, cy - 2.0, cx + 6.0, cy + 6.0),
                        radiusX: 1.5,
                        radiusY: 1.5,
                    };
                    let _ = target.DrawRoundedRectangle(&body, brush, 1.4, style);
                    let _ = target.DrawLine(
                        D2D_POINT_2F { x: cx - 2.5, y: cy - 2.0 },
                        D2D_POINT_2F { x: cx - 2.5, y: cy - 5.0 },
                        brush,
                        1.4,
                        style,
                    );
                    let _ = target.DrawLine(
                        D2D_POINT_2F { x: cx - 2.5, y: cy - 5.0 },
                        D2D_POINT_2F { x: cx + 2.5, y: cy - 5.0 },
                        brush,
                        1.4,
                        style,
                    );
                    let _ = target.DrawLine(
                        D2D_POINT_2F { x: cx + 2.5, y: cy - 5.0 },
                        D2D_POINT_2F { x: cx + 2.5, y: cy - 2.0 },
                        brush,
                        1.4,
                        style,
                    );
                }
                _ => {
                    let _ = target.DrawEllipse(
                        &windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
                            point: D2D_POINT_2F { x: cx, y: cy },
                            radiusX: 3.6,
                            radiusY: 3.6,
                        },
                        brush,
                        1.5,
                        None::<&ID2D1StrokeStyle>,
                    );
                    for (dx, dy) in [(0.0f32, -5.8f32), (0.0, 5.8), (-5.8, 0.0), (5.8, 0.0), (-4.0, -4.0), (4.0, 4.0), (-4.0, 4.0), (4.0, -4.0)] {
                        let _ = target.DrawLine(
                            D2D_POINT_2F { x: cx + dx * 0.65, y: cy + dy * 0.65 },
                            D2D_POINT_2F { x: cx + dx, y: cy + dy },
                            brush,
                            1.5,
                            style,
                        );
                    }
                }
            }
        }
    }

    fn draw_fluent_drive_icon(&self, rect: D2D_RECT_F, token: ColorToken) {
        self.stroke_round_rect(theme::inset(rect, 1.0), 2.0, token, 1.3);
        if let (Some(target), Some(brush)) = (self.target.as_ref(), self.brush(token)) {
            let cy = rect.bottom - 3.5;
            // SAFETY: target and brush are alive.
            unsafe {
                let _ = target.DrawLine(
                    D2D_POINT_2F { x: rect.left + 3.0, y: cy },
                    D2D_POINT_2F { x: rect.right - 5.0, y: cy },
                    brush,
                    1.2,
                    None::<&ID2D1StrokeStyle>,
                );
                let _ = target.FillEllipse(
                    &windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
                        point: D2D_POINT_2F { x: rect.right - 3.5, y: cy },
                        radiusX: 1.0,
                        radiusY: 1.0,
                    },
                    brush,
                );
            }
        }
    }

    fn draw_fluent_mount_action_glyph(&self, rect: D2D_RECT_F, disconnect: bool, token: ColorToken) {
        let (Some(target), Some(brush)) = (self.target.as_ref(), self.brush(token)) else {
            return;
        };
        let cx = (rect.left + rect.right) * 0.5;
        let cy = (rect.top + rect.bottom) * 0.5;
        let style = self.round_stroke.as_ref();
        // SAFETY: target and brush are alive.
        unsafe {
            if disconnect {
                let _ = target.DrawLine(
                    D2D_POINT_2F { x: cx - 3.5, y: cy - 3.5 },
                    D2D_POINT_2F { x: cx + 3.5, y: cy + 3.5 },
                    brush,
                    1.5,
                    style,
                );
                let _ = target.DrawLine(
                    D2D_POINT_2F { x: cx + 3.5, y: cy - 3.5 },
                    D2D_POINT_2F { x: cx - 3.5, y: cy + 3.5 },
                    brush,
                    1.5,
                    style,
                );
            } else {
                let _ = target.DrawEllipse(
                    &windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
                        point: D2D_POINT_2F { x: cx, y: cy },
                        radiusX: 4.5,
                        radiusY: 4.5,
                    },
                    brush,
                    1.4,
                    None::<&ID2D1StrokeStyle>,
                );
                let _ = target.DrawLine(
                    D2D_POINT_2F { x: cx + 1.5, y: cy - 5.5 },
                    D2D_POINT_2F { x: cx + 4.5, y: cy - 2.5 },
                    brush,
                    1.4,
                    style,
                );
            }
        }
    }

    fn draw_fluent_mini_checkbox(
        &self,
        rect: D2D_RECT_F,
        checked: bool,
        indeterminate: bool,
        hovered: bool,
    ) {
        if theme::is_empty(rect) {
            return;
        }
        let cx = (rect.left + rect.right) * 0.5;
        let cy = (rect.top + rect.bottom) * 0.5;
        let box_rc = theme::rect(cx - 7.5, cy - 7.5, cx + 7.5, cy + 7.5);
        let fill = if checked || indeterminate {
            if hovered { ColorToken::AccentHover } else { ColorToken::Accent }
        } else if hovered {
            ColorToken::SurfaceHover
        } else {
            ColorToken::Surface
        };
        let border = if checked || indeterminate {
            fill
        } else if hovered {
            ColorToken::Accent
        } else {
            ColorToken::BorderControl
        };
        self.fill_round_rect(box_rc, 3.0, fill);
        self.stroke_round_rect(box_rc, 3.0, border, 1.0);
        if let (Some(target), Some(brush)) = (self.target.as_ref(), self.brush(ColorToken::TextOnAccent)) {
            let style = self.round_stroke.as_ref();
            // SAFETY: target and brush are alive.
            unsafe {
                if checked {
                    let _ = target.DrawLine(
                        D2D_POINT_2F { x: box_rc.left + 3.5, y: cy },
                        D2D_POINT_2F { x: box_rc.left + 6.5, y: cy + 3.0 },
                        brush,
                        1.7,
                        style,
                    );
                    let _ = target.DrawLine(
                        D2D_POINT_2F { x: box_rc.left + 6.5, y: cy + 3.0 },
                        D2D_POINT_2F { x: box_rc.right - 3.5, y: cy - 3.0 },
                        brush,
                        1.7,
                        style,
                    );
                } else if indeterminate {
                    let _ = target.DrawLine(
                        D2D_POINT_2F { x: box_rc.left + 3.5, y: cy },
                        D2D_POINT_2F { x: box_rc.right - 3.5, y: cy },
                        brush,
                        1.8,
                        style,
                    );
                }
            }
        }
    }

    fn draw_fluent_sort_arrow(&self, rect: D2D_RECT_F, asc: bool, token: ColorToken) {
        let (Some(target), Some(brush)) = (self.target.as_ref(), self.brush(token)) else {
            return;
        };
        let cx = (rect.left + rect.right) * 0.5;
        let cy = (rect.top + rect.bottom) * 0.5;
        let style = self.round_stroke.as_ref();
        // SAFETY: target and brush are alive.
        unsafe {
            if asc {
                let _ = target.DrawLine(
                    D2D_POINT_2F { x: cx - 3.5, y: cy + 1.5 },
                    D2D_POINT_2F { x: cx, y: cy - 2.0 },
                    brush,
                    1.5,
                    style,
                );
                let _ = target.DrawLine(
                    D2D_POINT_2F { x: cx, y: cy - 2.0 },
                    D2D_POINT_2F { x: cx + 3.5, y: cy + 1.5 },
                    brush,
                    1.5,
                    style,
                );
            } else {
                let _ = target.DrawLine(
                    D2D_POINT_2F { x: cx - 3.5, y: cy - 1.5 },
                    D2D_POINT_2F { x: cx, y: cy + 2.0 },
                    brush,
                    1.5,
                    style,
                );
                let _ = target.DrawLine(
                    D2D_POINT_2F { x: cx, y: cy + 2.0 },
                    D2D_POINT_2F { x: cx + 3.5, y: cy - 1.5 },
                    brush,
                    1.5,
                    style,
                );
            }
        }
    }

    fn draw_fluent_console_drawer(&self, layout: &Layout, model: &UiModel) {
        if !model.console_open || theme::is_empty(layout.console_drawer) {
            return;
        }
        let drawer = layout.console_drawer;
        let uses_mica = self
            .d2d_backend
            .as_ref()
            .map(|b| b.uses_composition_alpha)
            .unwrap_or(false);
        let bg_rgb = self.palette_colors[self.active_palette].colors
            [theme::token_index(ColorToken::SurfaceSunken)]
        .rgb;
        if let Some(target) = self.target.as_ref() {
            // Tier 2+ (!is_software_or_remote): apply cached `CLSID_D2D1GaussianBlur` via
            // `ID2D1DeviceContext::DrawImage` over a physical-pixel cached offscreen backdrop
            // layer (zero per-frame allocation). Falls back to translucent tinted fill on
            // Tier 1 / RDP / WARP.
            let drawer_w = theme::width(drawer);
            let drawer_h = theme::height(drawer);
            let mut drew_blur_effect = false;
            if !self.is_software_or_remote {
                if let Some(backend) = self.d2d_backend.as_ref() {
                    let has_blur = self.gpu_cache.borrow().blur_effect.is_some();
                    if has_blur && drawer_w > 2.0 && drawer_h > 2.0 {
                        let needs_rebuild = {
                            let cache = self.gpu_cache.borrow();
                            match cache.console_blur_layer.as_ref() {
                                Some(layer) => {
                                    (layer.dip_w - drawer_w).abs() > 0.5
                                        || (layer.dip_h - drawer_h).abs() > 0.5
                                        || layer.dpi != self.dpi
                                        || layer.palette_index != self.active_palette
                                }
                                None => true,
                            }
                        };
                        if needs_rebuild {
                            let accent_rgb = self.palette_colors[self.active_palette].colors
                                [theme::token_index(ColorToken::Accent)]
                            .rgb;
                            let built = crate::ui::d2d_backend::GpuResourceCache::build_physical_offscreen_layer(
                                target,
                                drawer_w,
                                drawer_h,
                                self.dpi,
                                self.active_palette,
                                |off_rt| unsafe {
                                    let bg_col = theme::to_d2d1(theme::rgb(bg_rgb, 0.86));
                                    if let Ok(br) = off_rt.CreateSolidColorBrush(&bg_col, None) {
                                        off_rt.FillRectangle(&theme::rect(0.0, 0.0, drawer_w, drawer_h), &br);
                                    }
                                    let ac_col = theme::to_d2d1(theme::rgb(accent_rgb, 0.14));
                                    if let Ok(ab) = off_rt.CreateSolidColorBrush(&ac_col, None) {
                                        off_rt.FillRectangle(&theme::rect(0.0, 0.0, drawer_w, 24.0), &ab);
                                    }
                                },
                            );
                            if let Some(ref layer) = built {
                                if let Some(blur) = self.gpu_cache.borrow().blur_effect.as_ref() {
                                    unsafe { blur.SetInput(0, &layer.bitmap, false) };
                                }
                            }
                            self.gpu_cache.borrow_mut().console_blur_layer = built;
                        }
                        let cache = self.gpu_cache.borrow();
                        if let (Some(blur_out), Some(_)) = (
                            cache.blur_output.as_ref(),
                            cache.console_blur_layer.as_ref(),
                        ) {
                            let _clip = AxisClip::new(target, drawer);
                            let offset = D2D_POINT_2F {
                                x: drawer.left,
                                y: drawer.top,
                            };
                            let src_rc = D2D_RECT_F {
                                left: 0.0,
                                top: 0.0,
                                right: drawer_w,
                                bottom: drawer_h,
                            };
                            unsafe {
                                backend.dc.DrawImage(
                                    blur_out,
                                    Some(&offset),
                                    Some(&src_rc),
                                    windows::Win32::Graphics::Direct2D::D2D1_INTERPOLATION_MODE_LINEAR,
                                    windows::Win32::Graphics::Direct2D::Common::D2D1_COMPOSITE_MODE_SOURCE_OVER,
                                );
                            }
                            drew_blur_effect = true;
                        }
                    }
                }
            }
            if !drew_blur_effect {
                let alpha = if uses_mica && !self.is_software_or_remote {
                    0.78
                } else if !self.is_software_or_remote {
                    0.92
                } else {
                    0.96
                };
                if let Some(br) = self.overlay_brush(bg_rgb, alpha) {
                    let rr = D2D1_ROUNDED_RECT {
                        rect: drawer,
                        radiusX: theme::RADIUS_MD,
                        radiusY: theme::RADIUS_MD,
                    };
                    unsafe { target.FillRoundedRectangle(&rr, &br) };
                }
            }
        } else {
            self.fill_round_rect(drawer, theme::RADIUS_MD, ColorToken::SurfaceSunken);
        }
        self.stroke_round_rect(
            drawer,
            theme::RADIUS_MD,
            ColorToken::BorderSubtle,
            theme::STROKE_CONTROL,
        );
        let hdr = layout.console_drawer_header;
        self.fill_round_rect(hdr, theme::RADIUS_SM, ColorToken::Surface);
        let title_rc = theme::rect(
            hdr.left + 12.0,
            hdr.top,
            layout.console_btn_native.left - 8.0,
            hdr.bottom,
        );
        let count = model.console_lines.len();
        let title = format!("{} ({})", crate::ui::i18n::tf("console.drawer.title"), count);
        self.draw_string(
            &title,
            FontRole::CaptionStrong,
            TextAlign::Leading,
            title_rc,
            ColorToken::TextPrimary,
            true,
            true,
        );
        for (rect, hit, label) in [
            (
                layout.console_btn_native,
                UiHit::ConsoleDrawerNative,
                crate::ui::i18n::tf("console.drawer.native"),
            ),
            (
                layout.console_btn_copy,
                UiHit::ConsoleDrawerCopy,
                crate::ui::i18n::tf("console.drawer.copy"),
            ),
            (
                layout.console_btn_clear,
                UiHit::ConsoleDrawerClear,
                crate::ui::i18n::tf("console.drawer.clear"),
            ),
            (
                layout.console_btn_close,
                UiHit::ConsoleDrawerClose,
                "×",
            ),
        ] {
            if theme::is_empty(rect) {
                continue;
            }
            if model.hovered == hit {
                self.fill_round_rect(rect, theme::RADIUS_SM, ColorToken::SurfaceHover);
            }
            self.stroke_round_rect(rect, theme::RADIUS_SM, ColorToken::BorderSubtle, 1.0);
            self.draw_string(
                label,
                FontRole::Micro,
                TextAlign::Center,
                rect,
                ColorToken::TextPrimary,
                false,
                true,
            );
        }

        let body = layout.console_drawer_body;
        if model.console_lines.is_empty() {
            self.draw_string(
                crate::ui::i18n::tf("console.drawer.empty"),
                FontRole::Caption,
                TextAlign::Center,
                body,
                ColorToken::TextSecondary,
                false,
                false,
            );
            return;
        }
        let line_h = 16.0f32;
        let max_lines = (theme::height(body) / line_h).floor().max(1.0) as usize;
        let start = model
            .console_scroll
            .min(model.console_lines.len().saturating_sub(1));
        for slot in 0..max_lines {
            let Some(line) = model.console_lines.get(start + slot) else {
                break;
            };
            let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
            let token = if trimmed.contains("[ERR]") || trimmed.contains("失敗") || trimmed.contains("ERROR") {
                ColorToken::Danger
            } else if trimmed.contains("[WARN]") {
                ColorToken::Warning
            } else if trimmed.contains("[FTP]") || trimmed.contains("[SFTP]") || trimmed.contains("[MOUNT]") {
                ColorToken::Accent
            } else {
                ColorToken::TextSecondary
            };
            let y = body.top + (slot as f32) * line_h;
            let rc = theme::rect(body.left + 4.0, y, body.right - 4.0, y + line_h);
            self.draw_string(trimmed, FontRole::Micro, TextAlign::Leading, rc, token, true, true);
        }
    }

    /// Area chart of the real transfer-rate history inside a sunken Fluent card with high-DPI
    /// physical-pixel cached gridlines, GPU `ID2D1PathGeometry` curve + vertical translucent
    /// gradient fill, and a glowing halo behind the peak/current sample dot.
    fn draw_fluent_mini_mode(&self, layout: &Layout, model: &UiModel) {
        let rc = layout.client;
        self.fill_round_rect(theme::inset(rc, 4.0), theme::RADIUS_LG, ColorToken::Surface);
        self.stroke_round_rect(theme::inset(rc, 4.0), theme::RADIUS_LG, ColorToken::Accent, 1.2);
        let restore_rc = if !theme::is_empty(layout.mini_restore_btn) {
            layout.mini_restore_btn
        } else {
            theme::rect((rc.right - 116.0).max(rc.left + 12.0), rc.top + 12.0, rc.right - 12.0, rc.top + 42.0)
        };
        let text_right = (restore_rc.left - 10.0).max(rc.left + 48.0);
        let pct = (model.progress01.clamp(0.0, 1.0) * 100.0).round() as u32;
        let title = if model.running {
            format!("{} · {}%", if model.active_file_text.is_empty() { "SuperCopy" } else { &model.active_file_text }, pct)
        } else {
            format!("SuperCopy · {}", crate::ui::i18n::t("mini.drop_hint"))
        };
        self.draw_string(
            &title,
            FontRole::BodyStrong,
            TextAlign::Leading,
            theme::rect(rc.left + 14.0, rc.top + 10.0, text_right, rc.top + 32.0),
            ColorToken::TextPrimary,
            true,
            false,
        );
        let speed = if model.running && !model.active_speed_text.is_empty() {
            model.active_speed_text.as_str()
        } else {
            crate::ui::i18n::t("mini.toggle_tooltip")
        };
        self.draw_string(
            speed,
            FontRole::Caption,
            TextAlign::Leading,
            theme::rect(rc.left + 14.0, rc.top + 34.0, text_right, rc.top + 52.0),
            ColorToken::TextSecondary,
            true,
            false,
        );
        // Progress bar at bottom
        let bar = theme::rect(rc.left + 14.0, rc.bottom - 18.0, rc.right - 14.0, rc.bottom - 10.0);
        self.draw_progress_bar(
            bar,
            model.progress01,
            if model.paused { ColorToken::ProgressPaused } else { ColorToken::Accent },
        );
        // Compact Restore button on top-right (single source of truth with layout & hit_test_layout)
        self.draw_button(
            restore_rc,
            crate::ui::i18n::t("mini.restore"),
            ButtonKind::Primary,
            self.state_for(UiHit::MiniModeToggle, true, model),
            false,
            true,
            false,
        );
    }

    fn draw_fluent_speed_chart(&self, rect: D2D_RECT_F, samples: &[f32], model: &UiModel) {
        if theme::is_empty(rect) {
            return;
        }
        let Some(target) = self.target.as_ref() else {
            return;
        };
        let chart_w = theme::width(rect);
        let chart_h = theme::height(rect);

        // Pre-render static chart card frame & gridlines into physical-pixel offscreen GPU texture.
        let needs_grid_rebuild = {
            let cache = self.gpu_cache.borrow();
            match cache.chart_grid_layer.as_ref() {
                Some(layer) => {
                    (layer.dip_w - chart_w).abs() > 0.5
                        || (layer.dip_h - chart_h).abs() > 0.5
                        || layer.dpi != self.dpi
                        || layer.palette_index != self.active_palette
                }
                None => true,
            }
        };
        if needs_grid_rebuild {
            let sunken_rgb = self.palette_colors[self.active_palette].colors
                [theme::token_index(ColorToken::SurfaceSunken)]
            .rgb;
            let border_rgb = self.palette_colors[self.active_palette].colors
                [theme::token_index(ColorToken::BorderSubtle)]
            .rgb;
            let built = crate::ui::d2d_backend::GpuResourceCache::build_physical_offscreen_layer(
                target,
                chart_w,
                chart_h,
                self.dpi,
                self.active_palette,
                |off_rt| unsafe {
                    let local_rc = theme::rect(0.0, 0.0, chart_w, chart_h);
                    let rr = D2D1_ROUNDED_RECT {
                        rect: local_rc,
                        radiusX: theme::RADIUS_SM,
                        radiusY: theme::RADIUS_SM,
                    };
                    if let Ok(bg) = off_rt.CreateSolidColorBrush(&theme::to_d2d1(theme::rgb(sunken_rgb, 1.0)), None) {
                        off_rt.FillRoundedRectangle(&rr, &bg);
                    }
                    if let Ok(bd) = off_rt.CreateSolidColorBrush(&theme::to_d2d1(theme::rgb(border_rgb, 1.0)), None) {
                        off_rt.DrawRoundedRectangle(&rr, &bd, 1.0, None);
                        let p_left = 8.0;
                        let p_right = (chart_w - 8.0).max(16.0);
                        let p_top = 8.0;
                        let p_base = (chart_h - 9.0).max(15.0);
                        let mid_y = (p_top + p_base) * 0.5;
                        for y in [p_top, mid_y, p_base] {
                            off_rt.DrawLine(
                                D2D_POINT_2F { x: p_left, y },
                                D2D_POINT_2F { x: p_right, y },
                                &bd,
                                1.0,
                                None::<&ID2D1StrokeStyle>,
                            );
                        }
                    }
                },
            );
            self.gpu_cache.borrow_mut().chart_grid_layer = built;
        }
        if let Some(layer) = self.gpu_cache.borrow().chart_grid_layer.as_ref() {
            unsafe {
                target.DrawBitmap(
                    &layer.bitmap,
                    Some(&rect),
                    1.0,
                    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                    None,
                );
            }
        } else {
            self.fill_round_rect(rect, theme::RADIUS_SM, ColorToken::SurfaceSunken);
            self.stroke_round_rect(rect, theme::RADIUS_SM, ColorToken::BorderSubtle, 1.0);
        }

        let plot = theme::rect(
            rect.left + 8.0,
            rect.top + 8.0,
            (rect.right - 8.0).max(rect.left + 16.0),
            (rect.bottom - 8.0).max(rect.top + 16.0),
        );
        let baseline = plot.bottom - 1.0;
        if samples.len() < 2 {
            self.draw_string(
                crate::ui::i18n::tf("fluent.stat.speed"),
                FontRole::Caption,
                TextAlign::Center,
                plot,
                ColorToken::TextTertiary,
                true,
                true,
            );
            return;
        }
        let (Some(line), Some(fallback_fill)) = (self.brush(ColorToken::Accent), self.brush(ColorToken::AccentSubtle))
        else {
            return;
        };
        let peak = samples.iter().copied().fold(0.0f32, f32::max).max(1.0);
        let usable = (theme::height(plot) - 8.0).max(4.0);
        let step = theme::width(plot) / (samples.len() - 1) as f32;
        use windows::Win32::Graphics::Direct2D::Common::{
            D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_CLOSED,
            D2D1_FIGURE_END_OPEN,
        };
        if let Some(factory) = self.factory.as_ref() {
            // 1. Filled area geometry with cached vertical translucent ID2D1LinearGradientBrush.
            if let Ok(area_geo) = unsafe { factory.CreatePathGeometry() } {
                if let Ok(sink) = unsafe { area_geo.Open() } {
                    unsafe {
                        sink.BeginFigure(
                            D2D_POINT_2F { x: plot.left, y: baseline },
                            D2D1_FIGURE_BEGIN_FILLED,
                        );
                        for index in 0..samples.len() {
                            let x = plot.left + index as f32 * step;
                            let y = baseline - (samples[index] / peak) * usable;
                            sink.AddLine(D2D_POINT_2F { x, y });
                        }
                        sink.AddLine(D2D_POINT_2F {
                            x: plot.left + (samples.len() - 1) as f32 * step,
                            y: baseline,
                        });
                        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                        let _ = sink.Close();
                        let cache = self.gpu_cache.borrow();
                        if let Some(grad) = cache.speed_area_brush.as_ref() {
                            let xform = Matrix3x2 {
                                M11: 1.0,
                                M12: 0.0,
                                M21: 0.0,
                                M22: theme::height(plot).max(1.0),
                                M31: plot.left,
                                M32: plot.top,
                            };
                            grad.SetTransform(&xform);
                            target.FillGeometry(&area_geo, grad, None);
                        } else {
                            target.FillGeometry(&area_geo, fallback_fill, None);
                        }
                    }
                }
            }
            // 2. Anti-aliased speed curve rasterized on GPU as a single ID2D1PathGeometry.
            if let Ok(curve_geo) = unsafe { factory.CreatePathGeometry() } {
                if let Ok(sink) = unsafe { curve_geo.Open() } {
                    unsafe {
                        let y0 = baseline - (samples[0] / peak) * usable;
                        sink.BeginFigure(
                            D2D_POINT_2F { x: plot.left, y: y0 },
                            D2D1_FIGURE_BEGIN_HOLLOW,
                        );
                        for index in 1..samples.len() {
                            let x = plot.left + index as f32 * step;
                            let y = baseline - (samples[index] / peak) * usable;
                            sink.AddLine(D2D_POINT_2F { x, y });
                        }
                        sink.EndFigure(D2D1_FIGURE_END_OPEN);
                        let _ = sink.Close();
                        target.DrawGeometry(&curve_geo, line, 2.0, self.round_stroke.as_ref());
                    }
                }
            }
        }
        // Glowing halo behind peak and current sample dots:
        // Tier 2+ (!is_software_or_remote): cached GPU `CLSID_D2D1Shadow` via `DrawImage`
        // (zero per-frame allocation); Tier 1 / RDP / WARP: cached `ID2D1RadialGradientBrush`.
        let current_pt = D2D_POINT_2F {
            x: plot.left + (samples.len() - 1) as f32 * step,
            y: baseline - (samples[samples.len() - 1] / peak) * usable,
        };
        let peak_pt = self.speed_chart_peak(plot, samples, peak);
        {
            let cache = self.gpu_cache.borrow();
            let used_gpu_shadow = if !self.is_software_or_remote {
                if let (Some(backend), Some(shadow_out), Some(_)) = (
                    self.d2d_backend.as_ref(),
                    cache.shadow_output.as_ref(),
                    cache.peak_dot_bitmap.as_ref(),
                ) {
                    for pt in [peak_pt, Some(current_pt)].into_iter().flatten() {
                        let offset = D2D_POINT_2F {
                            x: pt.x - 14.0,
                            y: pt.y - 14.0,
                        };
                        unsafe {
                            backend.dc.DrawImage(
                                shadow_out,
                                Some(&offset),
                                None,
                                windows::Win32::Graphics::Direct2D::D2D1_INTERPOLATION_MODE_LINEAR,
                                windows::Win32::Graphics::Direct2D::Common::D2D1_COMPOSITE_MODE_SOURCE_OVER,
                            );
                        }
                    }
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if !used_gpu_shadow {
                if let Some(halo) = cache.peak_halo_brush.as_ref() {
                    for pt in [peak_pt, Some(current_pt)].into_iter().flatten() {
                        unsafe {
                            halo.SetCenter(pt);
                            target.FillEllipse(
                                &windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
                                    point: pt,
                                    radiusX: 10.0,
                                    radiusY: 10.0,
                                },
                                halo,
                            );
                        }
                    }
                }
            }
        }
        for pt in [peak_pt, Some(current_pt)].into_iter().flatten() {
            unsafe {
                target.FillEllipse(
                    &windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
                        point: pt,
                        radiusX: 2.8,
                        radiusY: 2.8,
                    },
                    line,
                );
            }
        }
        // Live Bottleneck Pill in top-left of chart when available
        if !model.bottleneck_label.is_empty() && theme::width(rect) >= 180.0 {
            let pill = theme::rect(rect.left + 8.0, rect.top + 5.0, rect.left + 126.0, rect.top + 22.0);
            self.fill_round_rect(pill, 8.0, ColorToken::AccentSubtle);
            self.draw_string(
                &model.bottleneck_label,
                FontRole::Micro,
                TextAlign::Center,
                pill,
                ColorToken::Accent,
                true,
                false,
            );
        }
        // Interactive Hover Scrubbing Crosshair & Tooltip on the Sparkline
        if model.cursor_inside
            && theme::contains(plot, model.cursor_x, model.cursor_y)
            && samples.len() >= 2
        {
            let frac = ((model.cursor_x - plot.left) / theme::width(plot).max(1.0)).clamp(0.0, 1.0);
            let idx = ((frac * (samples.len() - 1) as f32).round() as usize).min(samples.len() - 1);
            let sx = plot.left + (idx as f32) * step;
            let sy = baseline - (samples[idx] / peak) * usable;
            if let Some(ch_br) = self.overlay_brush(0xFFFFFF, if self.active_palette == 1 { 0.35 } else { 0.45 }) {
                unsafe {
                    target.DrawLine(
                        D2D_POINT_2F { x: sx, y: plot.top },
                        D2D_POINT_2F { x: sx, y: baseline },
                        &ch_br,
                        1.0,
                        self.dashed_stroke.as_ref(),
                    );
                }
            }
            unsafe {
                target.FillEllipse(
                    &windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
                        point: D2D_POINT_2F { x: sx, y: sy },
                        radiusX: 4.5,
                        radiusY: 4.5,
                    },
                    line,
                );
            }
            let secs_ago = samples.len().saturating_sub(1 + idx);
            let tip_txt = format!(
                "-{}s · {}",
                secs_ago,
                crate::platform::speed::format_speed_value(f64::from(samples[idx].max(0.0)), false)
            );
            let tip_w = 114.0f32;
            let tip_l = (sx - tip_w * 0.5).clamp(rect.left + 4.0, (rect.right - tip_w - 4.0).max(rect.left + 4.0));
            let tip_rc = theme::rect(tip_l, (sy - 24.0).max(rect.top + 4.0), tip_l + tip_w, (sy - 4.0).max(rect.top + 22.0));
            self.fill_round_rect(tip_rc, theme::RADIUS_SM, ColorToken::SurfaceRaised);
            self.stroke_round_rect(tip_rc, theme::RADIUS_SM, ColorToken::Accent, 1.0);
            self.draw_string(&tip_txt, FontRole::Micro, TextAlign::Center, tip_rc, ColorToken::TextPrimary, true, false);
        }
        if peak > 1.0 && theme::height(rect) >= 26.0 {
            let current = samples.last().copied().unwrap_or(0.0).max(0.0);
            let readout = format!(
                "Peak {} · Now {}",
                crate::platform::speed::format_speed_value(f64::from(peak), false),
                crate::platform::speed::format_speed_value(f64::from(current), false),
            );
            self.draw_string(
                &readout,
                FontRole::Caption,
                TextAlign::Trailing,
                theme::rect(rect.left + 8.0, rect.top + 1.0, rect.right - 4.0, rect.top + 18.0),
                ColorToken::TextSecondary,
                false,
                false,
            );
        }
    }

    fn speed_chart_peak(
        &self,
        rect: D2D_RECT_F,
        samples: &[f32],
        peak: f32,
    ) -> Option<D2D_POINT_2F> {
        let index = samples
            .iter()
            .enumerate()
            .max_by(|left, right| left.1.total_cmp(right.1))
            .map(|(index, _)| index)?;
        let step = theme::width(rect) / (samples.len().saturating_sub(1).max(1)) as f32;
        let usable = (theme::height(rect) - 8.0).max(4.0);
        Some(D2D_POINT_2F {
            x: rect.left + index as f32 * step,
            y: rect.bottom - 1.0 - (samples[index] / peak) * usable,
        })
    }

    // ---- State helpers ----------------------------------------------------------------------

    fn state_for(&self, hit: UiHit, enabled: bool, model: &UiModel) -> UiState {
        if !enabled {
            return UiState::Disabled;
        }
        if model.pressed == hit {
            return UiState::Pressed;
        }
        if model.hovered == hit {
            return UiState::Hover;
        }
        UiState::Rest
    }

    fn is_focused(&self, hit: UiHit, model: &UiModel) -> bool {
        model.focus_visible && model.focused == hit
    }
}

impl Default for Renderer {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_text_rounds_and_clamps() {
        assert_eq!(percent_text(0.0), "0%");
        assert_eq!(percent_text(0.425), "43%");
        assert_eq!(percent_text(0.5), "50%");
        assert_eq!(percent_text(0.999), "100%");
        assert_eq!(percent_text(1.0), "100%");
        assert_eq!(percent_text(-1.0), "0%");
        assert_eq!(percent_text(2.0), "100%");
    }

    #[test]
    fn detail_text_prefers_progress_detail_and_joins_legacy_parts() {
        let mut model = UiModel::default();
        assert_eq!(detail_text(&model), "");

        model.status_text = "Copying".to_string();
        assert_eq!(detail_text(&model), "Copying");

        model.speed_text = "320 MB/s".to_string();
        model.eta_text = "12 s remaining".to_string();
        assert_eq!(
            detail_text(&model),
            "Copying \u{00B7} 320 MB/s \u{00B7} 12 s remaining"
        );

        model.progress_detail = "1.2 GB / 5.4 GB \u{00B7} 2/9 files".to_string();
        assert_eq!(detail_text(&model), "1.2 GB / 5.4 GB \u{00B7} 2/9 files");

        // Empty legacy parts never produce a stray separator.
        let mut sparse = UiModel::default();
        sparse.speed_text = "320 MB/s".to_string();
        assert_eq!(detail_text(&sparse), "320 MB/s");
    }

    #[test]
    fn segment_hit_mapping_matches_the_segmented_controls() {
        assert_eq!(mode_index_from_hit(UiHit::RailModeCopy), 0);
        assert_eq!(mode_index_from_hit(UiHit::RailModeMove), 1);
        assert_eq!(mode_index_from_hit(UiHit::RailVerify), -1);
        assert_eq!(policy_index_from_hit(UiHit::RailPolicyOverwrite), 0);
        assert_eq!(policy_index_from_hit(UiHit::RailPolicySkip), 1);
        assert_eq!(policy_index_from_hit(UiHit::RailPolicyRename), 2);
        assert_eq!(policy_index_from_hit(UiHit::None), -1);
    }

    #[test]
    fn button_visuals_match_contract_3_3() {
        let primary = visual_for(ButtonKind::Primary, UiState::Rest);
        assert_eq!(
            (primary.fill, primary.border, primary.text),
            (
                ColorToken::Accent,
                ColorToken::Accent,
                ColorToken::TextOnAccent
            )
        );
        let primary_hover = visual_for(ButtonKind::Primary, UiState::Hover);
        assert_eq!(primary_hover.fill, ColorToken::AccentHover);
        let primary_pressed = visual_for(ButtonKind::Primary, UiState::Pressed);
        assert_eq!(primary_pressed.fill, ColorToken::AccentPressed);
        let primary_disabled = visual_for(ButtonKind::Primary, UiState::Disabled);
        assert_eq!(
            (
                primary_disabled.fill,
                primary_disabled.border,
                primary_disabled.text
            ),
            (
                ColorToken::SurfaceSunken,
                ColorToken::BorderSubtle,
                ColorToken::TextDisabled
            )
        );

        let secondary = visual_for(ButtonKind::Secondary, UiState::Rest);
        assert_eq!(
            (secondary.fill, secondary.border, secondary.text),
            (
                ColorToken::Surface,
                ColorToken::BorderControl,
                ColorToken::TextPrimary
            )
        );
        assert_eq!(
            visual_for(ButtonKind::Secondary, UiState::Hover).fill,
            ColorToken::SurfaceSunken
        );

        let tertiary = visual_for(ButtonKind::Tertiary, UiState::Rest);
        assert_eq!(
            (tertiary.fill, tertiary.border, tertiary.text),
            (
                ColorToken::Transparent,
                ColorToken::Transparent,
                ColorToken::TextSecondary
            )
        );
        assert_eq!(
            visual_for(ButtonKind::Tertiary, UiState::Hover).fill,
            ColorToken::AccentSubtle
        );

        let danger = visual_for(ButtonKind::Danger, UiState::Rest);
        assert_eq!(danger.fill, ColorToken::Danger);
        assert_eq!(
            visual_for(ButtonKind::Danger, UiState::Hover).fill,
            ColorToken::DangerHover
        );
        assert_eq!(
            visual_for(ButtonKind::Danger, UiState::Pressed).fill,
            ColorToken::DangerPressed
        );
    }

    #[test]
    fn derived_columns_match_the_layout_columns_at_both_acceptance_sizes() {
        // 880x620: derived columns must equal the layout-provided (contract 4.2) bands.
        let layout = Layout::compute(880.0, 620.0, 96);
        let derived = resolve_columns(&layout, &layout.list_frame);
        assert_eq!(derived.name, layout.list_header_name);
        assert_eq!(derived.size, layout.list_header_size);
        assert_eq!(derived.state, layout.list_header_state);
        assert_eq!(derived.progress, layout.list_header_progress);

        // 1120x760 likewise.
        let layout = Layout::compute(1120.0, 760.0, 96);
        let derived = resolve_columns(&layout, &layout.list_frame);
        assert_eq!(derived.name, layout.list_header_name);
        assert_eq!(derived.size, layout.list_header_size);
        assert_eq!(derived.state, layout.list_header_state);
        assert_eq!(derived.progress, layout.list_header_progress);

        // A legacy layout (no header cells) derives the same wide/compact sets from the frame.
        let mut legacy = Layout::default();
        legacy.list_header_name = theme::EMPTY_RECT;
        legacy.list_header_size = theme::EMPTY_RECT;
        legacy.list_header_state = theme::EMPTY_RECT;
        legacy.list_header_progress = theme::EMPTY_RECT;
        let wide_frame = theme::rect(24.0, 176.0, 752.0, 632.0);
        let derived = resolve_columns(&legacy, &wide_frame);
        assert_eq!(theme::width(derived.size), theme::K_COLUMN_WIDTH_SIZE_WIDE);
        assert_eq!(
            theme::width(derived.state),
            theme::K_COLUMN_WIDTH_STATE_WIDE
        );
        assert_eq!(
            theme::width(derived.progress),
            theme::K_COLUMN_WIDTH_PROGRESS_WIDE
        );
        assert_eq!(
            derived.progress.right,
            wide_frame.right - theme::K_CONTENT_INSET
        );

        let compact_frame = theme::rect(24.0, 176.0, 544.0, 492.0);
        let derived = resolve_columns(&legacy, &compact_frame);
        assert_eq!(
            theme::width(derived.size),
            theme::K_COLUMN_WIDTH_SIZE_COMPACT
        );
        assert_eq!(
            theme::width(derived.state),
            theme::K_COLUMN_WIDTH_STATE_COMPACT
        );
        assert_eq!(
            theme::width(derived.progress),
            theme::K_COLUMN_WIDTH_PROGRESS_COMPACT
        );
        assert_eq!(theme::width(derived.name), 224.0);
    }

    #[test]
    fn an_uninitialized_renderer_reports_no_error_and_no_drawing() {
        let renderer = Renderer::new();
        assert_eq!(renderer.dpi(), 96);
        assert_eq!(renderer.pixel_size(), (0, 0));
        assert!(!renderer.has_error());
        assert!(!renderer.has_error());
        assert!(renderer.last_error().is_ok());
        // Text measurement requires initialized text formats (contract 3.2/3.8 tooltips).
        let mut width = -1.0;
        assert!(!renderer.measure_text_width("Hello", false, &mut width));
        assert_eq!(width, 0.0);

        // PixelToDip uses the one effective DPI (contract 4.4).
        let point = renderer.pixel_to_dip(POINT { x: 96, y: 192 });
        assert_eq!((point.x, point.y), (96.0, 192.0));
    }

    #[test]
    fn injected_failure_is_a_sticky_error() {
        let mut renderer = Renderer::new();
        renderer.set_injected_failure(E_FAIL);
        // Draw short-circuits on the injected failure before touching any device.
        let hr = renderer.draw(
            HWND(std::ptr::null_mut()),
            &Layout::default(),
            &UiModel::default(),
            &EmptyRows,
        );
        assert_eq!(hr, E_FAIL);
        assert!(renderer.has_error());

        renderer.clear_injected_failure();
        renderer.clear_error();
        assert!(!renderer.has_error());
    }

    #[test]
    fn middle_truncate_preserves_extension() {
        assert_eq!(
            middle_truncate_preserving_ext("IMG_5664_very_long_filename.HEIC", 17),
            "IMG_5664...e.HEIC"
        );
        assert_eq!(middle_truncate_preserving_ext("short.txt", 20), "short.txt");
        assert_eq!(
            middle_truncate_preserving_ext("no_extension_very_long_name", 12),
            "no_ex...name"
        );
    }

    #[test]
    fn set_accent_color_updates_both_palettes_and_marks_brushes_dirty() {
        let mut renderer = Renderer::new();
        renderer.set_accent_color("#EC4899");
        assert!(!renderer.brushes_ready);
        let light_acc = renderer.palette_colors[0].colors[theme::token_index(ColorToken::Accent)].rgb;
        let dark_acc = renderer.palette_colors[1].colors[theme::token_index(ColorToken::Accent)].rgb;
        assert_eq!(light_acc, 0xEC4899);
        assert_ne!(dark_acc, theme::make_dark_palette().colors[theme::token_index(ColorToken::Accent)].rgb);
    }

    struct EmptyRows;

    impl RowSource for EmptyRows {
        fn get_row(&self, _index: usize, out: &mut RowView) {
            *out = RowView::default();
        }
    }
}

#[cfg(test)]
mod direct_pairing_layout_tests {
    use super::*;

    #[test]
    fn direct_pairing_uses_full_width_and_compact_height() {
        let client = theme::rect(0.0, 0.0, 960.0, 680.0);
        let direct = FluentModalKind::DirectCodeShow;
        let (card, primary, _, _, presets) = Renderer::fluent_modal_rects(client, direct);
        let code = Renderer::pairing_code_box_rect(client, direct);
        assert_eq!(card.right - code.right, 24.0);
        assert!(code.bottom < primary.top);
        assert!(presets.iter().all(|rect| theme::is_empty(*rect)));
        let (wan, _, _, _, _) = Renderer::fluent_modal_rects(client, FluentModalKind::ShareCodeShow);
        assert!(theme::height(card) < theme::height(wan));
    }
}
