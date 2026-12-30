//! Pure Direct2D SwapChain1 Settings view model — 100% 1:1 control parity across all 9 pages
//! (`General`, `Transfer`, `Filters`, `Filesystem`, `Behavior`, `Integration`, `Advanced`,
//! `Appearance & Font`, `LAN P2P`), with Honest UI disabled-reason rows, smooth GPU animations,
//! pure-D2D auto-flip dropdown flyouts, and complete keyboard navigation.

use std::collections::HashMap;

use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;

use crate::core::types::{CompletionAction, ConflictPolicy, SymlinkPolicy};
use crate::platform::settings::{Settings, TransferPreset};
use crate::ui::i18n::{t, tf};
use crate::ui::theme;

pub const SETTINGS_PAGE_COUNT: usize = 10;

/// Width reserved on the right side of a slider's `control_rect` for the percentage label (e.g. "80%").
pub const SLIDER_VALUE_LABEL_W: f32 = 48.0;

/// Returns `(track_left, track_right)` in DIPs for a slider's `control_rect`, shared identically
/// between `renderer.rs` and `settings_view.rs` so the thumb tracks the mouse 1:1 from 0% to 100%.
pub fn slider_track_span(control_rect: D2D_RECT_F) -> (f32, f32) {
    let left = control_rect.left;
    let right = (control_rect.right - SLIDER_VALUE_LABEL_W).max(left + 24.0);
    (left, right)
}

fn apply_slider_setting(id: SettingId, value: f32, settings: &mut Settings) {
    let v = value.clamp(0.0, 1.0);
    match id {
        SettingId::GlassBlur => {
            settings.glass_blur = v;
            settings.glass_strength = v;
        }
        SettingId::GlassTint => settings.glass_tint = v,
        SettingId::GlassRefraction => settings.glass_refraction = v,
        SettingId::GlassSaturation => settings.glass_saturation = v,
        SettingId::GlassSurfaceOpacity => settings.glass_surface_opacity = v,
        SettingId::CardBorderGlow => settings.card_border_glow = v,
        _ => settings.glass_strength = v,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SettingId {
    // Page 0: General (27)
    Language,
    ConflictPolicy,
    DefaultMode,
    DecimalUnits,
    ConfirmExecute,
    CtrlConfirm,
    SpeedDisplayMode,
    InfoUpdateSpan,
    BalloonNotify,
    SpeedSrc,
    SpeedDest,
    SpeedBoth,
    ReopenWelcome,
    DefaultDestDir,
    DefaultDestBrowse,
    QueueWhenBusy,
    UseWindowsIcons,
    ArrivalEffect,
    AutoExpandGraph,
    RenderMode,
    DeveloperMode,
    ShortcutNewTransfer,
    ShortcutOpenSettings,
    ShortcutToggleConsole,
    ShortcutToggleGraph,
    ShortcutEditPath,
    ShortcutReset,
    GlobalHotkeyEnabled,
    GlobalHotkey,
    SettingsExport,
    SettingsImport,
    SettingsResetAll,
    // Page 1: Transfer (29)
    PresetBalanced,
    PresetNvme,
    PresetHdd,
    PresetNas,
    PresetCustom,
    DiskAwareQueue,
    Workers,
    BufferMiB,
    SmallFileKiB,
    IoUnitMiB,
    OverlapIo,
    NoOverlapRemovable,
    RetryCount,
    NetworkTimeout,
    DirectIo,
    DirectIoThreshold,
    WriteThrough,
    SpeedLimit,
    LowIo,
    CpuAffinity,
    VerifyAfterCopy,
    HashAlgo,
    VerifyPerfect,
    AtVerifyError,
    Timestamp1980,
    Resume1980,
    AddVerifyInfo,
    LogSrcHash,
    RateIncludesVerify,
    TimestampTolerance,
    DstMode,
    DstGrace,
    FtpResumeUploads,
    // Page 2: Filters (11 + 2 chip rows)
    IncludeFilter,
    FilterFmtAll,
    FilterFmtImages,
    FilterFmtVideo,
    FilterFmtAudio,
    FilterFmtDocs,
    FilterFmtArchive,
    ExcludeFiles,
    ExcludeFilesBrowse,
    ExcludeFolders,
    ExcludeFoldersBrowse,
    MinSize,
    MaxSize,
    FilterFromDate,
    FilterToDate,
    FilterDateToday,
    FilterDate7d,
    FilterDate30d,
    FilterDateYear,
    FilterDateClear,
    SkipEmptyDirs,
    DeleteDirsWithFilter,
    // Page 3: Filesystem (12)
    PreserveTimestamps,
    PreserveAttributes,
    ForceReadOnly,
    PreserveAltStream,
    PreserveAcl,
    PreserveOwner,
    PreallocateSpace,
    SymlinkPolicy,
    PreserveHardlinks,
    SharedOpenDest,
    WipeAndDelete,
    NsaWipe,
    // Page 4: Behavior (24)
    StartWithWindows,
    StartMinimizedToTray,
    SingleClickTrayToggle,
    ConfirmExitDuringTransfer,
    OpenDestOnComplete,
    AutoClearCompleted,
    RememberLastTab,
    ClipboardQuickPastePrompt,
    MinimizeToTray,
    CloseToTray,
    ShowNotifications,
    PlaySounds,
    OnCompletion,
    ConfirmMove,
    ConfirmSyncDelete,
    SerialMove,
    MoveSizeDate,
    MoveVerify,
    SyncDeleteFirst,
    ModifiedNameSameDir,
    PreventSleep,
    PostCommand,
    WebhookUrl,
    WebhookTest,
    // Page 5: Integration (19)
    ShellEnable,
    ShellElevate,
    ShellRcCopy,
    ShellRcDelete,
    ShellRcPaste,
    ShellSubMenu,
    ShellDdCopy,
    ShellDdMove,
    ShellDdSubMenu,
    ShellHookDefaultDd,
    ShellDdConfirmEveryTime,
    ShellCopyMode,
    ShellAutoClose,
    ShellNoConfirmDel,
    ShellNoConfirmOps,
    ShellNoTopWin11,
    ShellMoveNoOverwrite,
    ShellRunInTasktray,
    ShellInstall,
    ShellUninstall,
    // Page 6: Advanced (19)
    MaxProcs,
    NoWaitProcs,
    LogPath,
    LogPathBrowse,
    OpenLogDir,
    LogVerbosity,
    AutoSaveLog,
    ErrorLog,
    LogAclErrors,
    LogAdsErrors,
    HistoryCount,
    AlwaysOnTop,
    NonStop,
    EstimateMode,
    DefenderBypass,
    LargeFetch,
    EnhancedMedia,
    CloudPolicy,
    AutoCheckUpdates,
    UpdateFeedUrl,
    HddMode,
    DriveItem(u8),
    DriveAddParallel,
    DriveAddGroup,
    DriveRefresh,
    ParallelDrives,
    DriveGroups,
    UncPolicy,
    OpenLegacyAdvanced,
    // Page 7: Appearance & Font (5)
    ThemeMode,
    /// App-drawn glass transparency (Appearance).
    WindowGlass,
    /// Liquid-glass intensity slider 0..1 (Appearance).
    GlassStrength,
    /// Backdrop material selector (Solid / Mica / Mica Alt / Acrylic / Liquid Glass).
    BackdropMaterial,
    /// HyperGlass fine-grained sliders (0..1).
    GlassBlur,
    GlassTint,
    GlassRefraction,
    GlassSaturation,
    GlassSurfaceOpacity,
    GlassFreezeUnfocused,
    GlassReset,
    PopupMaterial,
    AccentColor,
    BackgroundSource,
    /// Optional background image path or URL (Appearance) + its browse action.
    BackgroundImage,
    BackgroundImageBrowse,
    // 20 Custom Style / Color / Theme Settings (v1.0.33)
    ColorThemePreset,
    SeasonalDecorationsEnabled,
    SeasonalBackdropEnabled,
    TitleAccessoryMode,
    SeasonalAnimateUnfocused,
    PreventSleepDuringTransfer,
    EcoThrottleOnBattery,
    AutoRetryTransientCount,
    CustomCanvasColor,
    CustomSurfaceColor,
    CustomSidebarColor,
    CustomAccentHex,
    ProgressBarStyle,
    SparklineColorScheme,
    CardCornerRadius,
    ButtonCornerRadius,
    CardBorderWidth,
    CardBorderGlow,
    ShadowDepth,
    UiDensity,
    SidebarWidthMode,
    SidebarIndicatorStyle,
    ProgressBarHeight,
    AnimationSpeed,
    HeadingFontWeight,
    ListZebraStriping,
    ProgressShimmer,
    FontFamily,
    FontSizePt,
    FontReset,
    ResetCustomColors,
    // Page 8: LAN / P2P (24 — RUDP/P2P + WAN Relay + Bore + Cloudflared + Restricted WAN Pref)
    LanTransportMode,
    WanTransportPref,
    LanUdpFallbackTcp,
    LanPort,
    LanShareCodePort,
    LanHotspotPassword,
    LanMobileShareAutoStart,
    LanMobileShareQuickSave,
    LanLocalSendPort,
    LanMobileClearTrusted,
    LanGoogleDriveFolder,
    LanGoogleSyncName,
    LanGoogleAccountManage,
    LanParallelStreams,
    LanUdpMtuPayload,
    LanUdpWindowSize,
    LanUdpSocketBufMb,
    LanUdpSackTimeoutMs,
    LanUdpMaxRetries,
    LanUdpRateLimitMbps,
    LanEnabled,
    LanBeaconIntervalSec,
    LanFilterVirtualNic,
    LanRequirePin,
    LanReceiveConfirm,
    LanAutoAcceptTrusted,
    LanSha256Verify,
    LanPackFoldersZip,
    LanDedupeFiles,
    LanExtractArchives,
    LanResumeScpart,
    LanPreallocateFile,
    LanPreventSleep,
    LanFirewallCheck,
    LanWanRelayMode,
    LanBoreServer,
    LanCloudflaredAction,
    // Page 9: Remote Sites (15 + FtpResumeUploads — Global connection, TLS/SSH security, and transfer defaults)
    RemoteDefaultTimeout,
    RemoteRetryCount,
    RemoteKeepaliveEnabled,
    RemoteKeepaliveSecs,
    RemoteIpVersion,
    RemoteMinTls,
    RemoteMaxTls,
    RemoteReuseTls,
    RemoteHostKeyPolicy,
    RemoteUseUserKnownHosts,
    RemoteFtpPassive,
    RemoteTransferMode,
    RemoteBufferKb,
    RemoteCacheDir,
    RemoteMaxConcurrent,
    // Global actions
    BackButton,
    RestoreDefaults,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SettingRowKind {
    Section(String),
    Toggle {
        id: SettingId,
        label: String,
        desc: String,
        checked: bool,
        disabled_reason: Option<String>,
    },
    /// 0.0..1.0 continuous slider (Liquid Glass strength).
    Slider {
        id: SettingId,
        label: String,
        desc: String,
        value: f32,
    },
    Dropdown {
        id: SettingId,
        label: String,
        desc: String,
        options: Vec<String>,
        selected: usize,
        disabled_reason: Option<String>,
    },
    TextInput {
        id: SettingId,
        label: String,
        desc: String,
        value: String,
        disabled_reason: Option<String>,
    },
    ComboInput {
        id: SettingId,
        label: String,
        desc: String,
        value: String,
        presets: Vec<String>,
        disabled_reason: Option<String>,
    },
    TextWithBrowse {
        id: SettingId,
        browse_id: SettingId,
        label: String,
        desc: String,
        value: String,
        browse_text: String,
    },
    ChipRow {
        chips: Vec<(SettingId, String)>,
    },
    PresetGrid {
        active: TransferPreset,
    },
    ActionButton {
        id: SettingId,
        label: String,
        desc: String,
        button_text: String,
        accent: bool,
        disabled_reason: Option<String>,
    },
    FontPreview {
        family: String,
        size_pt: u32,
    },
    DatePickerButton {
        id: SettingId,
        label: String,
        desc: String,
        value: String,
    },
    DrivePickerCard {
        hint: String,
        drives: Vec<DriveItemView>,
        btn_labels: [String; 3],
    },
    InfoBanner {
        text: String,
        is_warning: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FocusZone {
    NavRail,
    #[default]
    Content,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveItemView {
    pub letter: char,
    pub description: String,
    pub selected: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SettingRowLayout {
    pub kind: SettingRowKind,
    pub card_rect: D2D_RECT_F,
    pub control_rect: D2D_RECT_F,
    pub aux_rect: D2D_RECT_F,
    pub preset_rects: [D2D_RECT_F; 5],
    pub chip_rects: Vec<D2D_RECT_F>,
    pub drive_row_rects: Vec<D2D_RECT_F>,
    pub drive_btn_rects: [D2D_RECT_F; 3],
}

#[derive(Debug, Clone, PartialEq)]
pub struct OpenDropdown {
    pub id: SettingId,
    pub anchor: D2D_RECT_F,
    pub options: Vec<String>,
    pub selected: usize,
    pub hovered_opt: Option<usize>,
    pub scroll_offset: usize,
}

impl OpenDropdown {
    pub const MAX_VISIBLE: usize = 6;
    pub fn visible_count(&self) -> usize {
        self.options.len().clamp(1, Self::MAX_VISIBLE)
    }
    pub fn visible_count_for_height(&self, max_h: f32) -> usize {
        let item_h = 32.0f32;
        let max_by_h = (((max_h - 8.0) / item_h).floor() as usize).max(2);
        self.options.len().clamp(1, Self::MAX_VISIBLE.min(max_by_h))
    }
    pub fn desired_width(&self) -> f32 {
        let anchor_w = theme::width(self.anchor);
        let max_units: usize = self
            .options
            .iter()
            .map(|opt| opt.chars().map(|c| if c as u32 > 0x2E7F { 2 } else { 1 }).sum())
            .max()
            .unwrap_or(0);
        let est = (max_units as f32) * 7.8 + 48.0;
        est.max(anchor_w).min(380.0)
    }
    /// Clamped top visible option index shared identically by rendering and mouse hit-testing.
    pub fn clamped_start(&self) -> usize {
        self.scroll_offset
            .min(self.options.len().saturating_sub(self.visible_count()))
    }
    pub fn ensure_opt_visible(&mut self, idx: usize) {
        let vis = self.visible_count();
        if idx < self.scroll_offset {
            self.scroll_offset = idx;
        } else if idx >= self.scroll_offset + vis {
            self.scroll_offset = idx + 1 - vis;
        }
        let max_off = self.options.len().saturating_sub(vis);
        self.scroll_offset = self.scroll_offset.min(max_off);
    }
}

pub const COLOR_PICKER_SWATCHES: [&str; 12] = [
    "#0EA5E9", "#0078D4", "#8B5CF6", "#EC4899", "#EF4444", "#F59E0B",
    "#10B981", "#14B8A6", "#1E1E2E", "#18181B", "#0F172A", "#FFFFFF",
];

#[derive(Debug, Clone, PartialEq)]
pub struct OpenColorPicker {
    pub id: SettingId,
    pub anchor: D2D_RECT_F,
    pub current_hex: String,
    pub hovered_swatch: Option<usize>,
    pub hovered_more: bool,
    pub hovered_clear: bool,
}

impl SettingId {
    pub fn is_shortcut(self) -> bool {
        matches!(
            self,
            SettingId::ShortcutNewTransfer
                | SettingId::ShortcutOpenSettings
                | SettingId::ShortcutToggleConsole
                | SettingId::ShortcutToggleGraph
                | SettingId::ShortcutEditPath
                | SettingId::GlobalHotkey
        )
    }

    pub fn is_color_hex(self) -> bool {
        matches!(
            self,
            SettingId::CustomCanvasColor
                | SettingId::CustomSurfaceColor
                | SettingId::CustomSidebarColor
                | SettingId::CustomAccentHex
        )
    }
}

/// Formats a Win32 virtual-key press + modifiers into a normalized shortcut string like
/// `"Ctrl+Shift+N"` or `"F5"`. Returns `None` for bare modifier keys or unsupported keys.
pub fn format_shortcut_chord(vk: u32, ctrl: bool, shift: bool, alt: bool) -> Option<String> {
    // Ignore pure modifier presses (Ctrl, Shift, Alt, Win).
    if matches!(
        vk,
        0x10 | 0x11 | 0x12 | 0x5B | 0x5C | 0xA0..=0xA5
    ) {
        return None;
    }
    let key_name: String = match vk {
        0x41..=0x5A => ((vk as u8) as char).to_string(),
        0x30..=0x39 => ((vk as u8) as char).to_string(),
        0x70..=0x7B => format!("F{}", vk - 0x6F),
        0xBC => ",".to_owned(),
        0xBE => ".".to_owned(),
        0xBF => "/".to_owned(),
        0xC0 => "`".to_owned(),
        0xBA => ";".to_owned(),
        0xDE => "'".to_owned(),
        0xDB => "[".to_owned(),
        0xDD => "]".to_owned(),
        0xBD => "-".to_owned(),
        0xBB => "=".to_owned(),
        0x20 => "Space".to_owned(),
        0x09 => "Tab".to_owned(),
        0x2D => "Insert".to_owned(),
        0x2E => "Delete".to_owned(),
        0x24 => "Home".to_owned(),
        0x23 => "End".to_owned(),
        0x21 => "PageUp".to_owned(),
        0x22 => "PageDown".to_owned(),
        0x25 => "Left".to_owned(),
        0x26 => "Up".to_owned(),
        0x27 => "Right".to_owned(),
        0x28 => "Down".to_owned(),
        _ => return None,
    };
    let is_fn_key = (0x70..=0x7B).contains(&vk);
    if !ctrl && !alt && !shift && !is_fn_key {
        return None;
    }
    let mut parts: Vec<&str> = Vec::with_capacity(4);
    if ctrl {
        parts.push("Ctrl");
    }
    if alt {
        parts.push("Alt");
    }
    if shift {
        parts.push("Shift");
    }
    parts.push(&key_name);
    Some(parts.join("+"))
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct SettingsViewSnapshot {
    pub active_page: usize,
    pub nav_titles: Vec<String>,
    pub page_title: String,
    pub page_subtitle: String,
    pub back_rect: D2D_RECT_F,
    pub nav_panel_rect: D2D_RECT_F,
    pub nav_item_rects: Vec<D2D_RECT_F>,
    pub nav_pill_y: f32,
    pub content_viewport: D2D_RECT_F,
    pub scrollbar_track: D2D_RECT_F,
    pub scrollbar_thumb: D2D_RECT_F,
    pub footer_rect: D2D_RECT_F,
    pub restore_rect: D2D_RECT_F,
    pub rows: Vec<SettingRowLayout>,
    pub scroll_y: f32,
    pub scroll_max: f32,
    pub page_enter_t: f32,
    pub hovered_id: Option<SettingId>,
    pub pressed_id: Option<SettingId>,
    pub scrollbar_hovered: bool,
    pub scrollbar_dragging: bool,
    pub hovered_nav: Option<usize>,
    pub focused_id: Option<SettingId>,
    pub focus_zone: FocusZone,
    pub focus_visible: bool,
    pub editing_id: Option<SettingId>,
    pub scrubbing_id: Option<SettingId>,
    pub open_dropdown: Option<OpenDropdown>,
    pub dd_scroll_hovered: bool,
    pub dd_scroll_dragging: bool,
    pub open_color_picker: Option<OpenColorPicker>,
    pub capturing_shortcut: Option<SettingId>,
    pub toggle_anim: HashMap<SettingId, f32>,
    pub saved_flash_t: f32,
    pub status_text: String,
    pub validation_toast: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SettingsAction {
    None,
    Back,
    Changed {
        render_mode_changed: bool,
        language_changed: bool,
        theme_changed: bool,
    },
    StartInlineEdit {
        id: SettingId,
        rect_dip: [f32; 4],
        initial_text: String,
    },
    OpenNativeColorPicker {
        id: SettingId,
        initial_hex: String,
    },
    EndInlineEdit,
    PickFilterDate {
        is_from: bool,
        anchor_dip: [f32; 4],
    },
    RefreshDrives,
    AddParallelDrives,
    AddDriveGroup,
    ShellInstall,
    ShellUninstall,
    ShellElevate,
    DownloadCloudflared,
    ClearMobileTrusted,
    OpenGoogleAccount,
    OpenLegacyAdvanced,
    ReopenWelcomeWizard,
    BrowseDefaultDest,
    BrowseExcludeFiles,
    BrowseExcludeFolders,
    BrowseLogPath,
    BrowseBackgroundImage,
    /// Live slider drag: apply the Liquid Glass strength immediately.
    SetGlassStrength(f32),
    OpenLogDir,
    TestWebhook,
    ExportSettings,
    ImportSettings,
    ConfirmRestoreDefaults,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ActiveScrub {
    pub id: SettingId,
    pub start_x: f32,
    pub start_val: i64,
    pub min_val: i64,
    pub max_val: i64,
    pub step: i64,
    pub dragged: bool,
    pub edit_rect: [f32; 4],
    pub initial_text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TouchPanTarget {
    None,
    Content,
    Dropdown,
    Nav,
    /// Pointer captured to dismiss an open popup or dispatch a tap inside a non-scrollable popup (e.g. color picker).
    DismissOnly,
}

#[derive(Debug, Clone)]
struct SettingsTouchPan {
    active: bool,
    pointer_id: u32,
    target: TouchPanTarget,
    start_x: f32,
    start_y: f32,
    last_y: f32,
    last_time: std::time::Instant,
    dragging: bool,
    dismissed_popup: bool,
    dd_accum_dip: f32,
    vel_y: f32,
}

impl Default for SettingsTouchPan {
    fn default() -> Self {
        Self {
            active: false,
            pointer_id: 0,
            target: TouchPanTarget::None,
            start_x: 0.0,
            start_y: 0.0,
            last_y: 0.0,
            last_time: std::time::Instant::now(),
            dragging: false,
            dismissed_popup: false,
            dd_accum_dip: 0.0,
            vel_y: 0.0,
        }
    }
}

pub struct SettingsViewState {
    pub active_page: usize,
    pub scroll_current: f32,
    pub scroll_target: f32,
    pub scroll_max: f32,
    pub nav_pill_y: f32,
    pub page_enter_t: f32,
    pub hovered_id: Option<SettingId>,
    pub pressed_id: Option<SettingId>,
    pub scrollbar_hovered: bool,
    pub scrollbar_dragging: bool,
    pub hovered_nav: Option<usize>,
    pub focused_id: Option<SettingId>,
    pub focus_zone: FocusZone,
    pub focus_visible: bool,
    pub editing_id: Option<SettingId>,
    pub active_scrub: Option<ActiveScrub>,
    /// Dragging the Liquid Glass strength slider (Appearance page).
    pub active_slider: Option<SettingId>,
    pub open_dropdown: Option<OpenDropdown>,
    pub dd_scroll_hovered: bool,
    pub dd_scroll_dragging: bool,
    pub dd_scroll_drag_offset: f32,
    pub open_color_picker: Option<OpenColorPicker>,
    pub capturing_shortcut: Option<SettingId>,
    pub toggle_anim: HashMap<SettingId, f32>,
    pub saved_flash_t: f32,
    pub status_text: String,
    pub validation_toast: Option<String>,
    pub drive_entries: Vec<crate::platform::drives::DriveEntry>,
    pub selected_drives: Vec<char>,
    pub is_elevated: bool,
    pub shell_installed: bool,
    pub firewall_ready: bool,
    pub firewall_detail: String,
    pub cf_installed_path: Option<String>,
    pub cf_downloading: bool,
    pub cf_status_detail: String,
    pub installed_fonts: Vec<String>,
    pub scrollbar_drag_offset: f32,
    touch_pan: SettingsTouchPan,
    /// Residual vertical inertial scroll velocity in DIPs/sec after a touch fling.
    pub touch_vel_y: f32,
    /// When `false` (default), seasonal pickers show only the current in-season surprise holiday(s).
    /// Clicking the app title logo 5 times toggles this to reveal all 6 holiday packs.
    pub seasonal_easter_egg_unlocked: bool,
    pub last_snapshot: SettingsViewSnapshot,
}

impl Default for SettingsViewState {
    fn default() -> Self {
        Self {
            active_page: 0,
            scroll_current: 0.0,
            scroll_target: 0.0,
            scroll_max: 0.0,
            nav_pill_y: -1.0,
            page_enter_t: 1.0,
            hovered_id: None,
            pressed_id: None,
            scrollbar_hovered: false,
            scrollbar_dragging: false,
            hovered_nav: None,
            focused_id: None,
            focus_zone: FocusZone::Content,
            focus_visible: false,
            editing_id: None,
            active_scrub: None,
            active_slider: None,
            open_dropdown: None,
            dd_scroll_hovered: false,
            dd_scroll_dragging: false,
            dd_scroll_drag_offset: 0.0,
            open_color_picker: None,
            capturing_shortcut: None,
            toggle_anim: HashMap::new(),
            saved_flash_t: 0.0,
            status_text: String::new(),
            validation_toast: None,
            drive_entries: Vec::new(),
            selected_drives: Vec::new(),
            is_elevated: crate::platform::security::is_process_elevated(),
            shell_installed: false,
            firewall_ready: false,
            firewall_detail: String::new(),
            cf_installed_path: None,
            cf_downloading: false,
            cf_status_detail: String::new(),
            installed_fonts: Vec::new(),
            scrollbar_drag_offset: 0.0,
            touch_pan: SettingsTouchPan::default(),
            touch_vel_y: 0.0,
            seasonal_easter_egg_unlocked: false,
            last_snapshot: SettingsViewSnapshot::default(),
        }
    }
}

fn local_date_days_ago(days_ago: i64) -> String {
    use std::time::{Duration, SystemTime, UNIX_EPOCH};
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let target = now.saturating_sub(Duration::from_secs((days_ago.max(0) as u64) * 86_400));
    let days = (target.as_secs() / 86_400) as i64;
    // Howard Hinnant civil-from-days algorithm (Gregorian UTC).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let yr = if m <= 2 { y + 1 } else { y };
    format!("{yr:04}-{m:02}-{d:02}")
}

fn toggle_row(
    id: SettingId,
    label: &str,
    desc: &str,
    checked: bool,
    disabled_reason: Option<String>,
) -> SettingRowKind {
    SettingRowKind::Toggle {
        id,
        label: label.to_owned(),
        desc: desc.to_owned(),
        checked,
        disabled_reason,
    }
}

fn dropdown_row(
    id: SettingId,
    label: &str,
    desc: &str,
    options: Vec<String>,
    selected: usize,
    disabled_reason: Option<String>,
) -> SettingRowKind {
    SettingRowKind::Dropdown {
        id,
        label: label.to_owned(),
        desc: desc.to_owned(),
        options,
        selected,
        disabled_reason,
    }
}

fn text_row(
    id: SettingId,
    label: &str,
    desc: &str,
    value: String,
    disabled_reason: Option<String>,
) -> SettingRowKind {
    SettingRowKind::TextInput {
        id,
        label: label.to_owned(),
        desc: desc.to_owned(),
        value,
        disabled_reason,
    }
}

fn combo_row(
    id: SettingId,
    label: &str,
    desc: &str,
    value: String,
    presets: &[&str],
    disabled_reason: Option<String>,
) -> SettingRowKind {
    SettingRowKind::ComboInput {
        id,
        label: label.to_owned(),
        desc: desc.to_owned(),
        value,
        presets: presets.iter().map(|s| (*s).to_owned()).collect(),
        disabled_reason,
    }
}

impl SettingsViewState {
    pub fn nav_titles() -> Vec<String> {
        vec![
            t("settings.tab.general").to_owned(),
            t("settings.tab.transfer").to_owned(),
            t("settings.tab.filters").to_owned(),
            t("settings.tab.filesystem").to_owned(),
            t("settings.tab.behavior").to_owned(),
            t("settings.tab.integration").to_owned(),
            t("settings.tab.advanced").to_owned(),
            t("settings.page.font").to_owned(),
            t("settings.page.lan_p2p").to_owned(),
            t("settings.nav.remote_sites").to_owned(),
        ]
    }

    pub fn page_subtitle(page: usize) -> String {
        match page {
            0 => tf("settings.page.general.desc").to_owned(),
            1 => tf("settings.page.transfer.desc").to_owned(),
            2 => tf("settings.page.filters.desc").to_owned(),
            3 => tf("settings.page.filesystem.desc").to_owned(),
            4 => tf("settings.page.behavior.desc").to_owned(),
            5 => tf("settings.page.integration.desc").to_owned(),
            6 => tf("settings.page.advanced.desc").to_owned(),
            7 => t("settings.page.font.subtitle").to_owned(),
            8 => t("settings.page.lan_p2p.subtitle").to_owned(),
            _ => t("settings.sub.remote_sites").to_owned(),
        }
    }

    /// Populates settings system info immediately from already-cached MainWindow state
    /// without running blocking `GetVolumeInformationW` / `GetDiskFreeSpaceExW` / COM firewall
    /// queries synchronously on the UI thread.
    pub fn refresh_system_info_from_cache(
        &mut self,
        cached_drives: &[crate::platform::drives::DriveEntry],
        cached_firewall: &crate::net_transfer::firewall::FirewallStatus,
    ) {
        self.drive_entries = cached_drives.to_vec();
        self.selected_drives.retain(|ch| {
            self.drive_entries
                .iter()
                .any(|d| d.letter.eq_ignore_ascii_case(ch))
        });
        self.is_elevated = crate::platform::security::is_process_elevated();
        self.shell_installed = crate::platform::shell::ShellIntegration::is_installed();
        self.firewall_ready = cached_firewall.allowed;
        self.firewall_detail = cached_firewall.detail.clone();
        self.cf_installed_path = crate::net_transfer::tunnel::find_cloudflared_binary()
            .map(|p| p.display().to_string());
        if self.installed_fonts.is_empty() {
            let mut fams = crate::ui::font_dialog::get_ui_curated_fonts();
            if fams.is_empty() {
                fams = vec![
                    "Segoe UI Variable".to_owned(),
                    "Segoe UI".to_owned(),
                    "Microsoft JhengHei UI".to_owned(),
                    "Microsoft YaHei UI".to_owned(),
                    "Meiryo UI".to_owned(),
                ];
            }
            self.installed_fonts = fams;
        }
    }

    pub fn refresh_system_info(&mut self, lan_port: u16) {
        self.drive_entries = crate::platform::drives::enumerate_drives();
        self.selected_drives.retain(|ch| {
            self.drive_entries
                .iter()
                .any(|d| d.letter.eq_ignore_ascii_case(ch))
        });
        self.is_elevated = crate::platform::security::is_process_elevated();
        self.shell_installed = crate::platform::shell::ShellIntegration::is_installed();
        let fw = crate::net_transfer::firewall::check_inbound_firewall_status_for_port(lan_port);
        self.firewall_ready = fw.allowed;
        self.firewall_detail = fw.detail;
        self.cf_installed_path = crate::net_transfer::tunnel::find_cloudflared_binary()
            .map(|p| p.display().to_string());
        if self.installed_fonts.is_empty() {
            let mut fams = crate::ui::font_dialog::get_ui_curated_fonts();
            if fams.is_empty() {
                fams = vec![
                    "Segoe UI Variable".to_owned(),
                    "Segoe UI".to_owned(),
                    "Microsoft JhengHei UI".to_owned(),
                    "Microsoft YaHei UI".to_owned(),
                    "Meiryo UI".to_owned(),
                ];
            }
            self.installed_fonts = fams;
        }
    }

    pub fn enter_keyboard_focus(&mut self) {
        self.focus_zone = FocusZone::Content;
        if self.focused_id.is_none() {
            let ids = self.focusable_ids();
            if let Some(&first) = ids.first() {
                self.focused_id = Some(first);
            }
        }
    }

    pub fn switch_page(&mut self, page: usize, reduced_motion: bool) {
        let next = page.min(SETTINGS_PAGE_COUNT - 1);
        if next == self.active_page {
            return;
        }
        self.active_page = next;
        self.scroll_current = 0.0;
        self.scroll_target = 0.0;
        self.open_dropdown = None;
        self.open_color_picker = None;
        self.capturing_shortcut = None;
        self.editing_id = None;
        self.focused_id = None;
        self.page_enter_t = if reduced_motion { 1.0 } else { 0.0 };
    }

    pub fn scroll_by(&mut self, delta_dip: f32) {
        self.open_dropdown = None;
        self.scroll_target = (self.scroll_target + delta_dip).clamp(0.0, self.scroll_max);
    }

    /// True when inertial touch scrolling is still coasting.
    pub fn has_touch_inertia(&self) -> bool {
        self.touch_vel_y.abs() > 14.0
    }

    /// True when this `pointer_id` was claimed by `on_touch_down` and is actively tracked.
    pub fn has_active_touch(&self, pointer_id: u32) -> bool {
        self.touch_pan.active && self.touch_pan.pointer_id == pointer_id
    }

    fn scrollable_target_at(&self, dip_x: f32, dip_y: f32) -> TouchPanTarget {
        if theme::contains(self.last_snapshot.content_viewport, dip_x, dip_y) {
            // Do not hijack horizontal slider drags with vertical touch pan
            let y_content = dip_y + self.scroll_current;
            let on_slider = self.last_snapshot.rows.iter().any(|row| {
                matches!(row.kind, SettingRowKind::Slider { .. })
                    && theme::contains(row.control_rect, dip_x, y_content)
            });
            if on_slider {
                TouchPanTarget::None
            } else {
                TouchPanTarget::Content
            }
        } else if theme::contains(self.last_snapshot.nav_panel_rect, dip_x, dip_y) {
            TouchPanTarget::Nav
        } else {
            TouchPanTarget::None
        }
    }

    /// Begins tracking a touch/pen contact inside the Settings surface.
    /// Returns `true` when the contact is claimed by Settings (popup dismiss/interaction or scrollable region).
    pub fn on_touch_down(&mut self, pointer_id: u32, dip_x: f32, dip_y: f32) -> bool {
        self.touch_vel_y = 0.0;
        let mut dismissed_popup = false;
        let target = if let Some(cp) = self.open_color_picker.as_ref() {
            let pop_rc = Self::color_picker_popup_rect(cp, self.last_snapshot.footer_rect.top);
            if theme::contains(pop_rc, dip_x, dip_y) {
                TouchPanTarget::DismissOnly
            } else {
                self.open_color_picker = None;
                dismissed_popup = true;
                match self.scrollable_target_at(dip_x, dip_y) {
                    TouchPanTarget::None => TouchPanTarget::DismissOnly,
                    scrollable => scrollable,
                }
            }
        } else if let Some(dd) = self.open_dropdown.as_ref() {
            let pop_rc = self.dropdown_popup_rect(dd);
            if theme::contains(pop_rc, dip_x, dip_y) {
                TouchPanTarget::Dropdown
            } else {
                self.open_dropdown = None;
                self.dd_scroll_hovered = false;
                self.dd_scroll_dragging = false;
                dismissed_popup = true;
                match self.scrollable_target_at(dip_x, dip_y) {
                    TouchPanTarget::None => TouchPanTarget::DismissOnly,
                    scrollable => scrollable,
                }
            }
        } else {
            self.scrollable_target_at(dip_x, dip_y)
        };
        if target == TouchPanTarget::None {
            self.touch_pan.active = false;
            self.touch_pan.dismissed_popup = false;
            return false;
        }
        self.touch_pan = SettingsTouchPan {
            active: true,
            pointer_id,
            target,
            start_x: dip_x,
            start_y: dip_y,
            last_y: dip_y,
            last_time: std::time::Instant::now(),
            dragging: false,
            dismissed_popup,
            dd_accum_dip: 0.0,
            vel_y: 0.0,
        };
        true
    }

    /// Updates an active touch/pen contact. Returns `true` once vertical pan dragging has engaged
    /// (past the 8 DIP tap-vs-drag threshold) and scrolled the view.
    pub fn on_touch_move(&mut self, pointer_id: u32, dip_x: f32, dip_y: f32) -> bool {
        if !self.touch_pan.active || self.touch_pan.pointer_id != pointer_id {
            return false;
        }
        if matches!(
            self.touch_pan.target,
            TouchPanTarget::None | TouchPanTarget::DismissOnly
        ) {
            return false;
        }
        let now = std::time::Instant::now();
        let dt = now
            .duration_since(self.touch_pan.last_time)
            .as_secs_f32()
            .clamp(0.004, 0.12);
        let dy = dip_y - self.touch_pan.last_y;
        self.touch_pan.last_y = dip_y;
        self.touch_pan.last_time = now;

        if !self.touch_pan.dragging {
            let total_dy = (dip_y - self.touch_pan.start_y).abs();
            let total_dx = (dip_x - self.touch_pan.start_x).abs();
            if total_dy >= 8.0 && total_dy >= total_dx * 0.75 {
                self.touch_pan.dragging = true;
                self.pressed_id = None;
                self.active_scrub = None;
            } else {
                return false;
            }
        }

        // Natural finger scroll: dragging finger upward (`dy < 0`) scrolls content downward (`+delta`).
        let scroll_delta = -dy;
        let inst_vel = (scroll_delta / dt).clamp(-2600.0, 2600.0);
        self.touch_pan.vel_y = self.touch_pan.vel_y * 0.55 + inst_vel * 0.45;
        self.apply_touch_pan_delta_for_target(self.touch_pan.target, scroll_delta);
        true
    }

    fn apply_touch_pan_delta_for_target(&mut self, target: TouchPanTarget, scroll_delta_dip: f32) {
        match target {
            TouchPanTarget::Content | TouchPanTarget::Nav => {
                if self.scroll_max > 0.5 {
                    self.scroll_target =
                        (self.scroll_target + scroll_delta_dip).clamp(0.0, self.scroll_max);
                    self.scroll_current = self.scroll_target;
                }
            }
            TouchPanTarget::Dropdown => {
                self.touch_pan.dd_accum_dip += scroll_delta_dip;
                const ROW_STEP: f32 = 28.0;
                let steps = (self.touch_pan.dd_accum_dip / ROW_STEP).trunc() as i32;
                if steps != 0 {
                    self.touch_pan.dd_accum_dip -= (steps as f32) * ROW_STEP;
                    if let Some(dd) = self.open_dropdown.as_mut() {
                        let vis = dd.options.len().clamp(1, OpenDropdown::MAX_VISIBLE);
                        let max_off = dd.options.len().saturating_sub(vis);
                        let next = (dd.scroll_offset as i32 + steps).clamp(0, max_off as i32);
                        dd.scroll_offset = next as usize;
                    }
                }
            }
            TouchPanTarget::None | TouchPanTarget::DismissOnly => {}
        }
    }

    /// Direct incremental pan helper for Win7 `WM_GESTURE` (`GID_PAN`) events.
    pub fn apply_gesture_pan(&mut self, dip_x: f32, dip_y: f32, delta_scroll_dip: f32) -> bool {
        if delta_scroll_dip.abs() < 0.01 {
            return false;
        }
        let target = if let Some(dd) = self.open_dropdown.as_ref() {
            let pop_rc = self.dropdown_popup_rect(dd);
            if theme::contains(pop_rc, dip_x, dip_y) {
                TouchPanTarget::Dropdown
            } else {
                TouchPanTarget::Content
            }
        } else {
            TouchPanTarget::Content
        };
        self.apply_touch_pan_delta_for_target(target, delta_scroll_dip);
        true
    }

    /// Completes a touch/pen contact. Returns `(was_drag, action)`:
    /// - If the finger moved `< 8 DIP` after dismissing an open popup, absorbs the tap cleanly so underlying controls are never accidentally toggled.
    /// - If the finger moved `< 8 DIP` normally, dispatches a crisp tap (`on_mouse_down` + `on_mouse_up`).
    /// - If the finger dragged `>= 8 DIP`, starts smooth inertial coasting (unless `reduced_motion`).
    pub fn on_touch_up(
        &mut self,
        pointer_id: u32,
        dip_x: f32,
        dip_y: f32,
        settings: &mut Settings,
        reduced_motion: bool,
    ) -> (bool, SettingsAction) {
        if !self.touch_pan.active || self.touch_pan.pointer_id != pointer_id {
            return (false, SettingsAction::None);
        }
        let was_drag = self.touch_pan.dragging;
        let dismissed_popup = self.touch_pan.dismissed_popup;
        let target = self.touch_pan.target;
        let vel = self.touch_pan.vel_y;
        self.touch_pan.active = false;
        self.touch_pan.dragging = false;
        self.touch_pan.dismissed_popup = false;

        if was_drag {
            if !reduced_motion && matches!(target, TouchPanTarget::Content | TouchPanTarget::Nav) && vel.abs() > 30.0 {
                self.touch_vel_y = vel.clamp(-2400.0, 2400.0);
            }
            return (true, SettingsAction::None);
        }
        if dismissed_popup {
            return (false, SettingsAction::None);
        }
        let act_down = self.on_mouse_down(dip_x, dip_y, settings, reduced_motion);
        let act_up = self.on_mouse_up(settings);
        let action = if !matches!(act_down, SettingsAction::None) {
            act_down
        } else {
            act_up
        };
        (false, action)
    }

    /// Cancels any active touch gesture cleanly (e.g. on `WM_POINTERCAPTURECHANGED`).
    pub fn on_touch_cancel(&mut self) {
        self.touch_pan.active = false;
        self.touch_pan.dragging = false;
        self.touch_pan.dismissed_popup = false;
        self.touch_vel_y = 0.0;
    }

    pub fn tick_animations(&mut self, dt: f32, reduced_motion: bool, _settings: &Settings) -> bool {
        let mut active = false;
        let alpha = if reduced_motion {
            1.0
        } else {
            (1.0 - (-16.0 * dt).exp()).clamp(0.05, 1.0)
        };

        // Smooth inertial coasting after a touch fling
        if !reduced_motion && self.touch_vel_y.abs() > 14.0 && self.scroll_max > 0.5 {
            let next = self.scroll_target + self.touch_vel_y * dt;
            if next <= 0.0 || next >= self.scroll_max {
                self.scroll_target = next.clamp(0.0, self.scroll_max);
                self.scroll_current = self.scroll_target;
                self.touch_vel_y = 0.0;
            } else {
                self.scroll_target = next;
                self.scroll_current = next;
                self.touch_vel_y *= (-5.5 * dt).exp();
                active = true;
            }
        } else if self.touch_vel_y.abs() > 0.0 {
            self.touch_vel_y = 0.0;
        }

        let sdiff = self.scroll_target - self.scroll_current;
        if sdiff.abs() > 0.35 {
            self.scroll_current += sdiff * alpha;
            active = true;
        } else {
            self.scroll_current = self.scroll_target;
        }

        if self.page_enter_t < 0.999 {
            if reduced_motion {
                self.page_enter_t = 1.0;
            } else {
                self.page_enter_t = (self.page_enter_t + dt * 6.5).min(1.0);
                active = true;
            }
        }

        if let Some(nav_rc) = self.last_snapshot.nav_item_rects.get(self.active_page) {
            let target_y = (nav_rc.top + nav_rc.bottom) * 0.5;
            if self.nav_pill_y < 0.0 || reduced_motion {
                self.nav_pill_y = target_y;
            } else if (target_y - self.nav_pill_y).abs() > 0.4 {
                self.nav_pill_y += (target_y - self.nav_pill_y) * alpha;
                active = true;
            } else {
                self.nav_pill_y = target_y;
            }
        }

        for row in &self.last_snapshot.rows {
            if let SettingRowKind::Toggle { id, checked, .. } = &row.kind {
                let target = if *checked { 1.0 } else { 0.0 };
                let cur = self.toggle_anim.entry(*id).or_insert(target);
                if reduced_motion || (target - *cur).abs() <= 0.01 {
                    *cur = target;
                } else {
                    *cur += (target - *cur) * (1.0 - (-20.0 * dt).exp()).clamp(0.08, 1.0);
                    active = true;
                }
            }
        }

        if self.saved_flash_t > 0.0 {
            self.saved_flash_t = (self.saved_flash_t - dt * 0.6).max(0.0);
            if self.saved_flash_t > 0.0 {
                active = true;
            }
        }

        active
    }

    pub fn build_rows_for_page(page: usize, s: &Settings) -> Vec<SettingRowKind> {
        Self::build_rows_for_page_ex(page, s, false)
    }

    pub fn build_rows_for_page_ex(
        page: usize,
        s: &Settings,
        seasonal_easter_egg_unlocked: bool,
    ) -> Vec<SettingRowKind> {
        let mut rows = Vec::new();
        match page {
            0 => {
                // Page 0: General (all 27 controls)
                let langs: Vec<String> = ["en", "zh-tw", "zh-hk", "zh-cn", "ja", "de"]
                    .iter()
                    .map(|c| crate::ui::i18n::Language::from_code(c).display_name().to_owned())
                    .collect();
                let lang_idx = match s.language.to_ascii_lowercase().as_str() {
                    "zh-tw" => 1,
                    "zh-hk" => 2,
                    "zh-cn" => 3,
                    "ja" => 4,
                    "de" => 5,
                    _ => 0,
                };
                rows.push(dropdown_row(
                    SettingId::Language,
                    t("settings.general.language"),
                    "",
                    langs,
                    lang_idx,
                    None,
                ));
                rows.push(dropdown_row(
                    SettingId::ConflictPolicy,
                    t("settings.general.policy"),
                    "",
                    vec![
                        t("policy.ask").to_owned(),
                        t("policy.overwrite").to_owned(),
                        t("policy.skip").to_owned(),
                        t("policy.rename").to_owned(),
                        t("policy.older_or_diff").to_owned(),
                    ],
                    match s.default_conflict_policy {
                        ConflictPolicy::Overwrite => 1,
                        ConflictPolicy::Skip => 2,
                        ConflictPolicy::Rename => 3,
                        ConflictPolicy::OverwriteIfOlderOrDiff => 4,
                        ConflictPolicy::Ask => 0,
                    },
                    None,
                ));
                let mode_opts = vec![
                    "Diff (No Overwrite)".to_owned(),
                    "Diff (Size/date)".to_owned(),
                    "Diff (Newer)".to_owned(),
                    "Copy (Overwrite all)".to_owned(),
                    "Sync (Size/date)".to_owned(),
                    "Move (Overwrite all)".to_owned(),
                    "Delete All".to_owned(),
                ];
                let mode_idx = mode_opts
                    .iter()
                    .position(|m| m.eq_ignore_ascii_case(&s.default_mode))
                    .unwrap_or(1);
                rows.push(dropdown_row(
                    SettingId::DefaultMode,
                    t("settings.mode.default"),
                    "",
                    mode_opts,
                    mode_idx,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::DecimalUnits,
                    t("settings.misc.decimal_units"),
                    "",
                    s.decimal_speed_units,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::ConfirmExecute,
                    t("settings.misc.confirm_execute"),
                    "",
                    s.confirm_before_execute,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::CtrlConfirm,
                    t("settings.misc.ctrl_confirm"),
                    "",
                    s.ctrl_execute_confirm,
                    None,
                ));
                rows.push(dropdown_row(
                    SettingId::SpeedDisplayMode,
                    t("settings.misc.speed_display"),
                    "",
                    vec![
                        t("settings.opt.total").to_owned(),
                        t("settings.opt.source").to_owned(),
                        t("settings.opt.destination").to_owned(),
                        format!("{} + {}", t("settings.opt.source"), t("settings.opt.destination")),
                    ],
                    (s.speed_display_mode as usize).min(3),
                    None,
                ));
                let span_idx = match s.info_update_span_ms {
                    0..=375 => 0,
                    376..=750 => 1,
                    _ => 2,
                };
                rows.push(dropdown_row(
                    SettingId::InfoUpdateSpan,
                    t("settings.misc.update_span"),
                    "",
                    vec!["250 ms".to_owned(), "500 ms".to_owned(), "1000 ms".to_owned()],
                    span_idx,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::BalloonNotify,
                    t("settings.misc.balloon_notify"),
                    "",
                    s.balloon_notify_finish_minimized,
                    None,
                ));
                rows.push(SettingRowKind::Section(
                    t("settings.misc.speed_checkboxes_title").to_owned(),
                ));
                rows.push(toggle_row(
                    SettingId::SpeedSrc,
                    t("settings.misc.speed_src_checkbox"),
                    "",
                    s.speed_src_enabled,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::SpeedDest,
                    t("settings.misc.speed_dest_checkbox"),
                    "",
                    s.speed_dest_enabled,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::SpeedBoth,
                    t("settings.misc.speed_both_checkbox"),
                    "",
                    s.speed_both_enabled,
                    None,
                ));
                rows.push(SettingRowKind::ActionButton {
                    id: SettingId::ReopenWelcome,
                    label: t("settings.general.welcome").to_owned(),
                    desc: String::new(),
                    button_text: t("settings.general.welcome").to_owned(),
                    accent: false,
                    disabled_reason: None,
                });
                rows.push(SettingRowKind::TextWithBrowse {
                    id: SettingId::DefaultDestDir,
                    browse_id: SettingId::DefaultDestBrowse,
                    label: tf("settings.default_dest_dir").to_owned(),
                    desc: String::new(),
                    value: s.default_destination_dir.clone(),
                    browse_text: t("ui.browse").to_owned(),
                });
                rows.push(toggle_row(
                    SettingId::QueueWhenBusy,
                    tf("settings.queue_when_busy"),
                    "",
                    s.queue_when_busy,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::UseWindowsIcons,
                    tf("settings.use_windows_file_icons"),
                    "",
                    s.use_windows_file_icons,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::ArrivalEffect,
                    tf("settings.show_transfer_arrival_effect"),
                    "",
                    s.show_transfer_arrival_effect,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::AutoExpandGraph,
                    tf("settings.auto_expand_speed_graph"),
                    "",
                    s.auto_expand_speed_graph,
                    None,
                ));
                rows.push(dropdown_row(
                    SettingId::RenderMode,
                    t("settings.render_mode"),
                    "",
                    vec![
                        t("settings.render_mode_hybrid").to_owned(),
                        t("settings.render_mode_cpu").to_owned(),
                        t("settings.render_mode_gpu").to_owned(),
                    ],
                    match s.render_mode.as_str() {
                        "cpu" => 1,
                        "gpu" => 2,
                        _ => 0,
                    },
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::DeveloperMode,
                    t("settings.developer_mode"),
                    "",
                    s.developer_mode,
                    None,
                ));
                rows.push(SettingRowKind::Section(
                    t("settings.shortcuts.heading").to_owned(),
                ));
                rows.push(text_row(
                    SettingId::ShortcutNewTransfer,
                    t("shortcuts.new_transfer"),
                    "",
                    s.shortcut_new_transfer.clone(),
                    None,
                ));
                rows.push(text_row(
                    SettingId::ShortcutOpenSettings,
                    t("shortcuts.open_settings"),
                    "",
                    s.shortcut_open_settings.clone(),
                    None,
                ));
                rows.push(text_row(
                    SettingId::ShortcutToggleConsole,
                    t("shortcuts.toggle_console"),
                    "",
                    s.shortcut_toggle_console.clone(),
                    None,
                ));
                rows.push(text_row(
                    SettingId::ShortcutToggleGraph,
                    t("shortcuts.toggle_graph"),
                    "",
                    s.shortcut_toggle_graph.clone(),
                    None,
                ));
                rows.push(text_row(
                    SettingId::ShortcutEditPath,
                    t("shortcuts.edit_path"),
                    "",
                    s.shortcut_edit_path.clone(),
                    None,
                ));
                rows.push(SettingRowKind::ActionButton {
                    id: SettingId::ShortcutReset,
                    label: t("settings.shortcuts.reset").to_owned(),
                    desc: String::new(),
                    button_text: t("settings.shortcuts.reset").to_owned(),
                    accent: false,
                    disabled_reason: None,
                });
                rows.push(SettingRowKind::Section(
                    t("settings.shortcuts.global_heading").to_owned(),
                ));
                rows.push(toggle_row(
                    SettingId::GlobalHotkeyEnabled,
                    t("settings.shortcuts.global_enable"),
                    "",
                    s.global_hotkey_enabled,
                    None,
                ));
                rows.push(text_row(
                    SettingId::GlobalHotkey,
                    t("settings.shortcuts.global_chord"),
                    "",
                    s.global_hotkey.clone(),
                    None,
                ));
                rows.push(SettingRowKind::Section(
                    t("settings.backup.heading").to_owned(),
                ));
                rows.push(SettingRowKind::ActionButton {
                    id: SettingId::SettingsExport,
                    label: t("settings.backup.export").to_owned(),
                    desc: String::new(),
                    button_text: t("settings.backup.export").to_owned(),
                    accent: false,
                    disabled_reason: None,
                });
                rows.push(SettingRowKind::ActionButton {
                    id: SettingId::SettingsImport,
                    label: t("settings.backup.import").to_owned(),
                    desc: String::new(),
                    button_text: t("settings.backup.import").to_owned(),
                    accent: false,
                    disabled_reason: None,
                });
                rows.push(SettingRowKind::ActionButton {
                    id: SettingId::SettingsResetAll,
                    label: t("settings.backup.reset").to_owned(),
                    desc: String::new(),
                    button_text: t("settings.backup.reset").to_owned(),
                    accent: false,
                    disabled_reason: None,
                });
            }
            1 => {
                // Page 1: Transfer (all 29 controls + descriptions)
                rows.push(SettingRowKind::Section(
                    t("settings.preset.label").to_owned(),
                ));
                rows.push(SettingRowKind::PresetGrid {
                    active: TransferPreset::detect(s),
                });
                rows.push(toggle_row(
                    SettingId::DiskAwareQueue,
                    t("settings.transfer.disk_aware_queue"),
                    t("settings.desc.disk_aware_queue"),
                    s.disk_aware_queue,
                    None,
                ));
                rows.push(combo_row(
                    SettingId::Workers,
                    t("settings.general.workers"),
                    t("settings.desc.workers"),
                    s.workers.to_string(),
                    &["0 (Auto)", "1", "2", "4", "8", "16", "24", "32"],
                    None,
                ));
                rows.push(combo_row(
                    SettingId::BufferMiB,
                    t("settings.general.buffer"),
                    t("settings.desc.buffer"),
                    (s.buffer_bytes / (1024 * 1024)).max(1).to_string(),
                    &["4", "16", "32", "64", "128", "256", "512"],
                    None,
                ));
                rows.push(combo_row(
                    SettingId::SmallFileKiB,
                    t("settings.general.small_file"),
                    t("settings.desc.small_file"),
                    (s.small_file_bytes / 1024).to_string(),
                    &["64", "128", "256", "512", "1024", "2048"],
                    None,
                ));
                rows.push(combo_row(
                    SettingId::IoUnitMiB,
                    t("settings.io.unit_mb"),
                    t("settings.desc.io_unit"),
                    s.io_unit_mb.to_string(),
                    &["1", "2", "4", "8", "16", "32"],
                    None,
                ));
                rows.push(combo_row(
                    SettingId::OverlapIo,
                    t("settings.io.overlap_num"),
                    t("settings.desc.overlap_num"),
                    s.overlap_io_num.to_string(),
                    &["1", "2", "4", "8", "16", "32"],
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::NoOverlapRemovable,
                    t("settings.io.no_overlap_removable"),
                    t("settings.desc.no_overlap_removable"),
                    s.no_overlap_removable,
                    None,
                ));
                rows.push(combo_row(
                    SettingId::RetryCount,
                    t("settings.transfer.retry"),
                    t("settings.desc.retry"),
                    s.retry_count.to_string(),
                    &["0", "1", "3", "5", "10"],
                    None,
                ));
                rows.push(combo_row(
                    SettingId::AutoRetryTransientCount,
                    t("settings.engine.auto_retry"),
                    "",
                    s.auto_retry_transient_count.to_string(),
                    &["0", "1", "2", "3", "5", "8", "10"],
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::PreventSleepDuringTransfer,
                    t("settings.power.prevent_sleep"),
                    "",
                    s.prevent_sleep_during_transfer,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::EcoThrottleOnBattery,
                    t("settings.power.eco_battery"),
                    "",
                    s.eco_throttle_on_battery,
                    None,
                ));
                rows.push(combo_row(
                    SettingId::NetworkTimeout,
                    t("settings.transfer.timeout"),
                    "",
                    (s.network_timeout_ms / 1000).to_string(),
                    &["5", "10", "15", "30", "60", "120", "300"],
                    Some(t("settings.inert.network_timeout").to_owned()),
                ));
                rows.push(toggle_row(
                    SettingId::DirectIo,
                    t("settings.perf.direct_io"),
                    t("settings.desc.direct_io"),
                    s.direct_io_enabled,
                    None,
                ));
                rows.push(combo_row(
                    SettingId::DirectIoThreshold,
                    t("settings.perf.direct_io_thresh"),
                    t("settings.desc.direct_io_thresh"),
                    (s.direct_io_threshold_bytes / (1024 * 1024)).to_string(),
                    &["4", "8", "16", "32", "64", "128"],
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::WriteThrough,
                    t("settings.perf.write_through"),
                    t("settings.desc.write_through"),
                    s.write_through,
                    None,
                ));
                rows.push(combo_row(
                    SettingId::SpeedLimit,
                    t("settings.perf.speed_limit"),
                    t("settings.desc.speed_limit"),
                    (s.speed_limit_bytes_per_sec / 1_000_000).to_string(),
                    &["0 (Unlimited)", "10", "25", "50", "100", "250", "500"],
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::LowIo,
                    t("settings.perf.low_io"),
                    t("settings.desc.low_io"),
                    s.low_io,
                    None,
                ));
                rows.push(dropdown_row(
                    SettingId::CpuAffinity,
                    t("settings.cpu.affinity"),
                    t("settings.desc.cpu_affinity"),
                    vec![
                        "none".to_owned(),
                        "one".to_owned(),
                        "separate".to_owned(),
                    ],
                    match s.cpu_affinity.as_str() {
                        "one" => 1,
                        "separate" => 2,
                        _ => 0,
                    },
                    None,
                ));
                rows.push(SettingRowKind::Section(
                    t("settings.transfer.verify").to_owned(),
                ));
                rows.push(toggle_row(
                    SettingId::VerifyAfterCopy,
                    t("settings.transfer.verify"),
                    t("settings.desc.verify"),
                    s.verify_by_default,
                    None,
                ));
                rows.push(dropdown_row(
                    SettingId::HashAlgo,
                    t("settings.verify.hash_algo"),
                    t("settings.desc.hash_algo"),
                    vec![
                        "XXH64".to_owned(),
                        "SHA-256".to_owned(),
                        "SHA-512".to_owned(),
                        "MD5".to_owned(),
                        "SHA-1".to_owned(),
                    ],
                    match s.hash_algo.as_str() {
                        "sha256" => 1,
                        "sha512" => 2,
                        "md5" => 3,
                        "sha1" => 4,
                        _ => 0,
                    },
                    None,
                ));
                rows.push(dropdown_row(
                    SettingId::VerifyPerfect,
                    t("settings.verify.mode"),
                    "",
                    vec![
                        t("settings.opt.verify_stream").to_owned(),
                        t("settings.opt.verify_perfect").to_owned(),
                    ],
                    usize::from(s.verify_perfect),
                    if s.verify_by_default {
                        None
                    } else {
                        Some(t("settings.dep.need_verify").to_owned())
                    },
                ));
                rows.push(dropdown_row(
                    SettingId::AtVerifyError,
                    t("settings.verify.action_label"),
                    "",
                    vec![
                        "rename".to_owned(),
                        "delete".to_owned(),
                        "timestamp1980".to_owned(),
                        "none".to_owned(),
                    ],
                    match s.at_verify_error.as_str() {
                        "delete" => 1,
                        "timestamp1980" => 2,
                        "none" => 3,
                        _ => 0,
                    },
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::Timestamp1980,
                    t("settings.verify.timestamp_1980"),
                    "",
                    s.timestamp_1980_until_verified,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::Resume1980,
                    t("settings.verify.resume_1980"),
                    "",
                    s.resume_1980,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::AddVerifyInfo,
                    t("settings.verify.add_verify_info"),
                    "",
                    s.add_verify_info,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::LogSrcHash,
                    t("settings.verify.log_src_hash"),
                    "",
                    s.log_src_hash,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::RateIncludesVerify,
                    t("settings.verify.rate_includes_verify"),
                    "",
                    s.rate_includes_verify,
                    None,
                ));
                rows.push(text_row(
                    SettingId::TimestampTolerance,
                    t("settings.copy.tolerance"),
                    "",
                    s.timestamp_tolerance_ms.to_string(),
                    None,
                ));
                rows.push(dropdown_row(
                    SettingId::DstMode,
                    t("settings.copy.dst_mode"),
                    "",
                    vec![
                        t("settings.opt.ts_disallow").to_owned(),
                        t("settings.opt.ts_fat").to_owned(),
                        t("settings.opt.ts_always").to_owned(),
                    ],
                    (s.dst_mode as usize).min(2),
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::DstGrace,
                    t("settings.copy.dst_grace"),
                    "",
                    s.dst_grace,
                    None,
                ));
            }
            2 => {
                // Page 2: Filters (all 11 controls + 2 quick-chip rows)
                rows.push(text_row(
                    SettingId::IncludeFilter,
                    t("settings.filter.include_files"),
                    "",
                    s.filter_include_files.clone(),
                    None,
                ));
                rows.push(SettingRowKind::ChipRow {
                    chips: vec![
                        (SettingId::FilterFmtAll, tf("settings.filter.chip.all").to_owned()),
                        (SettingId::FilterFmtImages, tf("settings.filter.chip.images").to_owned()),
                        (SettingId::FilterFmtVideo, tf("settings.filter.chip.video").to_owned()),
                        (SettingId::FilterFmtAudio, tf("settings.filter.chip.audio").to_owned()),
                        (SettingId::FilterFmtDocs, tf("settings.filter.chip.docs").to_owned()),
                        (SettingId::FilterFmtArchive, tf("settings.filter.chip.archive").to_owned()),
                    ],
                });
                rows.push(SettingRowKind::TextWithBrowse {
                    id: SettingId::ExcludeFiles,
                    browse_id: SettingId::ExcludeFilesBrowse,
                    label: t("settings.filter.exclude_files").to_owned(),
                    desc: String::new(),
                    value: s.filter_exclude_files.clone(),
                    browse_text: t("ui.browse").to_owned(),
                });
                rows.push(SettingRowKind::TextWithBrowse {
                    id: SettingId::ExcludeFolders,
                    browse_id: SettingId::ExcludeFoldersBrowse,
                    label: t("settings.filter.exclude_folders").to_owned(),
                    desc: String::new(),
                    value: s.filter_exclude_folders.clone(),
                    browse_text: t("ui.browse").to_owned(),
                });
                rows.push(combo_row(
                    SettingId::MinSize,
                    t("settings.filter.min_size"),
                    "",
                    (s.filter_min_size_bytes / 1024).to_string(),
                    &["0", "1", "10", "100", "1024", "10240"],
                    None,
                ));
                rows.push(combo_row(
                    SettingId::MaxSize,
                    t("settings.filter.max_size"),
                    "",
                    (s.filter_max_size_bytes / (1024 * 1024)).to_string(),
                    &["0", "10", "100", "500", "1024", "4096", "10240"],
                    None,
                ));
                rows.push(SettingRowKind::DatePickerButton {
                    id: SettingId::FilterFromDate,
                    label: t("settings.filter.from_date").to_owned(),
                    desc: String::new(),
                    value: if s.filter_from_date.is_empty() {
                        tf("settings.filter.date_unset").to_owned()
                    } else {
                        s.filter_from_date.clone()
                    },
                });
                rows.push(SettingRowKind::DatePickerButton {
                    id: SettingId::FilterToDate,
                    label: t("settings.filter.to_date").to_owned(),
                    desc: String::new(),
                    value: if s.filter_to_date.is_empty() {
                        tf("settings.filter.date_unset").to_owned()
                    } else {
                        s.filter_to_date.clone()
                    },
                });
                rows.push(SettingRowKind::ChipRow {
                    chips: vec![
                        (SettingId::FilterDateToday, tf("picker.today").to_owned()),
                        (SettingId::FilterDate7d, tf("settings.filter.chip.last_7d").to_owned()),
                        (SettingId::FilterDate30d, tf("settings.filter.chip.last_30d").to_owned()),
                        (SettingId::FilterDateYear, tf("settings.filter.chip.this_year").to_owned()),
                        (SettingId::FilterDateClear, tf("picker.clear_date").to_owned()),
                    ],
                });
                rows.push(toggle_row(
                    SettingId::SkipEmptyDirs,
                    t("settings.filter.skip_empty_dirs"),
                    "",
                    s.skip_empty_dirs,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::DeleteDirsWithFilter,
                    t("settings.del.dirs_with_filter"),
                    "",
                    s.delete_dirs_with_filter,
                    Some(t("settings.inert.delete_dirs_filter").to_owned()),
                ));
            }
            3 => {
                // Page 3: Filesystem (all 12 controls)
                rows.push(toggle_row(
                    SettingId::PreserveTimestamps,
                    t("settings.transfer.timestamps"),
                    "",
                    s.preserve_timestamps,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::PreserveAttributes,
                    t("settings.transfer.attributes"),
                    "",
                    s.preserve_attributes,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::ForceReadOnly,
                    t("settings.fs.force_readonly"),
                    "",
                    s.force_overwrite_readonly,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::PreserveAltStream,
                    t("settings.fs.preserve_ads"),
                    "",
                    s.preserve_ads,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::PreserveAcl,
                    t("settings.advanced.acl"),
                    "",
                    s.preserve_acl,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::PreserveOwner,
                    t("settings.advanced.owner"),
                    "",
                    s.preserve_owner,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::PreallocateSpace,
                    t("settings.perf.preallocate"),
                    "",
                    s.preallocate_space,
                    None,
                ));
                rows.push(dropdown_row(
                    SettingId::SymlinkPolicy,
                    t("settings.fs.symlinks"),
                    "",
                    vec![
                        t("settings.fs.symlink_skip").to_owned(),
                        t("settings.fs.symlink_link").to_owned(),
                        t("settings.fs.symlink_follow").to_owned(),
                    ],
                    match s.symlink_policy {
                        SymlinkPolicy::Skip => 0,
                        SymlinkPolicy::CopyAsLink => 1,
                        SymlinkPolicy::Follow => 2,
                    },
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::PreserveHardlinks,
                    t("settings.copy.reproduce_hardlink"),
                    "",
                    s.reproduce_hardlink,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::SharedOpenDest,
                    t("settings.copy.shared_open"),
                    "",
                    s.shared_open_dest,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::WipeAndDelete,
                    t("settings.fs.wipe_and_delete"),
                    "",
                    s.wipe_and_delete,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::NsaWipe,
                    t("settings.del.nsa_wipe"),
                    "",
                    s.nsa_wipe,
                    None,
                ));
            }
            4 => {
                // Page 4: Behavior (Startup & Everyday Ergonomics + Automation)
                rows.push(SettingRowKind::Section(
                    t("settings.behavior.startup_heading").to_owned(),
                ));
                rows.push(toggle_row(
                    SettingId::StartWithWindows,
                    t("settings.behavior.start_with_windows"),
                    "",
                    s.start_with_windows,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::StartMinimizedToTray,
                    t("settings.behavior.start_minimized_to_tray"),
                    "",
                    s.start_minimized_to_tray,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::SingleClickTrayToggle,
                    t("settings.behavior.single_click_tray"),
                    "",
                    s.single_click_tray_toggle,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::ConfirmExitDuringTransfer,
                    t("settings.behavior.confirm_exit_transfer"),
                    "",
                    s.confirm_exit_during_transfer,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::OpenDestOnComplete,
                    t("settings.behavior.open_dest_on_complete"),
                    "",
                    s.open_dest_on_complete,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::AutoClearCompleted,
                    t("settings.behavior.auto_clear_completed"),
                    "",
                    s.auto_clear_completed,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::RememberLastTab,
                    t("settings.behavior.remember_last_tab"),
                    "",
                    s.remember_last_tab,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::ClipboardQuickPastePrompt,
                    t("settings.behavior.clipboard_quick_paste"),
                    "",
                    s.clipboard_quick_paste_prompt,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::MinimizeToTray,
                    t("settings.behavior.minimize"),
                    "",
                    s.minimize_to_tray,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::CloseToTray,
                    t("settings.behavior.close_to_tray"),
                    "",
                    s.close_to_tray,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::ShowNotifications,
                    t("settings.behavior.notifications"),
                    "",
                    s.show_notifications,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::PlaySounds,
                    t("settings.behavior.completion_sound"),
                    "",
                    s.play_sounds,
                    None,
                ));
                rows.push(dropdown_row(
                    SettingId::OnCompletion,
                    t("settings.auto.on_complete"),
                    "",
                    vec![
                        t("settings.opt.none").to_owned(),
                        t("settings.opt.notify").to_owned(),
                        t("settings.opt.run_command").to_owned(),
                        t("settings.opt.sleep").to_owned(),
                        t("settings.opt.shutdown").to_owned(),
                    ],
                    match s.on_completion {
                        CompletionAction::None => 0,
                        CompletionAction::Notify => 1,
                        CompletionAction::RunCommand => 2,
                        CompletionAction::Sleep => 3,
                        CompletionAction::Shutdown => 4,
                    },
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::ConfirmMove,
                    t("settings.auto.confirm_move"),
                    "",
                    s.confirm_on_move,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::ConfirmSyncDelete,
                    t("settings.auto.confirm_delete"),
                    "",
                    s.confirm_on_sync_delete,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::SerialMove,
                    t("settings.behavior.serial_move"),
                    "",
                    s.serial_move,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::MoveSizeDate,
                    t("settings.move.size_date"),
                    "",
                    s.move_size_date,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::MoveVerify,
                    t("settings.move.move_verify"),
                    "",
                    s.move_verify,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::SyncDeleteFirst,
                    t("settings.behavior.sync_delete_first"),
                    "",
                    s.sync_delete_first,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::ModifiedNameSameDir,
                    t("settings.copy.modified_name"),
                    "",
                    s.modified_name_same_dir,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::PreventSleep,
                    t("settings.behavior.prevent_sleep"),
                    "",
                    s.prevent_sleep,
                    None,
                ));
                rows.push(text_row(
                    SettingId::PostCommand,
                    t("settings.auto.post_command"),
                    "",
                    s.post_command.clone(),
                    None,
                ));
                rows.push(text_row(
                    SettingId::WebhookUrl,
                    t("settings.auto.webhook_url"),
                    "",
                    s.webhook_url.clone(),
                    None,
                ));
                rows.push(SettingRowKind::ActionButton {
                    id: SettingId::WebhookTest,
                    label: t("settings.auto.webhook_test").to_owned(),
                    desc: String::new(),
                    button_text: t("settings.auto.webhook_test").to_owned(),
                    accent: false,
                    disabled_reason: None,
                });
            }
            5 => {
                // Page 5: Integration (all 19 controls — exact 1:1 with screenshot!)
                rows.push(toggle_row(
                    SettingId::ShellEnable,
                    t("settings.shell.enable"),
                    t("settings.shell.for_current_user"),
                    s.shell_enabled,
                    None,
                ));
                rows.push(SettingRowKind::ActionButton {
                    id: SettingId::ShellElevate,
                    label: t("settings.shell.elevate").to_owned(),
                    desc: t("settings.shell.for_current_user").to_owned(),
                    button_text: t("settings.shell.elevate").to_owned(),
                    accent: false,
                    disabled_reason: None,
                });
                rows.push(SettingRowKind::InfoBanner {
                    text: t("settings.shell.for_current_user").to_owned(),
                    is_warning: false,
                });
                rows.push(SettingRowKind::Section(
                    t("settings.shell.right_click_menu").to_owned(),
                ));
                rows.push(toggle_row(
                    SettingId::ShellRcCopy,
                    t("settings.shell.rc_copy"),
                    "",
                    s.shell_right_click_copy,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::ShellRcDelete,
                    t("settings.shell.rc_delete"),
                    "",
                    s.shell_right_click_delete,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::ShellRcPaste,
                    t("settings.shell.rc_paste"),
                    "",
                    s.shell_right_click_paste,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::ShellSubMenu,
                    t("settings.shell.sub_menu"),
                    "",
                    s.shell_sub_menu,
                    None,
                ));
                rows.push(SettingRowKind::Section(
                    t("settings.shell.drag_drop_menu").to_owned(),
                ));
                rows.push(toggle_row(
                    SettingId::ShellDdCopy,
                    t("settings.shell.dd_copy"),
                    "",
                    s.shell_dd_copy,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::ShellDdMove,
                    t("settings.shell.dd_move"),
                    "",
                    s.shell_dd_move,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::ShellDdSubMenu,
                    t("settings.shell.dd_sub_menu"),
                    "",
                    s.shell_dd_sub_menu,
                    None,
                ));
                let dll_installed = crate::platform::shell::right_drag_installed();
                rows.push(SettingRowKind::Section(
                    if dll_installed {
                        t("settings.shell.dll_installed")
                    } else {
                        t("settings.shell.dll_unavailable")
                    }.to_owned(),
                ));
                rows.push(toggle_row(
                    SettingId::ShellHookDefaultDd,
                    t("settings.shell.hook_default_dd"),
                    "",
                    s.shell_hook_default_dd,
                    if dll_installed {
                        None
                    } else {
                        Some(t("settings.inert.hook_default_dd").to_owned())
                    },
                ));
                rows.push(toggle_row(
                    SettingId::ShellDdConfirmEveryTime,
                    t("settings.shell.dd_confirm_every_time"),
                    "",
                    s.shell_dd_confirm_every_time,
                    None,
                ));
                rows.push(SettingRowKind::Section(
                    t("settings.shell.options_group").to_owned(),
                ));
                let smodes = vec![
                    "Diff (No Overwrite)".to_owned(),
                    "Diff (Size/date)".to_owned(),
                    "Diff (Newer)".to_owned(),
                    "Copy (Overwrite all)".to_owned(),
                    "Sync (Size/date)".to_owned(),
                ];
                let smode_idx = smodes
                    .iter()
                    .position(|m| m.eq_ignore_ascii_case(&s.shell_copy_mode))
                    .unwrap_or(1);
                rows.push(dropdown_row(
                    SettingId::ShellCopyMode,
                    t("settings.shell.copy_mode"),
                    "",
                    smodes,
                    smode_idx,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::ShellAutoClose,
                    t("settings.shell.auto_close"),
                    "",
                    s.shell_auto_close,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::ShellNoConfirmDel,
                    t("settings.shell.no_confirm_del"),
                    "",
                    s.shell_no_confirm_del,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::ShellNoConfirmOps,
                    t("settings.shell.no_confirm_ops"),
                    "",
                    s.shell_no_confirm_ops,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::ShellNoTopWin11,
                    t("settings.shell.no_top_win11"),
                    "",
                    s.shell_no_top_win11,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::ShellMoveNoOverwrite,
                    t("settings.shell.move_no_overwrite"),
                    "",
                    s.shell_move_no_overwrite,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::ShellRunInTasktray,
                    t("settings.shell.run_in_tasktray"),
                    "",
                    s.shell_run_in_tasktray,
                    None,
                ));
                rows.push(SettingRowKind::ActionButton {
                    id: SettingId::ShellInstall,
                    label: t("settings.integration.explorer").to_owned(),
                    desc: t("settings.integration.desc").to_owned(),
                    button_text: t("settings.integration.install").to_owned(),
                    accent: true,
                    disabled_reason: None,
                });
                rows.push(SettingRowKind::ActionButton {
                    id: SettingId::ShellUninstall,
                    label: t("settings.integration.uninstall").to_owned(),
                    desc: String::new(),
                    button_text: t("settings.integration.uninstall").to_owned(),
                    accent: false,
                    disabled_reason: None,
                });
            }
            6 => {
                // Page 6: Advanced (all 19+ controls)
                rows.push(combo_row(
                    SettingId::MaxProcs,
                    t("settings.parallel.max_procs"),
                    "",
                    s.max_procs.to_string(),
                    &["1", "2", "3", "5", "8", "16"],
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::NoWaitProcs,
                    t("settings.parallel.no_wait_procs"),
                    "",
                    s.no_wait_procs,
                    None,
                ));
                rows.push(SettingRowKind::TextWithBrowse {
                    id: SettingId::LogPath,
                    browse_id: SettingId::LogPathBrowse,
                    label: t("settings.advanced.log_path").to_owned(),
                    desc: String::new(),
                    value: s.log_path.clone(),
                    browse_text: t("ui.browse").to_owned(),
                });
                rows.push(SettingRowKind::ActionButton {
                    id: SettingId::OpenLogDir,
                    label: t("settings.log.open_dir").to_owned(),
                    desc: String::new(),
                    button_text: t("settings.log.open_dir").to_owned(),
                    accent: false,
                    disabled_reason: None,
                });
                rows.push(dropdown_row(
                    SettingId::LogVerbosity,
                    t("settings.advanced.verbosity"),
                    "",
                    vec!["0 (Normal)".to_owned(), "1 (Detailed)".to_owned(), "2 (Debug)".to_owned()],
                    (s.log_verbosity.clamp(0, 2)) as usize,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::AutoSaveLog,
                    t("settings.log.file_log"),
                    "",
                    s.file_log_enabled,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::ErrorLog,
                    t("settings.log.error_log"),
                    "",
                    s.error_log_enabled,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::LogAclErrors,
                    t("settings.log.acl_errors"),
                    "",
                    s.log_acl_errors,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::LogAdsErrors,
                    t("settings.log.ads_errors"),
                    "",
                    s.log_ads_errors,
                    None,
                ));
                rows.push(combo_row(
                    SettingId::HistoryCount,
                    t("settings.log.history_count"),
                    "",
                    s.history_count.to_string(),
                    &["0", "5", "10", "20", "30", "50"],
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::AlwaysOnTop,
                    t("settings.adv.always_on_top"),
                    "",
                    s.always_on_top,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::NonStop,
                    t("settings.adv.non_stop"),
                    "",
                    s.non_stop,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::EstimateMode,
                    t("settings.adv.estimate"),
                    "",
                    s.estimate_mode,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::DefenderBypass,
                    t("settings.adv.defender"),
                    "",
                    s.defender_bypass,
                    None,
                ));
                rows.push(toggle_row(SettingId::EnhancedMedia,
                    t("storage.optical"), "", s.enhanced_media, None));
                rows.push(dropdown_row(SettingId::CloudPolicy, t("storage.placeholder"), "",
                    vec![t("storage.hydrate").into(), t("storage.skip").into(), t("storage.fail").into()],
                    match s.cloud_placeholder_policy {
                        crate::core::types::CloudPlaceholderPolicy::Hydrate => 0,
                        crate::core::types::CloudPlaceholderPolicy::Skip => 1,
                        crate::core::types::CloudPlaceholderPolicy::Fail => 2,
                    }, None));
                rows.push(toggle_row(
                    SettingId::LargeFetch,
                    t("settings.adv.large_fetch"),
                    "",
                    s.large_fetch,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::AutoCheckUpdates,
                    t("settings.updates.auto"),
                    "",
                    s.check_for_updates,
                    None,
                ));
                rows.push(text_row(
                    SettingId::UpdateFeedUrl,
                    "Update Feed URL",
                    "",
                    s.update_feed_url.clone(),
                    None,
                ));
                rows.push(dropdown_row(
                    SettingId::HddMode,
                    t("settings.adv.hdd_mode"),
                    t("settings.desc.hdd_mode"),
                    vec![
                        t("settings.drive.hdd_auto").to_owned(),
                        t("settings.drive.hdd_same").to_owned(),
                        t("settings.drive.hdd_diff").to_owned(),
                    ],
                    match s.hdd_mode.as_str() {
                        "same_hdd" => 1,
                        "diff_hdd" => 2,
                        _ => 0,
                    },
                    None,
                ));
                rows.push(SettingRowKind::DrivePickerCard {
                    hint: t("settings.drive.pick_hint").to_owned(),
                    drives: Vec::new(),
                    btn_labels: [
                        t("settings.drive.add_parallel").to_owned(),
                        t("settings.drive.add_group").to_owned(),
                        t("settings.drive.refresh").to_owned(),
                    ],
                });
                rows.push(text_row(
                    SettingId::ParallelDrives,
                    t("settings.drive.parallel_drives"),
                    "",
                    s.parallel_drives.clone(),
                    None,
                ));
                rows.push(text_row(
                    SettingId::DriveGroups,
                    t("settings.drive.drive_groups"),
                    "",
                    s.drive_groups.clone(),
                    None,
                ));
                rows.push(dropdown_row(
                    SettingId::UncPolicy,
                    t("settings.drive.unc_policy"),
                    t("settings.desc.unc_policy"),
                    vec![
                        t("settings.drive.unc_share").to_owned(),
                        t("settings.drive.unc_server").to_owned(),
                        t("settings.drive.unc_all").to_owned(),
                    ],
                    (s.unc_policy as usize).min(2),
                    None,
                ));
                rows.push(SettingRowKind::ActionButton {
                    id: SettingId::OpenLegacyAdvanced,
                    label: t("settings.tab.advanced").to_owned(),
                    desc: tf("settings.page.advanced.desc").to_owned(),
                    button_text: t("settings.title").to_owned(),
                    accent: false,
                    disabled_reason: None,
                });
            }
            7 => {
                // Page 7: Appearance & Font (all 5 controls)
                rows.push(dropdown_row(
                    SettingId::ThemeMode,
                    t("settings.font.theme"),
                    "",
                    vec![
                        t("settings.font.theme_system").to_owned(),
                        t("settings.font.theme_light").to_owned(),
                        t("settings.font.theme_dark").to_owned(),
                    ],
                    match s.theme_mode.as_str() {
                        "light" => 1,
                        "dark" => 2,
                        _ => 0,
                    },
                    None,
                ));
                rows.push(dropdown_row(
                    SettingId::BackdropMaterial,
                    t("settings.appearance.backdrop_material"),
                    t("settings.desc.backdrop_material"),
                    vec![
                        t("settings.material.liquid").to_owned(),
                        "Mica (Windows 11)".to_owned(),
                        "Mica Alt (Windows 11)".to_owned(),
                        t("settings.material.acrylic").to_owned(),
                        t("settings.material.solid").to_owned(),
                    ],
                    match s.backdrop_material.as_str() {
                        "mica" => 1,
                        "mica_alt" => 2,
                        "acrylic" => 3,
                        "solid" => 4,
                        _ => 0,
                    },
                    None,
                ));
                let is_liquid = s.backdrop_material == "liquid_glass";
                let is_acrylic = s.backdrop_material == "acrylic";
                let is_sys_backdrop = matches!(
                    s.backdrop_material.as_str(),
                    "mica" | "mica_alt" | "acrylic"
                );
                if is_liquid || is_acrylic {
                    rows.push(SettingRowKind::Slider {
                        id: SettingId::GlassBlur,
                        label: t("settings.appearance.glass_blur").to_owned(),
                        desc: t("settings.desc.glass_blur").to_owned(),
                        value: s.glass_blur.clamp(0.0, 1.0),
                    });
                }
                if is_liquid || is_sys_backdrop {
                    rows.push(SettingRowKind::Slider {
                        id: SettingId::GlassTint,
                        label: t("settings.appearance.glass_tint").to_owned(),
                        desc: t("settings.desc.glass_tint").to_owned(),
                        value: s.glass_tint.clamp(0.0, 1.0),
                    });
                }
                if is_liquid {
                    rows.push(SettingRowKind::Slider {
                        id: SettingId::GlassRefraction,
                        label: t("settings.appearance.glass_refraction").to_owned(),
                        desc: t("settings.desc.glass_refraction").to_owned(),
                        value: s.glass_refraction.clamp(0.0, 1.0),
                    });
                    rows.push(SettingRowKind::Slider {
                        id: SettingId::GlassSaturation,
                        label: t("settings.appearance.glass_saturation").to_owned(),
                        desc: t("settings.desc.glass_saturation").to_owned(),
                        value: s.glass_saturation.clamp(0.0, 1.0),
                    });
                }
                if is_liquid || is_sys_backdrop {
                    rows.push(SettingRowKind::Slider {
                        id: SettingId::GlassSurfaceOpacity,
                        label: t("settings.appearance.glass_surface_opacity").to_owned(),
                        desc: t("settings.desc.glass_surface_opacity").to_owned(),
                        value: s.glass_surface_opacity.clamp(0.0, 1.0),
                    });
                }
                if is_liquid {
                    rows.push(toggle_row(
                        SettingId::GlassFreezeUnfocused,
                        t("settings.appearance.glass_freeze_unfocused"),
                        t("settings.desc.glass_freeze_unfocused"),
                        s.glass_freeze_unfocused,
                        None,
                    ));
                }
                if is_liquid || is_sys_backdrop {
                    rows.push(SettingRowKind::ActionButton {
                        id: SettingId::GlassReset,
                        label: t("settings.appearance.glass_reset").to_owned(),
                        desc: String::new(),
                        button_text: t("settings.appearance.glass_reset").to_owned(),
                        disabled_reason: None,
                        accent: false,
                    });
                }
                rows.push(dropdown_row(
                    SettingId::PopupMaterial,
                    t("settings.appearance.popup_material"),
                    t("settings.desc.popup_material"),
                    vec![
                        "Auto".to_owned(),
                        "Acrylic".to_owned(),
                        "Solid".to_owned(),
                    ],
                    match s.popup_material.as_str() {
                        "acrylic" => 1,
                        "solid" => 2,
                        _ => 0,
                    },
                    None,
                ));
                rows.push(dropdown_row(
                    SettingId::AccentColor,
                    t("settings.appearance.accent_color"),
                    t("settings.desc.accent_color"),
                    vec![
                        t("settings.appearance.accent_windows").to_owned(),
                        "Sky Blue (#0EA5E9)".to_owned(),
                        "Cobalt (#0078D4)".to_owned(),
                        "Violet (#8B5CF6)".to_owned(),
                        "Rose (#EC4899)".to_owned(),
                        "Crimson (#EF4444)".to_owned(),
                        "Amber (#F59E0B)".to_owned(),
                        "Emerald (#10B981)".to_owned(),
                        "Teal (#14B8A6)".to_owned(),
                        "Slate (#64748B)".to_owned(),
                    ],
                    match s.accent_color.to_ascii_lowercase().as_str() {
                        "#0ea5e9" => 1,
                        "#0078d4" => 2,
                        "#8b5cf6" => 3,
                        "#ec4899" => 4,
                        "#ef4444" => 5,
                        "#f59e0b" => 6,
                        "#10b981" => 7,
                        "#14b8a6" => 8,
                        "#64748b" => 9,
                        _ => 0,
                    },
                    None,
                ));
                let effective_bg_src = if !s.background_source.is_empty() {
                    s.background_source.as_str()
                } else {
                    let trimmed = s.background_image.trim();
                    if trimmed.is_empty() {
                        "none"
                    } else if trimmed.eq_ignore_ascii_case(crate::ui::background::PRESET_SUPERCOPY_GIRL_CYBER) {
                        "supercopy_girl_cyber"
                    } else if trimmed.eq_ignore_ascii_case(crate::ui::background::PRESET_SUPERCOPY_GIRL_LIVE) {
                        "supercopy_girl_live"
                    } else if trimmed.eq_ignore_ascii_case(crate::ui::puppet::PRESET_PUPPET_SAKURA) {
                        "puppet_sakura"
                    } else if trimmed.eq_ignore_ascii_case(crate::ui::puppet::PRESET_PUPPET_AQUA) {
                        "puppet_aqua"
                    } else if trimmed.eq_ignore_ascii_case(crate::ui::puppet::PRESET_PUPPET_VIOLET) {
                        "puppet_violet"
                    } else if trimmed.eq_ignore_ascii_case(crate::ui::puppet::PRESET_PUPPET_EMBER) {
                        "puppet_ember"
                    } else if trimmed.eq_ignore_ascii_case(crate::ui::background::PRESET_SUPERCOPY_GIRL) {
                        "supercopy_girl"
                    } else if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
                        "url"
                    } else {
                        "local"
                    }
                };
                if is_liquid || s.backdrop_material == "solid" {
                    rows.push(dropdown_row(
                        SettingId::BackgroundSource,
                        t("settings.appearance.bg_source"),
                        t("settings.desc.bg_source"),
                        vec![
                            t("settings.appearance.bg_source_none").to_owned(),
                            t("settings.appearance.bg_preset_girl").to_owned(),
                            t("settings.appearance.bg_preset_cyber").to_owned(),
                            t("settings.appearance.bg_preset_live").to_owned(),
                            t("settings.appearance.bg_preset_sakura").to_owned(),
                            t("settings.appearance.bg_preset_aqua").to_owned(),
                            t("settings.appearance.bg_preset_violet").to_owned(),
                            t("settings.appearance.bg_preset_ember").to_owned(),
                            t("settings.appearance.bg_source_live2d_custom").to_owned(),
                            t("settings.appearance.bg_source_local").to_owned(),
                            t("settings.appearance.bg_source_url").to_owned(),
                        ],
                        match effective_bg_src {
                            "supercopy_girl" => 1,
                            "supercopy_girl_cyber" => 2,
                            "supercopy_girl_live" => 3,
                            "puppet_sakura" => 4,
                            "puppet_aqua" => 5,
                            "puppet_violet" => 6,
                            "puppet_ember" => 7,
                            "live2d_custom" => 8,
                            "local" => 9,
                            "url" => 10,
                            _ => 0,
                        },
                        None,
                    ));
                    if effective_bg_src == "live2d_custom" {
                        let shown = if s.background_image.starts_with("preset:")
                            || s.background_image.starts_with("http://")
                            || s.background_image.starts_with("https://")
                        {
                            String::new()
                        } else {
                            s.background_image.clone()
                        };
                        rows.push(SettingRowKind::TextWithBrowse {
                            id: SettingId::BackgroundImage,
                            browse_id: SettingId::BackgroundImageBrowse,
                            label: t("settings.appearance.live2d_path").to_owned(),
                            desc: t("settings.desc.live2d_path").to_owned(),
                            value: shown.clone(),
                            browse_text: t("ui.browse").to_owned(),
                        });
                        if shown.to_ascii_lowercase().ends_with(".model3.json")
                            && !crate::ui::live2d_cubism::is_cubism_core_available()
                        {
                            rows.push(SettingRowKind::InfoBanner {
                                text: t("settings.appearance.cubism_dll_missing").to_owned(),
                                is_warning: true,
                            });
                        }
                    } else if effective_bg_src == "local" {
                        let shown = if s.background_image.starts_with("preset:")
                            || s.background_image.starts_with("http://")
                            || s.background_image.starts_with("https://")
                        {
                            String::new()
                        } else {
                            s.background_image.clone()
                        };
                        rows.push(SettingRowKind::TextWithBrowse {
                            id: SettingId::BackgroundImage,
                            browse_id: SettingId::BackgroundImageBrowse,
                            label: t("settings.appearance.background_image").to_owned(),
                            desc: t("settings.desc.background_image").to_owned(),
                            value: shown,
                            browse_text: t("ui.browse").to_owned(),
                        });
                    } else if effective_bg_src == "url" {
                        let shown = if s.background_image.starts_with("http://")
                            || s.background_image.starts_with("https://")
                        {
                            s.background_image.clone()
                        } else {
                            String::new()
                        };
                        rows.push(SettingRowKind::TextInput {
                            id: SettingId::BackgroundImage,
                            label: t("settings.appearance.bg_url").to_owned(),
                            desc: t("settings.desc.background_image").to_owned(),
                            value: shown,
                            disabled_reason: None,
                        });
                    }
                }
                // ---- 20 Custom Style, Color & Theme Controls ----
                rows.push(SettingRowKind::Section(t("settings.style.sec_theme").to_owned()));
                let is_dark_theme = !s.theme_mode.eq_ignore_ascii_case("light");
                let active_month = theme::current_local_month();
                let mut visible_seasonal = theme::visible_seasonal_themes(
                    active_month,
                    seasonal_easter_egg_unlocked,
                );
                if let Some(cur_st) = theme::SeasonalTheme::from_preset(&s.color_theme_preset) {
                    if !visible_seasonal.contains(&cur_st) {
                        visible_seasonal.push(cur_st);
                    }
                }
                let effective_preset =
                    theme::effective_color_theme_preset(&s.color_theme_preset, active_month);
                let preset_colors =
                    theme::preset_theme_colors(effective_preset, is_dark_theme);
                let show_or = |custom: &str, fallback_rgb: u32| -> String {
                    let trimmed = custom.trim();
                    if theme::parse_hex_rgb(trimmed).is_some() {
                        trimmed.to_ascii_uppercase()
                    } else {
                        theme::rgb_to_hex(fallback_rgb)
                    }
                };
                let effective_accent_rgb = theme::parse_hex_rgb(&s.custom_accent_hex)
                    .or_else(|| theme::parse_hex_rgb(&s.accent_color))
                    .unwrap_or(preset_colors.accent);
                let mut theme_opts = vec![
                    "Fluent Default".to_owned(),
                    "Nord".to_owned(),
                    "Dracula".to_owned(),
                    "Catppuccin Mocha".to_owned(),
                    "Tokyo Night".to_owned(),
                    "Rose Pine".to_owned(),
                    "Forest".to_owned(),
                    "Ocean".to_owned(),
                    "Midnight OLED".to_owned(),
                    "Solarized".to_owned(),
                    t("settings.style.theme_custom").to_owned(),
                    t("settings.style.theme_auto_seasonal").to_owned(),
                ];
                for st in &visible_seasonal {
                    let mut label = t(st.i18n_key()).to_owned();
                    if st.is_in_season(active_month) {
                        label.push_str(" ★ ");
                        label.push_str(t("theme.in_season"));
                    }
                    theme_opts.push(label);
                }
                let theme_selected = match s.color_theme_preset.as_str() {
                    "nord" => 1,
                    "dracula" => 2,
                    "catppuccin" => 3,
                    "tokyo_night" => 4,
                    "rose_pine" => 5,
                    "forest" => 6,
                    "ocean" => 7,
                    "midnight_oled" => 8,
                    "solarized" => 9,
                    "custom" => 10,
                    "auto_seasonal" => 11,
                    other => visible_seasonal
                        .iter()
                        .position(|st| st.id() == other)
                        .map(|i| 12 + i)
                        .unwrap_or(0),
                };
                rows.push(dropdown_row(
                    SettingId::ColorThemePreset,
                    t("settings.style.theme_preset"),
                    "",
                    theme_opts,
                    theme_selected,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::SeasonalDecorationsEnabled,
                    t("theme.decorations_toggle"),
                    "",
                    s.seasonal_decorations_enabled,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::SeasonalBackdropEnabled,
                    t("theme.backdrop_toggle"),
                    "",
                    s.seasonal_backdrop_enabled,
                    None,
                ));
                let mut visible_hats = theme::visible_seasonal_themes(
                    active_month,
                    seasonal_easter_egg_unlocked,
                );
                if let Some(cur_hat) = theme::SeasonalTheme::from_preset(&s.title_accessory_mode) {
                    if !visible_hats.contains(&cur_hat) {
                        visible_hats.push(cur_hat);
                    }
                }
                let mut hat_opts = vec![
                    t("theme.hat_auto").to_owned(),
                    t("theme.hat_none").to_owned(),
                ];
                for st in &visible_hats {
                    hat_opts.push(t(st.i18n_key()).to_owned());
                }
                let hat_selected = match s.title_accessory_mode.as_str() {
                    "none" => 1,
                    "auto" | "" => 0,
                    other => visible_hats
                        .iter()
                        .position(|st| st.id() == other)
                        .map(|i| 2 + i)
                        .unwrap_or(0),
                };
                rows.push(dropdown_row(
                    SettingId::TitleAccessoryMode,
                    t("theme.title_hat_label"),
                    "",
                    hat_opts,
                    hat_selected,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::SeasonalAnimateUnfocused,
                    t("theme.animate_unfocused"),
                    "",
                    s.seasonal_animate_unfocused,
                    None,
                ));
                rows.push(text_row(
                    SettingId::CustomCanvasColor,
                    t("settings.style.canvas_hex"),
                    "",
                    show_or(&s.custom_canvas_color, preset_colors.canvas),
                    None,
                ));
                rows.push(text_row(
                    SettingId::CustomSurfaceColor,
                    t("settings.style.surface_hex"),
                    "",
                    show_or(&s.custom_surface_color, preset_colors.surface),
                    None,
                ));
                rows.push(text_row(
                    SettingId::CustomSidebarColor,
                    t("settings.style.sidebar_hex"),
                    "",
                    show_or(&s.custom_sidebar_color, preset_colors.sidebar),
                    None,
                ));
                rows.push(text_row(
                    SettingId::CustomAccentHex,
                    t("settings.style.accent_hex"),
                    "",
                    show_or(&s.custom_accent_hex, effective_accent_rgb),
                    None,
                ));
                let contrast_guarded = theme::custom_colors_triggered_contrast_guard(
                    theme::parse_hex_rgb(&s.custom_canvas_color),
                    theme::parse_hex_rgb(&s.custom_surface_color),
                    theme::parse_hex_rgb(&s.custom_sidebar_color),
                    theme::parse_hex_rgb(&s.custom_accent_hex),
                    is_dark_theme,
                );
                let has_custom_theme = s.color_theme_preset == "custom"
                    || !s.custom_canvas_color.trim().is_empty()
                    || !s.custom_surface_color.trim().is_empty()
                    || !s.custom_sidebar_color.trim().is_empty()
                    || !s.custom_accent_hex.trim().is_empty();
                if has_custom_theme {
                    rows.push(SettingRowKind::ActionButton {
                        id: SettingId::ResetCustomColors,
                        label: t("settings.style.reset_colors").to_owned(),
                        desc: t(if contrast_guarded {
                            "settings.style.contrast_guard_active"
                        } else {
                            "settings.style.contrast_guard_ok"
                        })
                        .to_owned(),
                        button_text: t("settings.style.reset_colors_btn").to_owned(),
                        disabled_reason: None,
                        accent: contrast_guarded,
                    });
                }
                rows.push(dropdown_row(
                    SettingId::ProgressBarStyle,
                    t("settings.style.progress_style"),
                    "",
                    vec!["Solid".to_owned(), "Gradient".to_owned(), "Rainbow".to_owned()],
                    match s.progress_bar_style.as_str() {
                        "solid" => 0,
                        "rainbow" => 2,
                        _ => 1,
                    },
                    None,
                ));
                rows.push(dropdown_row(
                    SettingId::SparklineColorScheme,
                    t("settings.style.sparkline_scheme"),
                    "",
                    vec![
                        "Accent".to_owned(),
                        "Neon Cyan".to_owned(),
                        "Emerald".to_owned(),
                        "Amber Gold".to_owned(),
                    ],
                    match s.sparkline_color_scheme.as_str() {
                        "cyan" => 1,
                        "emerald" => 2,
                        "amber" => 3,
                        _ => 0,
                    },
                    None,
                ));
                rows.push(SettingRowKind::Section(t("settings.style.sec_shape").to_owned()));
                rows.push(dropdown_row(
                    SettingId::CardCornerRadius,
                    t("settings.style.card_radius"),
                    "",
                    vec!["4 px".to_owned(), "8 px".to_owned(), "12 px".to_owned(), "16 px".to_owned()],
                    match s.card_corner_radius {
                        0..=5 => 0,
                        6..=10 => 1,
                        11..=14 => 2,
                        _ => 3,
                    },
                    None,
                ));
                rows.push(dropdown_row(
                    SettingId::ButtonCornerRadius,
                    t("settings.style.button_radius"),
                    "",
                    vec!["4 px".to_owned(), "6 px".to_owned(), "10 px".to_owned(), "16 px".to_owned()],
                    match s.button_corner_radius {
                        0..=4 => 0,
                        5..=8 => 1,
                        9..=13 => 2,
                        _ => 3,
                    },
                    None,
                ));
                rows.push(dropdown_row(
                    SettingId::CardBorderWidth,
                    t("settings.style.border_width"),
                    "",
                    vec!["0 px".to_owned(), "1 px".to_owned(), "1.5 px".to_owned()],
                    (s.card_border_width as usize).min(2),
                    None,
                ));
                rows.push(SettingRowKind::Slider {
                    id: SettingId::CardBorderGlow,
                    label: t("settings.style.border_glow").to_owned(),
                    desc: String::new(),
                    value: s.card_border_glow.clamp(0.0, 1.0),
                });
                rows.push(dropdown_row(
                    SettingId::ShadowDepth,
                    t("settings.style.shadow_depth"),
                    "",
                    vec!["None".to_owned(), "Soft".to_owned(), "Deep".to_owned()],
                    match s.shadow_depth.as_str() {
                        "none" => 0,
                        "deep" => 2,
                        _ => 1,
                    },
                    None,
                ));
                rows.push(SettingRowKind::Section(t("settings.style.sec_layout").to_owned()));
                rows.push(dropdown_row(
                    SettingId::UiDensity,
                    t("settings.style.ui_density"),
                    "",
                    vec!["Compact".to_owned(), "Comfortable".to_owned(), "Spacious".to_owned()],
                    match s.ui_density.as_str() {
                        "compact" => 0,
                        "spacious" => 2,
                        _ => 1,
                    },
                    None,
                ));
                rows.push(dropdown_row(
                    SettingId::SidebarWidthMode,
                    t("settings.style.sidebar_width"),
                    "",
                    vec!["Slim (180 px)".to_owned(), "Normal (220 px)".to_owned(), "Wide (260 px)".to_owned()],
                    match s.sidebar_width_mode.as_str() {
                        "slim" => 0,
                        "wide" => 2,
                        _ => 1,
                    },
                    None,
                ));
                rows.push(dropdown_row(
                    SettingId::SidebarIndicatorStyle,
                    t("settings.style.sidebar_indicator"),
                    "",
                    vec!["Win11 Pill".to_owned(), "Full Row".to_owned(), "Underline".to_owned()],
                    match s.sidebar_indicator_style.as_str() {
                        "full_row" => 1,
                        "underline" => 2,
                        _ => 0,
                    },
                    None,
                ));
                rows.push(dropdown_row(
                    SettingId::ProgressBarHeight,
                    t("settings.style.progress_height"),
                    "",
                    vec!["4 px".to_owned(), "8 px".to_owned(), "12 px".to_owned()],
                    match s.progress_bar_height {
                        0..=5 => 0,
                        6..=10 => 1,
                        _ => 2,
                    },
                    None,
                ));
                rows.push(SettingRowKind::Section(t("settings.style.sec_motion").to_owned()));
                rows.push(dropdown_row(
                    SettingId::AnimationSpeed,
                    t("settings.style.anim_speed"),
                    "",
                    vec!["0.5x".to_owned(), "1.0x".to_owned(), "1.5x".to_owned(), "2.0x".to_owned()],
                    match s.animation_speed.as_str() {
                        "0.5x" => 0,
                        "1.5x" => 2,
                        "2.0x" => 3,
                        _ => 1,
                    },
                    None,
                ));
                rows.push(dropdown_row(
                    SettingId::HeadingFontWeight,
                    t("settings.style.heading_weight"),
                    "",
                    vec!["Regular".to_owned(), "SemiBold".to_owned(), "Bold".to_owned()],
                    match s.heading_font_weight.as_str() {
                        "regular" => 0,
                        "bold" => 2,
                        _ => 1,
                    },
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::ListZebraStriping,
                    t("settings.style.zebra"),
                    "",
                    s.list_zebra_striping,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::ProgressShimmer,
                    t("settings.style.shimmer"),
                    "",
                    s.progress_shimmer,
                    None,
                ));
                let mut families = vec![
                    t("settings.font.default_family").to_owned(),
                    "Segoe UI Variable".to_owned(),
                    "Segoe UI".to_owned(),
                    "Microsoft JhengHei UI".to_owned(),
                    "Microsoft YaHei UI".to_owned(),
                    "Meiryo UI".to_owned(),
                ];
                let fam_idx = if s.custom_font_name.is_empty() {
                    0
                } else {
                    families
                        .iter()
                        .skip(1)
                        .position(|f| f.eq_ignore_ascii_case(&s.custom_font_name))
                        .map(|i| i + 1)
                        .unwrap_or_else(|| {
                            families.push(s.custom_font_name.clone());
                            families.len() - 1
                        })
                };
                rows.push(dropdown_row(
                    SettingId::FontFamily,
                    t("settings.font.family"),
                    "",
                    families,
                    fam_idx,
                    None,
                ));
                rows.push(combo_row(
                    SettingId::FontSizePt,
                    t("settings.font.size_pt"),
                    "",
                    if s.custom_font_size == 0 {
                        "14".to_owned()
                    } else {
                        s.custom_font_size.to_string()
                    },
                    &["11", "12", "13", "14", "15", "16", "18", "20"],
                    None,
                ));
                rows.push(SettingRowKind::Section(
                    t("settings.font.preview_label").to_owned(),
                ));
                rows.push(SettingRowKind::FontPreview {
                    family: if s.custom_font_name.is_empty() {
                        t("settings.font.default_family").to_owned()
                    } else {
                        s.custom_font_name.clone()
                    },
                    size_pt: if s.custom_font_size == 0 {
                        14
                    } else {
                        s.custom_font_size
                    },
                });
                rows.push(SettingRowKind::ActionButton {
                    id: SettingId::FontReset,
                    label: t("settings.font.reset_label").to_owned(),
                    desc: t("settings.font.reset_desc").to_owned(),
                    button_text: t("settings.font.reset_btn_short").to_owned(),
                    accent: false,
                    disabled_reason: None,
                });
            }
            8 => {
                // Page 8: LAN / P2P (ALL 20 numbered RUDP/P2P settings + WAN Relay + Bore + Cloudflared)
                rows.push(SettingRowKind::Section(
                    t("settings.lan.sec_protocol").to_owned(),
                ));
                rows.push(dropdown_row(
                    SettingId::LanTransportMode,
                    t("settings.lan.transport_mode"),
                    "",
                    vec![
                        t("settings.lan.mode_duplex").to_owned(),
                        t("settings.lan.mode_hybrid").to_owned(),
                        t("settings.lan.mode_udp").to_owned(),
                        t("settings.lan.mode_tcp").to_owned(),
                    ],
                    match s.lan_transport_mode.as_str() {
                        "hybrid" => 1,
                        "udp" => 2,
                        "tcp" => 3,
                        _ => 0,
                    },
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::LanUdpFallbackTcp,
                    t("settings.lan.udp_fallback_tcp"),
                    "",
                    s.lan_udp_fallback_tcp,
                    None,
                ));
                rows.push(combo_row(
                    SettingId::LanPort,
                    t("settings.lan.tcp_port"),
                    t("settings.lan.tcp_port_hint"),
                    s.lan_tcp_port.to_string(),
                    &["53318", "53319", "53320", "53330", "53350"],
                    None,
                ));
                rows.push(combo_row(
                    SettingId::LanShareCodePort,
                    t("settings.lan.share_code_port"),
                    t("settings.lan.share_code_port_hint"),
                    s.lan_share_code_port.to_string(),
                    &["53319", "53320", "53321", "53330", "53350"],
                    None,
                ));
                rows.push(combo_row(
                    SettingId::LanParallelStreams,
                    t("settings.lan.parallel_streams"),
                    "",
                    s.lan_parallel_streams.to_string(),
                    &["1", "2", "4", "8", "16", "32", "64", "128"],
                    None,
                ));
                rows.push(SettingRowKind::Section(
                    t("settings.lan.sec_rudp_tuning").to_owned(),
                ));
                let mtu_vals = [1200u32, 1400, 4096, 8192];
                rows.push(dropdown_row(
                    SettingId::LanUdpMtuPayload,
                    t("settings.lan.udp_mtu_payload"),
                    "",
                    mtu_vals.iter().map(|v| format!("{v} B")).collect(),
                    mtu_vals.iter().position(|&v| v == s.lan_udp_mtu_payload).unwrap_or(1),
                    None,
                ));
                let win_vals = [16u32, 32, 64, 128];
                rows.push(dropdown_row(
                    SettingId::LanUdpWindowSize,
                    t("settings.lan.udp_window_size"),
                    "",
                    win_vals.iter().map(|v| v.to_string()).collect(),
                    win_vals.iter().position(|&v| v == s.lan_udp_window_size).unwrap_or(2),
                    None,
                ));
                let buf_vals = [2u32, 4, 8, 16, 32];
                rows.push(dropdown_row(
                    SettingId::LanUdpSocketBufMb,
                    t("settings.lan.udp_socket_buf_mb"),
                    "",
                    buf_vals.iter().map(|v| format!("{v} MiB")).collect(),
                    buf_vals.iter().position(|&v| v == s.lan_udp_socket_buf_mb).unwrap_or(2),
                    None,
                ));
                let rto_vals = [10u32, 25, 50, 100];
                rows.push(dropdown_row(
                    SettingId::LanUdpSackTimeoutMs,
                    t("settings.lan.udp_sack_timeout_ms"),
                    "",
                    rto_vals.iter().map(|v| format!("{v} ms")).collect(),
                    rto_vals.iter().position(|&v| v == s.lan_udp_sack_timeout_ms).unwrap_or(1),
                    None,
                ));
                let ret_vals = [5u32, 10, 20, 50];
                rows.push(dropdown_row(
                    SettingId::LanUdpMaxRetries,
                    t("settings.lan.udp_max_retries"),
                    "",
                    ret_vals.iter().map(|v| v.to_string()).collect(),
                    ret_vals.iter().position(|&v| v == s.lan_udp_max_retries).unwrap_or(1),
                    None,
                ));
                let rate_vals = [0u32, 100, 500, 1000, 2500];
                rows.push(dropdown_row(
                    SettingId::LanUdpRateLimitMbps,
                    t("settings.lan.udp_rate_limit_mbps"),
                    "",
                    rate_vals
                        .iter()
                        .map(|&v| if v == 0 { "0 (Unlimited)".to_owned() } else { format!("{v} Mbps") })
                        .collect(),
                    rate_vals.iter().position(|&v| v == s.lan_udp_rate_limit_mbps).unwrap_or(0),
                    None,
                ));
                rows.push(dropdown_row(
                    SettingId::WanTransportPref,
                    t("settings.appearance.wan_transport_pref"),
                    t("settings.desc.wan_transport_pref"),
                    vec![
                        "Auto (TCP + HTTP/3 → HTTP/2)".to_owned(),
                        "Direct TCP".to_owned(),
                        "HTTP/3 (QUIC / UDP 443)".to_owned(),
                        "HTTP/2 (TLS / TCP 443)".to_owned(),
                    ],
                    match s.wan_transport_pref.as_str() {
                        "bbr_direct" => 1,
                        "http3_quic" => 2,
                        "http2_443" => 3,
                        _ => 0,
                    },
                    None,
                ));
                rows.push(SettingRowKind::Section(
                    t("settings.lan.sec_discovery_security").to_owned(),
                ));
                rows.push(toggle_row(
                    SettingId::LanEnabled,
                    t("settings.lan.multicast_enable"),
                    "",
                    s.lan_multicast_enable,
                    None,
                ));
                let bcn_vals = [1u32, 2, 5, 10];
                rows.push(dropdown_row(
                    SettingId::LanBeaconIntervalSec,
                    t("settings.lan.beacon_interval_sec"),
                    "",
                    bcn_vals.iter().map(|v| format!("{v} s")).collect(),
                    bcn_vals.iter().position(|&v| v == s.lan_beacon_interval_sec).unwrap_or(1),
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::LanFilterVirtualNic,
                    t("settings.lan.filter_virtual_nic"),
                    "",
                    s.lan_filter_virtual_nic,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::LanRequirePin,
                    t("settings.lan.require_pin"),
                    "",
                    s.lan_require_pin,
                    None,
                ));
                rows.push(dropdown_row(
                    SettingId::LanReceiveConfirm,
                    t("settings.lan.receive_confirm"),
                    "",
                    vec!["ask".to_owned(), "trusted".to_owned(), "auto".to_owned()],
                    match s.lan_receive_confirm.as_str() {
                        "trusted" => 1,
                        "auto" => 2,
                        _ => 0,
                    },
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::LanAutoAcceptTrusted,
                    t("settings.lan.auto_accept_trusted"),
                    "",
                    s.lan_auto_accept_trusted,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::LanDedupeFiles,
                    t("lan.archive.dedupe"), "", s.lan_dedupe_files, None,
                ));
                rows.push(toggle_row(
                    SettingId::LanPackFoldersZip,
                    t("lan.archive.pack"), "", s.lan_pack_folders_zip, None,
                ));
                rows.push(toggle_row(SettingId::LanExtractArchives,
                    t("lan.archive.extract"), "", s.lan_extract_archives, None));
                rows.push(toggle_row(
                    SettingId::LanSha256Verify,
                    t("settings.lan.sha256_verify"),
                    "",
                    s.lan_sha256_verify,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::LanResumeScpart,
                    t("settings.lan.resume_scpart"),
                    "",
                    s.lan_resume_scpart,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::LanPreallocateFile,
                    t("settings.lan.preallocate_file"),
                    "",
                    s.lan_preallocate_file,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::LanPreventSleep,
                    t("settings.lan.prevent_sleep"),
                    "",
                    s.lan_prevent_sleep,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::LanFirewallCheck,
                    t("settings.lan.auto_firewall"),
                    "",
                    s.lan_auto_firewall,
                    None,
                ));
                rows.push(combo_row(
                    SettingId::LanHotspotPassword,
                    t("settings.lan.hotspot_password"),
                    t("settings.lan.hotspot_password_hint"),
                    s.hotspot_custom_password.clone(),
                    &[""],
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::LanMobileShareAutoStart,
                    t("settings.lan.mobile_share_auto"),
                    "",
                    s.mobile_share_auto_start,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::LanMobileShareQuickSave,
                    t("settings.lan.mobile_share_quick_save"),
                    "",
                    s.mobile_share_quick_save,
                    None,
                ));
                rows.push(combo_row(
                    SettingId::LanLocalSendPort,
                    t("settings.lan.localsend_port"),
                    t("settings.lan.localsend_port_hint"),
                    s.localsend_port.to_string(),
                    &["53317", "53316", "53327"],
                    None,
                ));
                let trusted_cnt =
                    crate::net_transfer::mobile_share::MobileTrustedStore::default_count();
                rows.push(SettingRowKind::ActionButton {
                    id: SettingId::LanMobileClearTrusted,
                    label: t("settings.lan.mobile_trusted").to_owned(),
                    desc: String::new(),
                    button_text: crate::ui::i18n::fill_template(
                        t("settings.lan.mobile_clear_trusted"),
                        &[&trusted_cnt.to_string()],
                    ),
                    accent: false,
                    disabled_reason: None,
                });
                rows.push(SettingRowKind::ActionButton {
                    id: SettingId::LanGoogleAccountManage,
                    label: t("settings.lan.google_manage").to_owned(),
                    desc: crate::net_transfer::google_account::GoogleAccountStore::load_default()
                        .profile()
                        .map(|p| format!("{} ({})", p.name, p.email))
                        .unwrap_or_default(),
                    button_text: t("settings.lan.google_manage_btn").to_owned(),
                    accent: false,
                    disabled_reason: None,
                });
                rows.push(text_row(
                    SettingId::LanGoogleDriveFolder,
                    t("settings.lan.google_folder"),
                    "",
                    s.google_drive_folder_name.clone(),
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::LanGoogleSyncName,
                    t("settings.lan.google_sync_name"),
                    "",
                    s.google_account_sync_name,
                    None,
                ));
                let cf_ready = crate::net_transfer::tunnel::find_cloudflared_binary().is_some();
                let bore_srv = if s.lan_relay_server.trim().is_empty() {
                    "bore.pub"
                } else {
                    s.lan_relay_server.trim()
                };
                let cf_missing_warn =
                    if s.lan_relay_mode.eq_ignore_ascii_case("cloudflare") && !cf_ready {
                        format!(
                            "⚠ {}",
                            tf("settings.lan.cloudflare_missing_hint").replace("{}", bore_srv)
                        )
                    } else {
                        String::new()
                    };
                rows.push(dropdown_row(
                    SettingId::LanWanRelayMode,
                    tf("settings.lan.relay_mode"),
                    &cf_missing_warn,
                    vec![
                        tf("settings.lan.relay_bore").to_owned(),
                        tf("settings.lan.relay_cloudflare").to_owned(),
                    ],
                    usize::from(s.lan_relay_mode.eq_ignore_ascii_case("cloudflare")),
                    None,
                ));
                rows.push(combo_row(
                    SettingId::LanBoreServer,
                    tf("settings.lan.relay_server"),
                    "",
                    s.lan_relay_server.clone(),
                    &["bore.pub", "localhost:7835"],
                    None,
                ));
                rows.push(SettingRowKind::ActionButton {
                    id: SettingId::LanCloudflaredAction,
                    label: "cloudflared".to_owned(),
                    desc: cf_missing_warn,
                    button_text: if cf_ready {
                        tf("settings.lan.cf_installed").to_owned()
                    } else {
                        tf("settings.lan.cf_download").to_owned()
                    },
                    accent: !cf_ready,
                    disabled_reason: None,
                });
            }
            _ => {
                // Page 9: Remote Sites (Global connection, TLS/SSH security, and transfer defaults)
                rows.push(SettingRowKind::Section(
                    t("settings.remote.sec_conn").to_owned(),
                ));
                rows.push(combo_row(
                    SettingId::RemoteDefaultTimeout,
                    t("settings.remote.timeout"),
                    t("settings.desc.remote_timeout"),
                    s.remote_default_timeout_secs.to_string(),
                    &["15", "30", "60", "120", "300"],
                    None,
                ));
                rows.push(combo_row(
                    SettingId::RemoteRetryCount,
                    t("settings.remote.retries"),
                    t("settings.desc.remote_retries"),
                    s.remote_retry_count.to_string(),
                    &["0", "1", "3", "5", "10"],
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::RemoteKeepaliveEnabled,
                    t("settings.remote.keepalive_enabled"),
                    t("settings.desc.remote_keepalive_enabled"),
                    s.remote_keepalive_enabled,
                    None,
                ));
                rows.push(combo_row(
                    SettingId::RemoteKeepaliveSecs,
                    t("settings.remote.keepalive_secs"),
                    t("settings.desc.remote_keepalive_secs"),
                    s.remote_keepalive_secs.to_string(),
                    &["15", "30", "60", "120"],
                    None,
                ));
                rows.push(dropdown_row(
                    SettingId::RemoteIpVersion,
                    t("settings.remote.ip_version"),
                    t("settings.desc.remote_ip_version"),
                    vec![
                        tf("ftp.adv.ip_ver.auto").to_owned(),
                        tf("ftp.adv.ip_ver.v4").to_owned(),
                        tf("ftp.adv.ip_ver.v6").to_owned(),
                    ],
                    (s.remote_ip_version as usize).min(2),
                    None,
                ));
                rows.push(SettingRowKind::Section(
                    t("settings.remote.sec_security").to_owned(),
                ));
                rows.push(dropdown_row(
                    SettingId::RemoteMinTls,
                    t("settings.remote.min_tls"),
                    t("settings.desc.remote_min_tls"),
                    vec![
                        "TLS 1.0".to_owned(),
                        "TLS 1.1".to_owned(),
                        "TLS 1.2".to_owned(),
                        "TLS 1.3".to_owned(),
                    ],
                    (s.remote_min_tls_version as usize).min(3),
                    None,
                ));
                rows.push(dropdown_row(
                    SettingId::RemoteMaxTls,
                    t("settings.remote.max_tls"),
                    t("settings.desc.remote_max_tls"),
                    vec!["TLS 1.2".to_owned(), "TLS 1.3".to_owned()],
                    (s.remote_max_tls_version as usize).min(1),
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::RemoteReuseTls,
                    t("settings.remote.reuse_tls"),
                    t("settings.desc.remote_reuse_tls"),
                    s.remote_reuse_tls_session,
                    None,
                ));
                rows.push(dropdown_row(
                    SettingId::RemoteHostKeyPolicy,
                    t("settings.remote.host_key_policy"),
                    t("settings.desc.remote_host_key_policy"),
                    vec![
                        t("ftp.adv.hostkey.ask").to_owned(),
                        t("ftp.adv.hostkey.accept_new").to_owned(),
                        t("ftp.adv.hostkey.strict").to_owned(),
                    ],
                    (s.remote_host_key_policy as usize).min(2),
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::RemoteUseUserKnownHosts,
                    t("settings.remote.user_known_hosts"),
                    t("settings.desc.remote_user_known_hosts"),
                    s.remote_use_user_known_hosts,
                    None,
                ));
                rows.push(SettingRowKind::Section(
                    t("settings.remote.sec_transfer").to_owned(),
                ));
                rows.push(toggle_row(
                    SettingId::RemoteFtpPassive,
                    t("settings.remote.ftp_passive"),
                    t("settings.desc.remote_ftp_passive"),
                    s.remote_ftp_passive,
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::FtpResumeUploads,
                    t("settings.copy.ftp_resume"),
                    "",
                    s.ftp_resume_uploads,
                    None,
                ));
                rows.push(dropdown_row(
                    SettingId::RemoteTransferMode,
                    t("settings.remote.transfer_mode"),
                    t("settings.desc.remote_transfer_mode"),
                    vec!["Auto / Binary".to_owned(), "ASCII".to_owned()],
                    (s.remote_transfer_mode as usize).min(1),
                    None,
                ));
                rows.push(combo_row(
                    SettingId::RemoteBufferKb,
                    t("settings.remote.buffer_kb"),
                    t("settings.desc.remote_buffer_kb"),
                    s.remote_buffer_size_kb.to_string(),
                    &["64", "256", "512", "1024", "4096"],
                    None,
                ));
                rows.push(toggle_row(
                    SettingId::RemoteCacheDir,
                    t("settings.remote.cache_dir"),
                    t("settings.desc.remote_cache_dir"),
                    s.remote_cache_directory,
                    None,
                ));
                rows.push(combo_row(
                    SettingId::RemoteMaxConcurrent,
                    t("settings.remote.max_concurrent"),
                    t("settings.desc.remote_max_concurrent"),
                    s.remote_max_concurrent.to_string(),
                    &["1", "2", "4", "8", "16"],
                    None,
                ));
            }
        }
        rows
    }

    pub fn build_snapshot(
        &mut self,
        client: D2D_RECT_F,
        settings: &Settings,
    ) -> SettingsViewSnapshot {
        let top_bar_h = theme::K_FLUENT_TITLE_BAR_HEIGHT;
        let nav_w = 224.0f32.min((theme::width(client) * 0.28).max(176.0));
        let footer_h = 56.0f32;

        let back_rect = theme::rect(12.0, top_bar_h + 10.0, 108.0, top_bar_h + 38.0);
        let nav_panel_rect = theme::rect(0.0, top_bar_h, nav_w, (client.bottom - footer_h).max(top_bar_h + 120.0));
        let footer_rect = theme::rect(0.0, nav_panel_rect.bottom, client.right, client.bottom);
        let restore_w = crate::ui::layout::measure_text_width_at_px(
            t("settings.btn.restore"),
            13.0,
            14.0,
            132.0,
        )
        .min((theme::width(client) * 0.42).max(132.0));
        let restore_h = 32.0f32;
        let restore_y = (footer_rect.top + (theme::height(footer_rect) - restore_h) * 0.5)
            .min(client.bottom - restore_h - 10.0)
            .max(footer_rect.top + 6.0);
        let restore_rect = theme::rect(16.0, restore_y, 16.0 + restore_w, restore_y + restore_h);

        let nav_titles = Self::nav_titles();
        // Reserve 2 lines for the wrapped subtitle below "Settings" in the left rail.
        let nav_start_y = top_bar_h + 126.0;
        let nav_avail_h = (nav_panel_rect.bottom - nav_start_y - 8.0).max(180.0);
        let nav_step = (nav_avail_h / nav_titles.len().max(1) as f32).clamp(28.0, 38.0);
        let nav_item_h = (nav_step - 4.0).clamp(24.0, 34.0);
        let mut nav_item_rects = Vec::with_capacity(nav_titles.len());
        for i in 0..nav_titles.len() {
            let y = nav_start_y + (i as f32) * nav_step;
            nav_item_rects.push(theme::rect(10.0, y, nav_w - 10.0, y + nav_item_h));
        }
        if self.nav_pill_y < 0.0 {
            if let Some(r) = nav_item_rects.get(self.active_page) {
                self.nav_pill_y = (r.top + r.bottom) * 0.5;
            }
        }

        let content_l = nav_w + 24.0;
        let content_r = (client.right - 26.0).max(content_l + 260.0);
        let content_viewport = theme::rect(
            content_l - 8.0,
            top_bar_h + 90.0,
            content_r + 16.0,
            footer_rect.top - 6.0,
        );

        let mut raw_rows = Self::build_rows_for_page_ex(
            self.active_page,
            settings,
            self.seasonal_easter_egg_unlocked,
        );
        for row in &mut raw_rows {
            match row {
                SettingRowKind::DrivePickerCard { drives, .. } => {
                    *drives = self
                        .drive_entries
                        .iter()
                        .take(26)
                        .map(|d| DriveItemView {
                            letter: d.letter,
                            description: d.describe(),
                            selected: self
                                .selected_drives
                                .iter()
                                .any(|ch| ch.eq_ignore_ascii_case(&d.letter)),
                        })
                        .collect();
                }
                SettingRowKind::Toggle {
                    id: SettingId::ShellEnable,
                    desc,
                    ..
                } if self.active_page == 5 => {
                    *desc = if self.is_elevated {
                        t("settings.shell.elevated_status").to_owned()
                    } else {
                        t("settings.shell.for_current_user").to_owned()
                    };
                }
                SettingRowKind::ActionButton {
                    id: SettingId::ShellElevate,
                    desc,
                    button_text,
                    disabled_reason,
                    ..
                } if self.active_page == 5 => {
                    if self.is_elevated {
                        let status = t("settings.shell.elevated_status").to_owned();
                        *button_text = t("settings.shell.elevated_btn").to_owned();
                        *desc = status.clone();
                        *disabled_reason = Some(status);
                    } else {
                        *button_text = t("settings.shell.elevate").to_owned();
                        *desc = t("settings.shell.for_current_user").to_owned();
                        *disabled_reason = None;
                    }
                }
                SettingRowKind::ComboInput {
                    id: SettingId::DirectIoThreshold,
                    disabled_reason,
                    ..
                } if !settings.direct_io_enabled => {
                    *disabled_reason = Some(t("settings.dep.need_direct_io").to_owned());
                }
                SettingRowKind::Toggle {
                    id: SettingId::ShellSubMenu
                        | SettingId::ShellAutoClose
                        | SettingId::ShellNoConfirmDel
                        | SettingId::ShellNoTopWin11
                        | SettingId::ShellRcCopy
                        | SettingId::ShellRcDelete
                        | SettingId::ShellRcPaste
                        | SettingId::ShellDdCopy
                        | SettingId::ShellDdMove
                        | SettingId::ShellDdSubMenu
                        | SettingId::ShellHookDefaultDd
                        | SettingId::ShellDdConfirmEveryTime
                        | SettingId::ShellNoConfirmOps
                        | SettingId::ShellMoveNoOverwrite
                        | SettingId::ShellRunInTasktray,
                    disabled_reason,
                    ..
                } if self.active_page == 5 && !settings.shell_enabled => {
                    *disabled_reason = Some(t("settings.dep.need_shell").to_owned());
                }
                SettingRowKind::Toggle {
                    id: SettingId::LanUdpFallbackTcp,
                    disabled_reason,
                    ..
                } if self.active_page == 8 && settings.lan_transport_mode == "tcp" => {
                    *disabled_reason = Some(t("settings.dep.need_rudp").to_owned());
                }
                SettingRowKind::Dropdown {
                    id: SettingId::LanUdpMtuPayload
                        | SettingId::LanUdpWindowSize
                        | SettingId::LanUdpSocketBufMb,
                    disabled_reason,
                    ..
                } if self.active_page == 8 && settings.lan_transport_mode == "tcp" => {
                    *disabled_reason = Some(t("settings.dep.need_rudp").to_owned());
                }
                SettingRowKind::ComboInput {
                    id: SettingId::LanUdpSackTimeoutMs
                        | SettingId::LanUdpMaxRetries
                        | SettingId::LanUdpRateLimitMbps,
                    disabled_reason,
                    ..
                } if self.active_page == 8 && settings.lan_transport_mode == "tcp" => {
                    *disabled_reason = Some(t("settings.dep.need_rudp").to_owned());
                }
                SettingRowKind::ComboInput {
                    id: SettingId::LanBeaconIntervalSec,
                    disabled_reason,
                    ..
                } if self.active_page == 8 && !settings.lan_multicast_enable => {
                    *disabled_reason = Some(t("settings.dep.need_multicast").to_owned());
                }
                SettingRowKind::ActionButton {
                    id: SettingId::ShellInstall,
                    button_text,
                    accent,
                    disabled_reason,
                    ..
                } if self.active_page == 5 => {
                    if self.shell_installed {
                        let status = t("settings.integration.already_installed").to_owned();
                        *button_text = status.clone();
                        *accent = false;
                        *disabled_reason = Some(status);
                    } else {
                        *button_text = t("settings.integration.install").to_owned();
                        *accent = true;
                        *disabled_reason = None;
                    }
                }
                SettingRowKind::ActionButton {
                    id: SettingId::ShellUninstall,
                    disabled_reason,
                    ..
                } if self.active_page == 5 => {
                    *disabled_reason = if self.shell_installed {
                        None
                    } else {
                        Some(t("settings.integration.not_installed").to_owned())
                    };
                }
                SettingRowKind::InfoBanner { text, is_warning } if self.active_page == 5 => {
                    let shell_status = if self.shell_installed {
                        t("settings.integration.status_installed")
                    } else {
                        t("settings.integration.status_not_installed")
                    };
                    let scope_text = if self.is_elevated {
                        t("settings.shell.elevated_status")
                    } else {
                        t("settings.shell.for_current_user")
                    };
                    *text = format!(
                        "{} {}  |  {}",
                        if self.shell_installed { "●" } else { "○" },
                        shell_status,
                        scope_text
                    );
                    *is_warning = !self.shell_installed;
                }
                SettingRowKind::Toggle {
                    id: SettingId::LanFirewallCheck,
                    desc,
                    ..
                } => {
                    if !self.firewall_detail.is_empty() {
                        *desc = format!(
                            "{} {}",
                            if self.firewall_ready { "●" } else { "○" },
                            self.firewall_detail
                        );
                    }
                }
                SettingRowKind::Dropdown {
                    id: SettingId::FontFamily,
                    options,
                    selected,
                    ..
                } if !self.installed_fonts.is_empty() => {
                    let mut opts = Vec::with_capacity(self.installed_fonts.len() + 1);
                    opts.push(t("settings.font.default_family").to_owned());
                    opts.extend(self.installed_fonts.iter().cloned());
                    *selected = if settings.custom_font_name.is_empty() {
                        0
                    } else {
                        opts.iter()
                            .skip(1)
                            .position(|f| f.eq_ignore_ascii_case(&settings.custom_font_name))
                            .map(|i| i + 1)
                            .unwrap_or(0)
                    };
                    *options = opts;
                }
                SettingRowKind::ActionButton {
                    id: SettingId::LanCloudflaredAction,
                    desc,
                    button_text,
                    accent,
                    disabled_reason,
                    ..
                } => {
                    if self.cf_downloading {
                        *desc = if self.cf_status_detail.is_empty() {
                            "Downloading cloudflared...".to_owned()
                        } else {
                            self.cf_status_detail.clone()
                        };
                        *button_text = "Downloading...".to_owned();
                        *accent = false;
                        *disabled_reason = Some(desc.clone());
                    } else if let Some(ref path) = self.cf_installed_path {
                        *desc = format!("● {}: {}", tf("settings.lan.cf_installed"), path);
                        *button_text = tf("settings.lan.cf_installed").to_owned();
                        *accent = false;
                    } else if !self.cf_status_detail.is_empty() {
                        *desc = self.cf_status_detail.clone();
                    }
                }
                _ => {}
            }
        }
        let mut y = content_viewport.top + 8.0;
        let mut laid_out = Vec::with_capacity(raw_rows.len());

        for kind in raw_rows {
            let sub_text: &str = match &kind {
                SettingRowKind::Toggle { desc, disabled_reason, .. }
                | SettingRowKind::Dropdown { desc, disabled_reason, .. }
                | SettingRowKind::TextInput { desc, disabled_reason, .. }
                | SettingRowKind::ComboInput { desc, disabled_reason, .. }
                | SettingRowKind::ActionButton { desc, disabled_reason, .. } => {
                    disabled_reason.as_deref().unwrap_or(desc.as_str())
                }
                SettingRowKind::Slider { desc, .. }
                | SettingRowKind::TextWithBrowse { desc, .. }
                | SettingRowKind::DatePickerButton { desc, .. } => desc.as_str(),
                _ => "",
            };
            let has_sub = !sub_text.is_empty();
            // Estimate visual width (CJK glyphs ~2x Latin width) so 2-line wrapped descriptions
            // never truncate with ellipsis or clip the card bottom border.
            let sub_visual_units: usize = sub_text
                .chars()
                .map(|c| if c as u32 > 0x2E7F { 2 } else { 1 })
                .sum();
            let row_h = match &kind {
                SettingRowKind::Section(_) => 30.0,
                SettingRowKind::PresetGrid { .. } => 104.0,
                SettingRowKind::ChipRow { .. } => 48.0,
                SettingRowKind::FontPreview { .. } => 96.0,
                SettingRowKind::InfoBanner { .. } => 38.0,
                SettingRowKind::DrivePickerCard { drives, .. } => {
                    let n = drives.len().max(1) as f32;
                    34.0 + n * 30.0 + 46.0
                }
                _ => {
                    if sub_visual_units > 42 {
                        82.0
                    } else if has_sub {
                        68.0
                    } else {
                        54.0
                    }
                }
            };
            let card_rect = theme::rect(content_l, y, content_r, y + row_h);
            let mut control_rect = theme::EMPTY_RECT;
            let mut aux_rect = theme::EMPTY_RECT;
            let mut preset_rects = [theme::EMPTY_RECT; 5];
            let mut chip_rects = Vec::new();
            let mut drive_row_rects = Vec::new();
            let mut drive_btn_rects = [theme::EMPTY_RECT; 3];

            let unified_ctrl_w = 228.0f32.min((content_r - content_l) * 0.40);
            match &kind {
                SettingRowKind::Toggle { .. } => {
                    let ctrl_w = 104.0f32;
                    let ctrl_h = 28.0f32;
                    let cy = (card_rect.top + card_rect.bottom) * 0.5;
                    control_rect = theme::rect(
                        card_rect.right - 16.0 - ctrl_w,
                        cy - ctrl_h * 0.5,
                        card_rect.right - 16.0,
                        cy + ctrl_h * 0.5,
                    );
                }
                SettingRowKind::Slider { .. } => {
                    let ctrl_w = 280.0f32.min((content_r - content_l) * 0.46);
                    let ctrl_h = 28.0f32;
                    let cy = (card_rect.top + card_rect.bottom) * 0.5;
                    control_rect = theme::rect(
                        card_rect.right - 16.0 - ctrl_w,
                        cy - ctrl_h * 0.5,
                        card_rect.right - 16.0,
                        cy + ctrl_h * 0.5,
                    );
                }
                SettingRowKind::Dropdown { .. } => {
                    let ctrl_w = unified_ctrl_w;
                    let ctrl_h = 32.0f32;
                    let cy = (card_rect.top + card_rect.bottom) * 0.5;
                    control_rect = theme::rect(
                        card_rect.right - 16.0 - ctrl_w,
                        cy - ctrl_h * 0.5,
                        card_rect.right - 16.0,
                        cy + ctrl_h * 0.5,
                    );
                }
                SettingRowKind::TextInput { .. } => {
                    let ctrl_w = unified_ctrl_w;
                    let ctrl_h = 32.0f32;
                    let cy = (card_rect.top + card_rect.bottom) * 0.5;
                    control_rect = theme::rect(
                        card_rect.right - 16.0 - ctrl_w,
                        cy - ctrl_h * 0.5,
                        card_rect.right - 16.0,
                        cy + ctrl_h * 0.5,
                    );
                }
                SettingRowKind::ComboInput { .. } => {
                    let ctrl_w = unified_ctrl_w;
                    let ctrl_h = 32.0f32;
                    let cy = (card_rect.top + card_rect.bottom) * 0.5;
                    control_rect = theme::rect(
                        card_rect.right - 16.0 - ctrl_w,
                        cy - ctrl_h * 0.5,
                        card_rect.right - 16.0,
                        cy + ctrl_h * 0.5,
                    );
                    aux_rect = theme::rect(
                        control_rect.right - 28.0,
                        control_rect.top,
                        control_rect.right,
                        control_rect.bottom,
                    );
                }
                SettingRowKind::DatePickerButton { .. } => {
                    let ctrl_w = unified_ctrl_w;
                    let ctrl_h = 32.0f32;
                    let cy = (card_rect.top + card_rect.bottom) * 0.5;
                    control_rect = theme::rect(
                        card_rect.right - 16.0 - ctrl_w,
                        cy - ctrl_h * 0.5,
                        card_rect.right - 16.0,
                        cy + ctrl_h * 0.5,
                    );
                }
                SettingRowKind::TextWithBrowse { .. } => {
                    let btn_w = 80.0f32;
                    let ctrl_w = 180.0f32.min((content_r - content_l) * 0.30);
                    let ctrl_h = 32.0f32;
                    let cy = (card_rect.top + card_rect.bottom) * 0.5;
                    aux_rect = theme::rect(
                        card_rect.right - 16.0 - btn_w,
                        cy - ctrl_h * 0.5,
                        card_rect.right - 16.0,
                        cy + ctrl_h * 0.5,
                    );
                    control_rect = theme::rect(
                        aux_rect.left - 8.0 - ctrl_w,
                        cy - ctrl_h * 0.5,
                        aux_rect.left - 8.0,
                        cy + ctrl_h * 0.5,
                    );
                }
                SettingRowKind::DrivePickerCard { drives, .. } => {
                    let pad = 12.0f32;
                    let mut dy = card_rect.top + 32.0;
                    for _ in drives {
                        drive_row_rects.push(theme::rect(
                            card_rect.left + pad,
                            dy,
                            card_rect.right - pad,
                            dy + 26.0,
                        ));
                        dy += 30.0;
                    }
                    let btn_top = card_rect.bottom - 38.0;
                    let btn_bot = card_rect.bottom - 10.0;
                    let inner_w = (card_rect.right - card_rect.left - pad * 2.0).max(180.0);
                    let gap = 8.0f32;
                    let bw = (inner_w - gap * 2.0) / 3.0;
                    for i in 0..3 {
                        let l = card_rect.left + pad + (i as f32) * (bw + gap);
                        drive_btn_rects[i] = theme::rect(l, btn_top, l + bw, btn_bot);
                    }
                }
                SettingRowKind::ActionButton { button_text, .. } => {
                    let ctrl_w = crate::ui::layout::measure_text_width_at_px(
                        button_text,
                        13.0,
                        16.0,
                        108.0,
                    )
                    .min((content_r - content_l) * 0.42);
                    let ctrl_h = 32.0f32;
                    let cy = (card_rect.top + card_rect.bottom) * 0.5;
                    control_rect = theme::rect(
                        card_rect.right - 16.0 - ctrl_w,
                        cy - ctrl_h * 0.5,
                        card_rect.right - 16.0,
                        cy + ctrl_h * 0.5,
                    );
                }
                SettingRowKind::ChipRow { chips } => {
                    let n = chips.len().max(1) as f32;
                    let pad = 10.0f32;
                    let gap = 6.0f32;
                    let inner_w = (card_rect.right - card_rect.left - pad * 2.0).max(120.0);
                    let cw = ((inner_w - gap * (n - 1.0)) / n).max(40.0);
                    for i in 0..chips.len() {
                        let l = card_rect.left + pad + (i as f32) * (cw + gap);
                        chip_rects.push(theme::rect(l, card_rect.top + 6.0, l + cw, card_rect.bottom - 6.0));
                    }
                }
                SettingRowKind::PresetGrid { .. } => {
                    let pad = 12.0f32;
                    let gap = 8.0f32;
                    let inner_w = (card_rect.right - card_rect.left - pad * 2.0).max(180.0);
                    let w3 = (inner_w - gap * 2.0) / 3.0;
                    let w2 = (inner_w - gap) / 2.0;
                    let r1_top = card_rect.top + 12.0;
                    let r1_bot = r1_top + 36.0;
                    let r2_top = r1_bot + 8.0;
                    let r2_bot = r2_top + 36.0;
                    preset_rects[0] =
                        theme::rect(card_rect.left + pad, r1_top, card_rect.left + pad + w3, r1_bot);
                    preset_rects[1] = theme::rect(
                        card_rect.left + pad + w3 + gap,
                        r1_top,
                        card_rect.left + pad + w3 * 2.0 + gap,
                        r1_bot,
                    );
                    preset_rects[2] = theme::rect(
                        card_rect.left + pad + (w3 + gap) * 2.0,
                        r1_top,
                        card_rect.right - pad,
                        r1_bot,
                    );
                    preset_rects[3] =
                        theme::rect(card_rect.left + pad, r2_top, card_rect.left + pad + w2, r2_bot);
                    preset_rects[4] = theme::rect(
                        card_rect.left + pad + w2 + gap,
                        r2_top,
                        card_rect.right - pad,
                        r2_bot,
                    );
                }
                _ => {}
            }

            laid_out.push(SettingRowLayout {
                kind,
                card_rect,
                control_rect,
                aux_rect,
                preset_rects,
                chip_rects,
                drive_row_rects,
                drive_btn_rects,
            });
            y += row_h + 8.0;
        }

        let total_content_h = (y - content_viewport.top + 28.0).max(0.0);
        let vp_h = theme::height(content_viewport).max(1.0);
        self.scroll_max = (total_content_h - vp_h).max(0.0);
        self.scroll_target = self.scroll_target.clamp(0.0, self.scroll_max);
        self.scroll_current = self.scroll_current.clamp(0.0, self.scroll_max);

        let sb_track = theme::rect(
            content_viewport.right - 8.0,
            content_viewport.top + 4.0,
            content_viewport.right - 3.0,
            content_viewport.bottom - 4.0,
        );
        let sb_thumb = if self.scroll_max > 1.0 {
            let track_h = theme::height(sb_track).max(1.0);
            let thumb_h = ((vp_h / total_content_h) * track_h).clamp(28.0, track_h);
            let frac = (self.scroll_current / self.scroll_max).clamp(0.0, 1.0);
            let ty = sb_track.top + frac * (track_h - thumb_h);
            theme::rect(sb_track.left, ty, sb_track.right, ty + thumb_h)
        } else {
            theme::EMPTY_RECT
        };

        let page_title = nav_titles
            .get(self.active_page)
            .cloned()
            .unwrap_or_default();

        // Keep any open dropdown dynamically locked to its anchor box during smooth scroll;
        // auto-close if the anchor box scrolled out of the visible viewport.
        if let Some(dd) = self.open_dropdown.as_mut() {
            let mut found = false;
            for row in &laid_out {
                let row_id = match &row.kind {
                    SettingRowKind::Dropdown { id, .. } | SettingRowKind::ComboInput { id, .. } => {
                        Some(*id)
                    }
                    _ => None,
                };
                if row_id == Some(dd.id) {
                    let mut anchor = row.control_rect;
                    anchor.top -= self.scroll_current;
                    anchor.bottom -= self.scroll_current;
                    if anchor.bottom < content_viewport.top || anchor.top > content_viewport.bottom {
                        found = false;
                    } else {
                        dd.anchor = anchor;
                        dd.scroll_offset = dd.clamped_start();
                        found = true;
                    }
                    break;
                }
            }
            if !found {
                self.open_dropdown = None;
                self.dd_scroll_hovered = false;
                self.dd_scroll_dragging = false;
            }
        }

        // Keep any open color picker popover dynamically locked to its anchor box during smooth scroll;
        // auto-close if the anchor box scrolled out of the visible viewport.
        if let Some(cp) = self.open_color_picker.as_mut() {
            let mut found = false;
            for row in &laid_out {
                if let SettingRowKind::TextInput { id, .. } = &row.kind {
                    if *id == cp.id {
                        let mut anchor = row.control_rect;
                        anchor.top -= self.scroll_current;
                        anchor.bottom -= self.scroll_current;
                        if anchor.bottom < content_viewport.top || anchor.top > content_viewport.bottom {
                            found = false;
                        } else {
                            cp.anchor = anchor;
                            found = true;
                        }
                        break;
                    }
                }
            }
            if !found {
                self.open_color_picker = None;
            }
        }

        let snap = SettingsViewSnapshot {
            active_page: self.active_page,
            nav_titles,
            page_title,
            page_subtitle: Self::page_subtitle(self.active_page),
            back_rect,
            nav_panel_rect,
            nav_item_rects,
            nav_pill_y: self.nav_pill_y,
            content_viewport,
            scrollbar_track: sb_track,
            scrollbar_thumb: sb_thumb,
            footer_rect,
            restore_rect,
            rows: laid_out,
            scroll_y: self.scroll_current,
            scroll_max: self.scroll_max,
            page_enter_t: self.page_enter_t,
            hovered_id: self.hovered_id,
            pressed_id: self.pressed_id,
            scrollbar_hovered: self.scrollbar_hovered,
            scrollbar_dragging: self.scrollbar_dragging,
            hovered_nav: self.hovered_nav,
            focused_id: self.focused_id,
            focus_zone: self.focus_zone,
            focus_visible: self.focus_visible,
            editing_id: self.editing_id,
            scrubbing_id: self.active_scrub.as_ref().filter(|s| s.dragged).map(|s| s.id),
            open_dropdown: self.open_dropdown.clone(),
            dd_scroll_hovered: self.dd_scroll_hovered,
            dd_scroll_dragging: self.dd_scroll_dragging,
            open_color_picker: self.open_color_picker.clone(),
            capturing_shortcut: self.capturing_shortcut,
            toggle_anim: self.toggle_anim.clone(),
            saved_flash_t: self.saved_flash_t,
            status_text: if let Some(ref err) = self.validation_toast {
                err.clone()
            } else {
                self.status_text.clone()
            },
            validation_toast: self.validation_toast.clone(),
        };
        self.last_snapshot = snap.clone();
        snap
    }

    pub fn dropdown_popup_rect(&self, dd: &OpenDropdown) -> D2D_RECT_F {
        let item_h = 32.0f32;
        let max_bot = self.last_snapshot.footer_rect.top - 6.0;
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
        let min_l = self.last_snapshot.content_viewport.left + 8.0;
        let pop_l = (pop_r - pop_w).max(min_l);
        theme::rect(pop_l, pop_top, pop_r, pop_top + pop_h)
    }

    /// Returns `(visible_count, track_rect, thumb_rect)` when the dropdown has more options than fit.
    pub fn dropdown_scrollbar_rects(
        &self,
        dd: &OpenDropdown,
    ) -> Option<(usize, D2D_RECT_F, D2D_RECT_F)> {
        let pop_rc = self.dropdown_popup_rect(dd);
        let item_h = 32.0f32;
        let vis = (((theme::height(pop_rc) - 8.0) / item_h).round() as usize)
            .clamp(1, dd.options.len().max(1));
        if dd.options.len() <= vis {
            return None;
        }
        let track_top = pop_rc.top + 6.0;
        let track_bot = (pop_rc.bottom - 6.0).max(track_top + 16.0);
        let track_h = (track_bot - track_top).max(16.0);
        let total = dd.options.len().max(1) as f32;
        let thumb_h = ((vis as f32 / total) * track_h).clamp(24.0, track_h);
        let max_off = dd.options.len().saturating_sub(vis).max(1) as f32;
        let start = dd.scroll_offset.min(dd.options.len().saturating_sub(vis));
        let ratio = (start as f32 / max_off).clamp(0.0, 1.0);
        let thumb_y = track_top + ratio * (track_h - thumb_h);
        let track_rc = theme::rect(pop_rc.right - 14.0, track_top, pop_rc.right - 2.0, track_bot);
        let thumb_rc = theme::rect(pop_rc.right - 10.0, thumb_y, pop_rc.right - 4.0, thumb_y + thumb_h);
        Some((vis, track_rc, thumb_rc))
    }

    pub fn focusable_ids(&self) -> Vec<SettingId> {
        let mut ids = Vec::new();
        for row in &self.last_snapshot.rows {
            match &row.kind {
                SettingRowKind::Toggle { id, disabled_reason, .. }
                | SettingRowKind::Dropdown { id, disabled_reason, .. }
                | SettingRowKind::TextInput { id, disabled_reason, .. }
                | SettingRowKind::ComboInput { id, disabled_reason, .. }
                | SettingRowKind::ActionButton { id, disabled_reason, .. } => {
                    if disabled_reason.is_none() {
                        ids.push(*id);
                    }
                }
                SettingRowKind::DatePickerButton { id, .. } => {
                    ids.push(*id);
                }
                SettingRowKind::TextWithBrowse { id, browse_id, .. } => {
                    ids.push(*id);
                    ids.push(*browse_id);
                }
                SettingRowKind::ChipRow { chips } => {
                    for (cid, _) in chips {
                        ids.push(*cid);
                    }
                }
                SettingRowKind::PresetGrid { .. } => {
                    ids.extend_from_slice(&[
                        SettingId::PresetBalanced,
                        SettingId::PresetNvme,
                        SettingId::PresetHdd,
                        SettingId::PresetNas,
                        SettingId::PresetCustom,
                    ]);
                }
                SettingRowKind::DrivePickerCard { drives, .. } => {
                    for idx in 0..drives.len().min(26) {
                        ids.push(SettingId::DriveItem(idx as u8));
                    }
                    ids.push(SettingId::DriveAddParallel);
                    ids.push(SettingId::DriveAddGroup);
                    ids.push(SettingId::DriveRefresh);
                }
                _ => {}
            }
        }
        ids.push(SettingId::RestoreDefaults);
        ids.push(SettingId::BackButton);
        ids
    }

    /// Groups focusable controls by visual row so `Up`/`Down` moves vertically row-by-row
    /// and `Left`/`Right` moves horizontally within multi-item rows.
    fn focusable_rows(&self) -> Vec<Vec<SettingId>> {
        let mut out = Vec::new();
        for row in &self.last_snapshot.rows {
            match &row.kind {
                SettingRowKind::Toggle { id, disabled_reason, .. }
                | SettingRowKind::Dropdown { id, disabled_reason, .. }
                | SettingRowKind::TextInput { id, disabled_reason, .. }
                | SettingRowKind::ComboInput { id, disabled_reason, .. }
                | SettingRowKind::ActionButton { id, disabled_reason, .. } => {
                    if disabled_reason.is_none() {
                        out.push(vec![*id]);
                    }
                }
                SettingRowKind::DatePickerButton { id, .. } => {
                    out.push(vec![*id]);
                }
                SettingRowKind::TextWithBrowse { id, browse_id, .. } => {
                    out.push(vec![*id, *browse_id]);
                }
                SettingRowKind::ChipRow { chips } => {
                    if !chips.is_empty() {
                        out.push(chips.iter().map(|(cid, _)| *cid).collect());
                    }
                }
                SettingRowKind::PresetGrid { .. } => {
                    out.push(vec![
                        SettingId::PresetBalanced,
                        SettingId::PresetNvme,
                        SettingId::PresetHdd,
                    ]);
                    out.push(vec![SettingId::PresetNas, SettingId::PresetCustom]);
                }
                SettingRowKind::DrivePickerCard { drives, .. } => {
                    for idx in 0..drives.len().min(26) {
                        out.push(vec![SettingId::DriveItem(idx as u8)]);
                    }
                    out.push(vec![
                        SettingId::DriveAddParallel,
                        SettingId::DriveAddGroup,
                        SettingId::DriveRefresh,
                    ]);
                }
                _ => {}
            }
        }
        out.push(vec![SettingId::RestoreDefaults, SettingId::BackButton]);
        out
    }

    fn ensure_id_visible(&mut self, id: SettingId) {
        let vp = self.last_snapshot.content_viewport;
        for row in &self.last_snapshot.rows {
            let matches = match &row.kind {
                SettingRowKind::Toggle { id: rid, .. }
                | SettingRowKind::Dropdown { id: rid, .. }
                | SettingRowKind::TextInput { id: rid, .. }
                | SettingRowKind::ComboInput { id: rid, .. }
                | SettingRowKind::ActionButton { id: rid, .. }
                | SettingRowKind::DatePickerButton { id: rid, .. } => *rid == id,
                SettingRowKind::TextWithBrowse { id: rid, browse_id, .. } => {
                    *rid == id || *browse_id == id
                }
                SettingRowKind::ChipRow { chips } => chips.iter().any(|(cid, _)| *cid == id),
                SettingRowKind::PresetGrid { .. } => matches!(
                    id,
                    SettingId::PresetBalanced
                        | SettingId::PresetNvme
                        | SettingId::PresetHdd
                        | SettingId::PresetNas
                        | SettingId::PresetCustom
                ),
                SettingRowKind::DrivePickerCard { .. } => matches!(
                    id,
                    SettingId::DriveItem(_)
                        | SettingId::DriveAddParallel
                        | SettingId::DriveAddGroup
                        | SettingId::DriveRefresh
                ),
                _ => false,
            };
            if matches {
                let top_rel = row.card_rect.top - vp.top;
                let bot_rel = row.card_rect.bottom - vp.top;
                let vp_h = theme::height(vp).max(1.0);
                if top_rel < self.scroll_target + 12.0 {
                    self.scroll_target = (top_rel - 16.0).clamp(0.0, self.scroll_max);
                } else if bot_rel > self.scroll_target + vp_h - 12.0 {
                    self.scroll_target = (bot_rel - vp_h + 16.0).clamp(0.0, self.scroll_max);
                }
                break;
            }
        }
    }

    /// Strict `(min, max, step)` bounds for every numeric setting box (no unlimited boxes).
    pub fn numeric_bounds(id: SettingId) -> Option<(i64, i64, i64)> {
        match id {
            SettingId::Workers => Some((0, 32, 1)),
            SettingId::BufferMiB => Some((1, 4096, 16)),
            SettingId::SmallFileKiB => Some((0, 16384, 64)),
            SettingId::IoUnitMiB => Some((1, 64, 1)),
            SettingId::OverlapIo => Some((1, 32, 1)),
            SettingId::RetryCount => Some((0, 100, 1)),
            SettingId::AutoRetryTransientCount => Some((0, 10, 1)),
            SettingId::NetworkTimeout => Some((1, 3600, 5)),
            SettingId::DirectIoThreshold => Some((1, 1024, 4)),
            SettingId::SpeedLimit => Some((0, 10000, 10)),
            SettingId::TimestampTolerance => Some((0, 60000, 100)),
            SettingId::MinSize => Some((0, 1_048_576, 64)),
            SettingId::MaxSize => Some((0, 1_048_576, 64)),
            SettingId::MaxProcs => Some((1, 32, 1)),
            SettingId::HistoryCount => Some((0, 100, 5)),
            SettingId::FontSizePt => Some((11, 20, 1)),
            SettingId::LanPort => Some((1024, 65000, 1)),
            SettingId::LanShareCodePort => Some((1024, 65000, 1)),
            SettingId::LanParallelStreams => Some((1, 128, 1)),
            SettingId::LanLocalSendPort => Some((1024, 65535, 1)),
            SettingId::RemoteDefaultTimeout => Some((5, 600, 5)),
            SettingId::RemoteRetryCount => Some((0, 10, 1)),
            SettingId::RemoteKeepaliveSecs => Some((5, 300, 5)),
            SettingId::RemoteBufferKb => Some((64, 4096, 64)),
            SettingId::RemoteMaxConcurrent => Some((1, 16, 1)),
            _ => None,
        }
    }

    pub fn apply_numeric_value(
        &mut self,
        id: SettingId,
        raw_val: i64,
        settings: &mut Settings,
    ) -> SettingsAction {
        let Some((min_v, max_v, _)) = Self::numeric_bounds(id) else {
            return SettingsAction::None;
        };
        let clamped = raw_val.clamp(min_v, max_v);
        let mut theme_changed = false;
        match id {
            SettingId::Workers => settings.workers = clamped as i32,
            SettingId::BufferMiB => settings.buffer_bytes = (clamped as u64) * 1024 * 1024,
            SettingId::SmallFileKiB => settings.small_file_bytes = (clamped as u64) * 1024,
            SettingId::IoUnitMiB => settings.io_unit_mb = clamped as u32,
            SettingId::OverlapIo => settings.overlap_io_num = clamped as u32,
            SettingId::RetryCount => settings.retry_count = clamped as i32,
            SettingId::AutoRetryTransientCount => {
                settings.auto_retry_transient_count = clamped as u32;
            }
            SettingId::DirectIoThreshold => {
                settings.direct_io_threshold_bytes = (clamped as u64) * 1024 * 1024;
            }
            SettingId::SpeedLimit => {
                settings.speed_limit_bytes_per_sec = (clamped as u64) * 1_000_000;
            }
            SettingId::TimestampTolerance => settings.timestamp_tolerance_ms = clamped as u32,
            SettingId::MinSize => settings.filter_min_size_bytes = (clamped as u64) * 1024,
            SettingId::MaxSize => settings.filter_max_size_bytes = (clamped as u64) * 1024 * 1024,
            SettingId::MaxProcs => settings.max_procs = clamped as u32,
            SettingId::HistoryCount => settings.history_count = clamped as u32,
            SettingId::FontSizePt => {
                settings.custom_font_size = clamped as u32;
                theme_changed = true;
            }
            SettingId::LanPort => settings.lan_tcp_port = clamped as u16,
            SettingId::LanShareCodePort => settings.lan_share_code_port = clamped as u16,
            SettingId::LanParallelStreams => settings.lan_parallel_streams = clamped as u32,
            SettingId::LanLocalSendPort => settings.localsend_port = clamped as u16,
            SettingId::RemoteDefaultTimeout => settings.remote_default_timeout_secs = clamped as u32,
            SettingId::RemoteRetryCount => settings.remote_retry_count = clamped as u32,
            SettingId::RemoteKeepaliveSecs => settings.remote_keepalive_secs = clamped as u32,
            SettingId::RemoteBufferKb => settings.remote_buffer_size_kb = clamped as u32,
            SettingId::RemoteMaxConcurrent => settings.remote_max_concurrent = clamped as u32,
            _ => return SettingsAction::None,
        }
        self.saved_flash_t = 1.0;
        SettingsAction::Changed {
            render_mode_changed: false,
            language_changed: false,
            theme_changed,
        }
    }

    pub fn is_over_scrubbable_box(&self, dip_x: f32, dip_y: f32) -> bool {
        if self.open_dropdown.is_some()
            || !theme::contains(self.last_snapshot.content_viewport, dip_x, dip_y)
        {
            return false;
        }
        let y_content = dip_y + self.scroll_current;
        for row in &self.last_snapshot.rows {
            if let SettingRowKind::ComboInput {
                id,
                disabled_reason,
                ..
            } = &row.kind
            {
                if disabled_reason.is_none()
                    && Self::numeric_bounds(*id).is_some()
                    && theme::contains(row.control_rect, dip_x, y_content)
                    && !theme::contains(row.aux_rect, dip_x, y_content)
                {
                    return true;
                }
            }
        }
        false
    }

    pub fn on_mouse_down(
        &mut self,
        dip_x: f32,
        dip_y: f32,
        settings: &mut Settings,
        reduced_motion: bool,
    ) -> SettingsAction {
        // Interactive dropdown popup scrollbar (click track or drag thumb without closing menu)
        if let Some(dd) = self.open_dropdown.clone() {
            if let Some((vis, track_rc, thumb_rc)) = self.dropdown_scrollbar_rects(&dd) {
                if theme::contains(track_rc, dip_x, dip_y) {
                    self.dd_scroll_dragging = true;
                    self.dd_scroll_hovered = true;
                    let thumb_h = theme::height(thumb_rc).max(24.0);
                    let max_off = dd.options.len().saturating_sub(vis);
                    if theme::contains(thumb_rc, dip_x, dip_y) {
                        self.dd_scroll_drag_offset = dip_y - thumb_rc.top;
                    } else {
                        self.dd_scroll_drag_offset = thumb_h * 0.5;
                        let travel = (theme::height(track_rc) - thumb_h).max(1.0);
                        let frac = ((dip_y - track_rc.top - self.dd_scroll_drag_offset) / travel)
                            .clamp(0.0, 1.0);
                        if let Some(live_dd) = self.open_dropdown.as_mut() {
                            live_dd.scroll_offset = (frac * max_off as f32).round() as usize;
                        }
                    }
                    return SettingsAction::None;
                }
            }
        }
        // Scrollbar thumb / track drag support (matches Main UI)
        if self.open_dropdown.is_none()
            && self.scroll_max > 1.0
            && !theme::is_empty(self.last_snapshot.scrollbar_track)
        {
            let hit_sb = theme::rect(
                self.last_snapshot.scrollbar_track.left - 6.0,
                self.last_snapshot.scrollbar_track.top,
                self.last_snapshot.scrollbar_track.right + 4.0,
                self.last_snapshot.scrollbar_track.bottom,
            );
            if theme::contains(hit_sb, dip_x, dip_y) {
                self.scrollbar_dragging = true;
                let thumb = self.last_snapshot.scrollbar_thumb;
                let thumb_h = theme::height(thumb).max(28.0);
                if theme::contains(thumb, dip_x, dip_y) {
                    self.scrollbar_drag_offset = dip_y - thumb.top;
                } else {
                    self.scrollbar_drag_offset = thumb_h * 0.5;
                    let track_h = (theme::height(self.last_snapshot.scrollbar_track) - thumb_h).max(1.0);
                    let frac = ((dip_y - self.last_snapshot.scrollbar_track.top - self.scrollbar_drag_offset) / track_h).clamp(0.0, 1.0);
                    self.scroll_target = frac * self.scroll_max;
                    self.scroll_current = self.scroll_target;
                }
                return SettingsAction::EndInlineEdit;
            }
        }
        self.pressed_id = self.hovered_id;
        // HyperGlass / Liquid Glass sliders: use exact drawn track span (minus 48 DIP value label)
        // so the thumb tracks the mouse cursor 1:1 from 0% to 100%.
        if self.open_dropdown.is_none()
            && theme::contains(self.last_snapshot.content_viewport, dip_x, dip_y)
        {
            let y_content = dip_y + self.scroll_current;
            for row in self.last_snapshot.rows.iter() {
                if let SettingRowKind::Slider { id, .. } = &row.kind {
                    if theme::contains(row.control_rect, dip_x, y_content) {
                        self.active_slider = Some(*id);
                        self.focused_id = Some(*id);
                        self.focus_zone = FocusZone::Content;
                        let (track_l, track_r) = slider_track_span(row.control_rect);
                        let value = ((dip_x - track_l) / (track_r - track_l).max(1.0)).clamp(0.0, 1.0);
                        apply_slider_setting(*id, value, settings);
                        return SettingsAction::SetGlassStrength(value);
                    }
                }
            }
        }
        if self.open_dropdown.is_none()
            && theme::contains(self.last_snapshot.content_viewport, dip_x, dip_y)
        {
            let y_content = dip_y + self.scroll_current;
            for row in self.last_snapshot.rows.clone() {
                if let SettingRowKind::ComboInput {
                    id,
                    value,
                    disabled_reason,
                    ..
                } = row.kind
                {
                    if disabled_reason.is_none()
                        && theme::contains(row.control_rect, dip_x, y_content)
                        && !theme::contains(row.aux_rect, dip_x, y_content)
                    {
                        if let Some((min_val, max_val, step)) = Self::numeric_bounds(id) {
                            let start_val = value
                                .trim()
                                .chars()
                                .take_while(|c| c.is_ascii_digit())
                                .collect::<String>()
                                .parse::<i64>()
                                .unwrap_or(min_val)
                                .clamp(min_val, max_val);
                            self.focused_id = Some(id);
                            self.focus_zone = FocusZone::Content;
                            self.focus_visible = false;
                            self.active_scrub = Some(ActiveScrub {
                                id,
                                start_x: dip_x,
                                start_val,
                                min_val,
                                max_val,
                                step,
                                dragged: false,
                                edit_rect: [
                                    row.control_rect.left + 4.0,
                                    row.control_rect.top - self.scroll_current + 4.0,
                                    row.aux_rect.left - 2.0,
                                    row.control_rect.bottom - self.scroll_current - 4.0,
                                ],
                                initial_text: value,
                            });
                            return SettingsAction::EndInlineEdit;
                        }
                    }
                }
            }
        }
        self.on_click(dip_x, dip_y, settings, reduced_motion)
    }

    pub fn on_mouse_move_with_settings(
        &mut self,
        dip_x: f32,
        dip_y: f32,
        settings: &mut Settings,
    ) -> (bool, SettingsAction) {
        if self.dd_scroll_dragging {
            if let Some(dd) = self.open_dropdown.clone() {
                if let Some((vis, track_rc, thumb_rc)) = self.dropdown_scrollbar_rects(&dd) {
                    let thumb_h = theme::height(thumb_rc).max(24.0);
                    let travel = (theme::height(track_rc) - thumb_h).max(1.0);
                    let max_off = dd.options.len().saturating_sub(vis);
                    let frac = ((dip_y - track_rc.top - self.dd_scroll_drag_offset) / travel)
                        .clamp(0.0, 1.0);
                    let next_off = (frac * max_off as f32).round() as usize;
                    if let Some(live_dd) = self.open_dropdown.as_mut() {
                        if live_dd.scroll_offset != next_off {
                            live_dd.scroll_offset = next_off;
                            return (true, SettingsAction::None);
                        }
                    }
                }
            }
            return (false, SettingsAction::None);
        }
        if let Some(id) = self.active_slider {
            if let Some(row) = self
                .last_snapshot
                .rows
                .iter()
                .find(|row| matches!(&row.kind, SettingRowKind::Slider { id: rid, .. } if *rid == id))
            {
                let (track_l, track_r) = slider_track_span(row.control_rect);
                let value = ((dip_x - track_l) / (track_r - track_l).max(1.0)).clamp(0.0, 1.0);
                apply_slider_setting(id, value, settings);
                return (true, SettingsAction::SetGlassStrength(value));
            }
        }
        if self.scrollbar_dragging && self.scroll_max > 1.0 {
            let thumb_h = theme::height(self.last_snapshot.scrollbar_thumb).max(28.0);
            let track_h = (theme::height(self.last_snapshot.scrollbar_track) - thumb_h).max(1.0);
            let frac = ((dip_y - self.last_snapshot.scrollbar_track.top - self.scrollbar_drag_offset) / track_h).clamp(0.0, 1.0);
            self.scroll_target = frac * self.scroll_max;
            self.scroll_current = self.scroll_target;
            return (true, SettingsAction::None);
        }
        let prev_sb = self.scrollbar_hovered;
        self.scrollbar_hovered = self.scroll_max > 1.0
            && !theme::is_empty(self.last_snapshot.scrollbar_track)
            && theme::contains(
                theme::rect(
                    self.last_snapshot.scrollbar_track.left - 6.0,
                    self.last_snapshot.scrollbar_track.top,
                    self.last_snapshot.scrollbar_track.right + 4.0,
                    self.last_snapshot.scrollbar_track.bottom,
                ),
                dip_x,
                dip_y,
            );
        if let Some(mut scrub) = self.active_scrub.clone() {
            let dx = dip_x - scrub.start_x;
            if dx.abs() >= 3.0 || scrub.dragged {
                scrub.dragged = true;
                let px_per_step = if scrub.max_val > 1000 { 3.0 } else { 5.0 };
                let steps = (dx / px_per_step).trunc() as i64;
                let next_val = (scrub.start_val + steps * scrub.step)
                    .clamp(scrub.min_val, scrub.max_val);
                let id = scrub.id;
                self.active_scrub = Some(scrub);
                let action = self.apply_numeric_value(id, next_val, settings);
                return (true, action);
            }
            return (false, SettingsAction::None);
        }
        (self.on_mouse_move(dip_x, dip_y) || self.scrollbar_hovered != prev_sb, SettingsAction::None)
    }

    pub fn on_mouse_up(&mut self, settings: &mut Settings) -> SettingsAction {
        self.pressed_id = None;
        if self.active_slider.take().is_some() {
            return SettingsAction::Changed {
                render_mode_changed: false,
                language_changed: false,
                theme_changed: false,
            };
        }
        if self.dd_scroll_dragging {
            self.dd_scroll_dragging = false;
            return SettingsAction::None;
        }
        if self.scrollbar_dragging {
            self.scrollbar_dragging = false;
            return SettingsAction::None;
        }
        let Some(scrub) = self.active_scrub.take() else {
            return SettingsAction::None;
        };
        if scrub.dragged {
            let _ = settings;
            return SettingsAction::Changed {
                render_mode_changed: false,
                language_changed: false,
                theme_changed: scrub.id == SettingId::FontSizePt,
            };
        }
        self.editing_id = Some(scrub.id);
        SettingsAction::StartInlineEdit {
            id: scrub.id,
            rect_dip: scrub.edit_rect,
            initial_text: scrub.initial_text,
        }
    }

    /// High-resolution Precision Trackpad & mouse-wheel handler.
    /// Fractional trackpad deltas (`wheel_delta.abs() < 120`) scroll 1:1 immediately with zero
    /// dropped events, while notched mouse wheels (`>= 120`) use smooth inertia.
    pub fn on_mouse_wheel_exact(
        &mut self,
        dip_x: f32,
        dip_y: f32,
        wheel_delta: i32,
        settings: &mut Settings,
    ) -> (bool, SettingsAction) {
        if wheel_delta == 0 {
            return (false, SettingsAction::None);
        }
        let is_trackpad = wheel_delta.abs() < 120;
        let notches = wheel_delta as f32 / 120.0;
        if self.open_dropdown.is_some() {
            let step = if wheel_delta > 0 { 1 } else { -1 };
            return (self.on_mouse_wheel(step), SettingsAction::None);
        }
        if !is_trackpad && theme::contains(self.last_snapshot.content_viewport, dip_x, dip_y) {
            let steps = wheel_delta / 120;
            if steps != 0 {
                let y_content = dip_y + self.scroll_current;
                for row in self.last_snapshot.rows.clone() {
                    if let SettingRowKind::ComboInput {
                        id,
                        value,
                        disabled_reason,
                        ..
                    } = row.kind
                    {
                        if disabled_reason.is_none()
                            && theme::contains(row.control_rect, dip_x, y_content)
                        {
                            if let Some((min_val, max_val, step)) = Self::numeric_bounds(id) {
                                let cur = value
                                    .trim()
                                    .chars()
                                    .take_while(|c| c.is_ascii_digit())
                                    .collect::<String>()
                                    .parse::<i64>()
                                    .unwrap_or(min_val)
                                    .clamp(min_val, max_val);
                                let next = (cur + (steps as i64) * step).clamp(min_val, max_val);
                                let action = self.apply_numeric_value(id, next, settings);
                                return (true, action);
                            }
                        }
                    }
                }
            }
        }
        let delta_dip = -notches * 96.0;
        self.scroll_target = (self.scroll_target + delta_dip).clamp(0.0, self.scroll_max);
        if is_trackpad {
            // 1:1 low-latency tracking for Windows Precision Trackpads (like native Win11 Settings).
            self.scroll_current = self.scroll_target;
            return (true, SettingsAction::None);
        }
        (false, SettingsAction::None)
    }

    pub fn on_mouse_wheel_with_settings(
        &mut self,
        dip_x: f32,
        dip_y: f32,
        steps: i32,
        settings: &mut Settings,
    ) -> (bool, SettingsAction) {
        if self.open_dropdown.is_some() {
            return (self.on_mouse_wheel(steps), SettingsAction::None);
        }
        if theme::contains(self.last_snapshot.content_viewport, dip_x, dip_y) {
            let y_content = dip_y + self.scroll_current;
            for row in self.last_snapshot.rows.clone() {
                if let SettingRowKind::ComboInput {
                    id,
                    value,
                    disabled_reason,
                    ..
                } = row.kind
                {
                    if disabled_reason.is_none()
                        && theme::contains(row.control_rect, dip_x, y_content)
                    {
                        if let Some((min_val, max_val, step)) = Self::numeric_bounds(id) {
                            let cur = value
                                .trim()
                                .chars()
                                .take_while(|c| c.is_ascii_digit())
                                .collect::<String>()
                                .parse::<i64>()
                                .unwrap_or(min_val)
                                .clamp(min_val, max_val);
                            let next = (cur + (steps as i64) * step).clamp(min_val, max_val);
                            let action = self.apply_numeric_value(id, next, settings);
                            return (true, action);
                        }
                    }
                }
            }
        }
        self.scroll_by(-(steps as f32) * 96.0);
        (false, SettingsAction::None)
    }

    pub fn on_mouse_wheel(&mut self, steps: i32) -> bool {
        if let Some(mut dd) = self.open_dropdown.clone() {
            let len = dd.options.len();
            if len > 0 {
                let pop_rc = self.dropdown_popup_rect(&dd);
                let vis = (((theme::height(pop_rc) - 8.0) / 32.0).round() as usize).clamp(1, len);
                let max_off = len.saturating_sub(vis);
                if max_off > 0 {
                    // Scroll list directly by 2 rows per wheel notch (or 1 on small steps)
                    let step_rows: isize = if steps > 0 { -2 } else { 2 };
                    let next_off = (dd.scroll_offset as isize + step_rows).clamp(0, max_off as isize) as usize;
                    dd.scroll_offset = next_off;
                } else {
                    let cur = dd.hovered_opt.unwrap_or(dd.selected) as isize;
                    let delta: isize = if steps > 0 { -1 } else { 1 };
                    let next = (cur + delta).clamp(0, (len - 1) as isize) as usize;
                    dd.hovered_opt = Some(next);
                }
                self.open_dropdown = Some(dd);
            }
            return true;
        }
        self.scroll_by(-(steps as f32) * 96.0);
        false
    }

    pub fn on_mouse_move(&mut self, dip_x: f32, dip_y: f32) -> bool {
        let prev_id = self.hovered_id;
        let prev_nav = self.hovered_nav;
        let prev_opt = self.open_dropdown.as_ref().and_then(|d| d.hovered_opt);
        let prev_dd_sb = self.dd_scroll_hovered;

        if let Some(cp_copy) = self.open_color_picker.clone() {
            let pop_rc = Self::color_picker_popup_rect(&cp_copy, self.last_snapshot.footer_rect.top);
            let sw = 28.0f32;
            let gap = 6.0f32;
            let gx = pop_rc.left + 10.0;
            let gy = pop_rc.top + 10.0;
            let mut hov_sw = None;
            for i in 0..COLOR_PICKER_SWATCHES.len() {
                let col = (i % 6) as f32;
                let row = (i / 6) as f32;
                let sr = theme::rect(
                    gx + col * (sw + gap),
                    gy + row * (sw + gap),
                    gx + col * (sw + gap) + sw,
                    gy + row * (sw + gap) + sw,
                );
                if theme::contains(sr, dip_x, dip_y) {
                    hov_sw = Some(i);
                    break;
                }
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
            let hov_more = theme::contains(more_rc, dip_x, dip_y);
            let hov_clear = theme::contains(clear_rc, dip_x, dip_y);
            let changed = cp_copy.hovered_swatch != hov_sw
                || cp_copy.hovered_more != hov_more
                || cp_copy.hovered_clear != hov_clear;
            if let Some(cp) = self.open_color_picker.as_mut() {
                cp.hovered_swatch = hov_sw;
                cp.hovered_more = hov_more;
                cp.hovered_clear = hov_clear;
            }
            return changed;
        }

        if let Some(dd_copy) = self.open_dropdown.clone() {
            let pop_rc = self.dropdown_popup_rect(&dd_copy);
            let sb = self.dropdown_scrollbar_rects(&dd_copy);
            self.dd_scroll_hovered = sb
                .as_ref()
                .map(|(_, tr, _)| theme::contains(*tr, dip_x, dip_y))
                .unwrap_or(false);
            let item_h = 32.0f32;
            let vis = sb
                .as_ref()
                .map(|(v, _, _)| *v)
                .unwrap_or_else(|| dd_copy.visible_count());
            let start = dd_copy.scroll_offset.min(dd_copy.options.len().saturating_sub(vis));
            let content_right = if sb.is_some() { pop_rc.right - 14.0 } else { pop_rc.right };
            let next_opt = if theme::contains(
                theme::rect(pop_rc.left, pop_rc.top, content_right, pop_rc.bottom),
                dip_x,
                dip_y,
            ) {
                let slot = ((dip_y - pop_rc.top - 4.0) / item_h).floor() as isize;
                let idx = start as isize + slot;
                if slot >= 0 && (slot as usize) < vis && idx >= 0 && (idx as usize) < dd_copy.options.len() {
                    Some(idx as usize)
                } else {
                    None
                }
            } else {
                None
            };
            if let Some(dd) = self.open_dropdown.as_mut() {
                dd.hovered_opt = next_opt;
            }
            return next_opt != prev_opt || self.dd_scroll_hovered != prev_dd_sb;
        }
        self.dd_scroll_hovered = false;

        self.hovered_id = None;
        self.hovered_nav = None;

        if theme::contains(self.last_snapshot.back_rect, dip_x, dip_y) {
            self.hovered_id = Some(SettingId::BackButton);
        } else if theme::contains(self.last_snapshot.restore_rect, dip_x, dip_y) {
            self.hovered_id = Some(SettingId::RestoreDefaults);
        } else {
            for (i, r) in self.last_snapshot.nav_item_rects.iter().enumerate() {
                if theme::contains(*r, dip_x, dip_y) {
                    self.hovered_nav = Some(i);
                    break;
                }
            }
            if self.hovered_nav.is_none()
                && theme::contains(self.last_snapshot.content_viewport, dip_x, dip_y)
            {
                let y_content = dip_y + self.scroll_current;
                for row in &self.last_snapshot.rows {
                    match &row.kind {
                        SettingRowKind::Toggle { id, disabled_reason, .. }
                        | SettingRowKind::Dropdown { id, disabled_reason, .. }
                        | SettingRowKind::TextInput { id, disabled_reason, .. }
                        | SettingRowKind::ActionButton { id, disabled_reason, .. } => {
                            if disabled_reason.is_none()
                                && theme::contains(row.card_rect, dip_x, y_content)
                            {
                                self.hovered_id = Some(*id);
                                break;
                            }
                        }
                            SettingRowKind::ComboInput { id, disabled_reason, .. } => {
                            if disabled_reason.is_none()
                                && theme::contains(row.card_rect, dip_x, y_content)
                            {
                                self.hovered_id = Some(*id);
                                break;
                            }
                        }
                    SettingRowKind::TextWithBrowse { id, browse_id, .. } => {
                            if theme::contains(row.aux_rect, dip_x, y_content) {
                                self.hovered_id = Some(*browse_id);
                                break;
                            } else if theme::contains(row.card_rect, dip_x, y_content) {
                                self.hovered_id = Some(*id);
                                break;
                            }
                        }
                        SettingRowKind::ChipRow { chips } => {
                            for (idx, cr) in row.chip_rects.iter().enumerate() {
                                if theme::contains(*cr, dip_x, y_content) {
                                    if let Some((cid, _)) = chips.get(idx) {
                                        self.hovered_id = Some(*cid);
                                    }
                                    break;
                                }
                            }
                        }
                        SettingRowKind::DatePickerButton { id, .. } => {
                            if theme::contains(row.card_rect, dip_x, y_content) {
                                self.hovered_id = Some(*id);
                                break;
                            }
                        }
                        SettingRowKind::DrivePickerCard { .. } => {
                            let btn_ids = [
                                SettingId::DriveAddParallel,
                                SettingId::DriveAddGroup,
                                SettingId::DriveRefresh,
                            ];
                            let mut hit = false;
                            for (idx, br) in row.drive_btn_rects.iter().enumerate() {
                                if theme::contains(*br, dip_x, y_content) {
                                    self.hovered_id = Some(btn_ids[idx]);
                                    hit = true;
                                    break;
                                }
                            }
                            if !hit {
                                for (idx, dr) in row.drive_row_rects.iter().enumerate() {
                                    if theme::contains(*dr, dip_x, y_content) {
                                        self.hovered_id = Some(SettingId::DriveItem(idx as u8));
                                        hit = true;
                                        break;
                                    }
                                }
                            }
                            if hit {
                                break;
                            }
                        }
                        SettingRowKind::Slider { id, .. } => {
                            let hit_rect = theme::rect(
                                row.control_rect.left - 8.0,
                                row.control_rect.top - 6.0,
                                row.control_rect.right + 8.0,
                                row.control_rect.bottom + 6.0,
                            );
                            if theme::contains(hit_rect, dip_x, y_content) {
                                self.hovered_id = Some(*id);
                                break;
                            }
                        }
                        SettingRowKind::PresetGrid { .. } => {
                            let ids = [
                                SettingId::PresetBalanced,
                                SettingId::PresetNvme,
                                SettingId::PresetHdd,
                                SettingId::PresetNas,
                                SettingId::PresetCustom,
                            ];
                            for (idx, pr) in row.preset_rects.iter().enumerate() {
                                if theme::contains(*pr, dip_x, y_content) {
                                    self.hovered_id = Some(ids[idx]);
                                    break;
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        self.hovered_id != prev_id || self.hovered_nav != prev_nav
    }

    /// Computes the viewport rectangle for the custom color swatch popover (auto-flips above
    /// the anchor when near the footer).
    pub fn color_picker_popup_rect(cp: &OpenColorPicker, footer_top: f32) -> D2D_RECT_F {
        let pop_w = 218.0f32.max(cp.anchor.right - cp.anchor.left);
        let pop_h = 114.0f32;
        let max_bot = (footer_top - 6.0).max(200.0);
        let min_top = theme::K_FLUENT_TITLE_BAR_HEIGHT + 6.0;
        let below_top = cp.anchor.bottom + 4.0;
        let top = if below_top + pop_h <= max_bot {
            below_top
        } else {
            (cp.anchor.top - 4.0 - pop_h).max(min_top)
        };
        let left = (cp.anchor.right - pop_w).max(16.0);
        theme::rect(left, top, left + pop_w, top + pop_h)
    }

    /// Handles a Win32 `WM_KEYDOWN` while a `Shortcut*` row is in key-chord capture mode.
    /// Returns `Some(SettingsAction)` if the key was consumed (`Esc` cancels; valid chord commits).
    pub fn handle_shortcut_key(
        &mut self,
        vk: u32,
        ctrl: bool,
        shift: bool,
        alt: bool,
        settings: &mut Settings,
    ) -> Option<SettingsAction> {
        let id = self.capturing_shortcut?;
        // Esc cancels capture without changing the saved shortcut.
        if vk == 0x1B {
            self.capturing_shortcut = None;
            return Some(SettingsAction::None);
        }
        // Ignore bare modifier presses while waiting for the primary key.
        let Some(chord) = format_shortcut_chord(vk, ctrl, shift, alt) else {
            return Some(SettingsAction::None);
        };
        self.capturing_shortcut = None;
        self.editing_id = Some(id);
        Some(self.commit_inline_edit(&chord, settings))
    }

    pub fn on_click(
        &mut self,
        dip_x: f32,
        dip_y: f32,
        settings: &mut Settings,
        reduced_motion: bool,
    ) -> SettingsAction {
        self.focus_visible = false;

        if let Some(cp) = self.open_color_picker.clone() {
            let pop_rc = Self::color_picker_popup_rect(&cp, self.last_snapshot.footer_rect.top);
            self.open_color_picker = None;
            if theme::contains(pop_rc, dip_x, dip_y) {
                // 2x6 swatch grid at top of popover
                let sw = 28.0f32;
                let gap = 6.0f32;
                let gx = pop_rc.left + 10.0;
                let gy = pop_rc.top + 10.0;
                for (i, hex) in COLOR_PICKER_SWATCHES.iter().enumerate() {
                    let col = (i % 6) as f32;
                    let row = (i / 6) as f32;
                    let sr = theme::rect(
                        gx + col * (sw + gap),
                        gy + row * (sw + gap),
                        gx + col * (sw + gap) + sw,
                        gy + row * (sw + gap) + sw,
                    );
                    if theme::contains(sr, dip_x, dip_y) {
                        self.editing_id = Some(cp.id);
                        return self.commit_inline_edit(hex, settings);
                    }
                }
                // Bottom action row: More Colors... (left) | Clear (right)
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
                if theme::contains(more_rc, dip_x, dip_y) {
                    return SettingsAction::OpenNativeColorPicker {
                        id: cp.id,
                        initial_hex: cp.current_hex,
                    };
                }
                if theme::contains(clear_rc, dip_x, dip_y) {
                    self.editing_id = Some(cp.id);
                    return self.commit_inline_edit("", settings);
                }
            }
            return SettingsAction::None;
        }

        self.capturing_shortcut = None;

        if let Some(dd) = self.open_dropdown.clone() {
            let pop_rc = self.dropdown_popup_rect(&dd);
            let sb = self.dropdown_scrollbar_rects(&dd);
            let vis = sb
                .as_ref()
                .map(|(v, _, _)| *v)
                .unwrap_or_else(|| dd.visible_count());
            let item_h = 32.0f32;
            let start = dd.scroll_offset.min(dd.options.len().saturating_sub(vis));
            self.open_dropdown = None;
            self.dd_scroll_hovered = false;
            self.dd_scroll_dragging = false;
            if theme::contains(pop_rc, dip_x, dip_y) {
                let slot = ((dip_y - pop_rc.top - 4.0) / item_h).floor() as isize;
                let idx = start as isize + slot;
                if slot >= 0 && (slot as usize) < vis && idx >= 0 && (idx as usize) < dd.options.len() {
                    return self.apply_dropdown_choice(dd.id, idx as usize, settings);
                }
            }
            return SettingsAction::None;
        }

        if theme::contains(self.last_snapshot.back_rect, dip_x, dip_y) {
            self.editing_id = None;
            return SettingsAction::Back;
        }
        if theme::contains(self.last_snapshot.restore_rect, dip_x, dip_y) {
            self.editing_id = None;
            *settings = Settings::defaults();
            self.saved_flash_t = 1.0;
            return SettingsAction::Changed {
                render_mode_changed: false,
                language_changed: true,
                theme_changed: true,
            };
        }
        for (i, r) in self.last_snapshot.nav_item_rects.clone().iter().enumerate() {
            if theme::contains(*r, dip_x, dip_y) {
                self.switch_page(i, reduced_motion);
                return SettingsAction::EndInlineEdit;
            }
        }

        if theme::contains(self.last_snapshot.content_viewport, dip_x, dip_y) {
            let y_content = dip_y + self.scroll_current;
            let rows = self.last_snapshot.rows.clone();
            for row in rows {
                match row.kind {
                    SettingRowKind::Toggle { id, disabled_reason, .. } => {
                        if disabled_reason.is_none()
                            && theme::contains(row.card_rect, dip_x, y_content)
                        {
                            self.focused_id = Some(id);
                            self.editing_id = None;
                            return self.activate_id(id, settings);
                        }
                    }
                    SettingRowKind::Dropdown {
                        id,
                        options,
                        selected,
                        disabled_reason,
                        ..
                    } => {
                        if disabled_reason.is_none()
                            && (theme::contains(row.control_rect, dip_x, y_content)
                                || theme::contains(row.card_rect, dip_x, y_content))
                        {
                            self.focused_id = Some(id);
                            self.editing_id = None;
                            let mut anchor = row.control_rect;
                            anchor.top -= self.scroll_current;
                            anchor.bottom -= self.scroll_current;
                            let vis = options.len().clamp(1, OpenDropdown::MAX_VISIBLE);
                            let max_off = options.len().saturating_sub(vis);
                            self.open_dropdown = Some(OpenDropdown {
                                id,
                                anchor,
                                options,
                                selected,
                                hovered_opt: Some(selected),
                                scroll_offset: selected
                                    .saturating_sub(OpenDropdown::MAX_VISIBLE / 2)
                                    .min(max_off),
                            });
                            return SettingsAction::EndInlineEdit;
                        }
                    }
                    SettingRowKind::TextInput {
                        id,
                        value,
                        disabled_reason,
                        ..
                    } => {
                        if disabled_reason.is_none()
                            && (theme::contains(row.control_rect, dip_x, y_content)
                                || theme::contains(row.card_rect, dip_x, y_content))
                        {
                            self.focused_id = Some(id);
                            if id.is_shortcut() {
                                self.editing_id = None;
                                self.capturing_shortcut = Some(id);
                                return SettingsAction::EndInlineEdit;
                            }
                            let r = row.control_rect;
                            if id.is_color_hex() && (dip_x <= r.left + 34.0 || dip_x >= r.right - 34.0) {
                                self.editing_id = None;
                                self.open_dropdown = None;
                                let anchor = theme::rect(
                                    r.left,
                                    r.top - self.scroll_current,
                                    r.right,
                                    r.bottom - self.scroll_current,
                                );
                                self.open_color_picker = Some(OpenColorPicker {
                                    id,
                                    anchor,
                                    current_hex: value,
                                    hovered_swatch: None,
                                    hovered_more: false,
                                    hovered_clear: false,
                                });
                                return SettingsAction::EndInlineEdit;
                            }
                            self.editing_id = Some(id);
                            let initial_text = if value == tf("settings.filter.date_unset") {
                                String::new()
                            } else {
                                value
                            };
                            let left_pad = if id.is_color_hex() { 34.0 } else { 4.0 };
                            let right_pad = if id.is_color_hex() { 34.0 } else { 4.0 };
                            return SettingsAction::StartInlineEdit {
                                id,
                                rect_dip: [
                                    r.left + left_pad,
                                    r.top - self.scroll_current + 4.0,
                                    r.right - right_pad,
                                    r.bottom - self.scroll_current - 4.0,
                                ],
                                initial_text,
                            };
                        }
                    }
                    SettingRowKind::ComboInput {
                        id,
                        value,
                        presets,
                        disabled_reason,
                        ..
                    } => {
                        if disabled_reason.is_none()
                            && (theme::contains(row.control_rect, dip_x, y_content)
                                || theme::contains(row.card_rect, dip_x, y_content))
                        {
                            self.focused_id = Some(id);
                            self.focus_zone = FocusZone::Content;
                            // Clicking the right-hand arrow zone (or card body outside text box) opens the preset dropdown list;
                            // clicking the left text area starts inline typing.
                            let click_text_area = theme::contains(row.control_rect, dip_x, y_content)
                                && !theme::contains(row.aux_rect, dip_x, y_content);
                            if click_text_area {
                                self.editing_id = Some(id);
                                return SettingsAction::StartInlineEdit {
                                    id,
                                    rect_dip: [
                                        row.control_rect.left + 4.0,
                                        row.control_rect.top - self.scroll_current + 4.0,
                                        row.aux_rect.left - 2.0,
                                        row.control_rect.bottom - self.scroll_current - 4.0,
                                    ],
                                    initial_text: value,
                                };
                            } else {
                                self.editing_id = None;
                                let mut anchor = row.control_rect;
                                anchor.top -= self.scroll_current;
                                anchor.bottom -= self.scroll_current;
                                let sel = presets
                                    .iter()
                                    .position(|p| {
                                        p.split_whitespace().next().unwrap_or(p) == value.as_str()
                                    })
                                    .unwrap_or(0);
                                self.open_dropdown = Some(OpenDropdown {
                                    id,
                                    anchor,
                                    options: presets,
                                    selected: sel,
                                    hovered_opt: Some(sel),
                                    scroll_offset: sel.saturating_sub(OpenDropdown::MAX_VISIBLE / 2),
                                });
                                return SettingsAction::EndInlineEdit;
                            }
                        }
                    }
                    SettingRowKind::TextWithBrowse {
                        id,
                        browse_id,
                        value,
                        ..
                    } => {
                        if theme::contains(row.aux_rect, dip_x, y_content) {
                            self.focused_id = Some(browse_id);
                            self.editing_id = None;
                            return self.activate_id(browse_id, settings);
                        } else if theme::contains(row.control_rect, dip_x, y_content)
                            || theme::contains(row.card_rect, dip_x, y_content)
                        {
                            self.focused_id = Some(id);
                            self.editing_id = Some(id);
                            let r = row.control_rect;
                            return SettingsAction::StartInlineEdit {
                                id,
                                rect_dip: [
                                    r.left + 4.0,
                                    r.top - self.scroll_current + 4.0,
                                    r.right - 4.0,
                                    r.bottom - self.scroll_current - 4.0,
                                ],
                                initial_text: value,
                            };
                        }
                    }
                    SettingRowKind::ActionButton {
                        id,
                        disabled_reason,
                        ..
                    } => {
                        if disabled_reason.is_none()
                            && (theme::contains(row.control_rect, dip_x, y_content)
                                || theme::contains(row.card_rect, dip_x, y_content))
                        {
                            self.focused_id = Some(id);
                            self.editing_id = None;
                            return self.activate_id(id, settings);
                        }
                    }
                    SettingRowKind::ChipRow { chips } => {
                        for (idx, cr) in row.chip_rects.iter().enumerate() {
                            if theme::contains(*cr, dip_x, y_content) {
                                if let Some((cid, _)) = chips.get(idx) {
                                    self.focused_id = Some(*cid);
                                    self.editing_id = None;
                                    return self.activate_id(*cid, settings);
                                }
                            }
                        }
                    }
                    SettingRowKind::DatePickerButton { id, .. } => {
                        if theme::contains(row.control_rect, dip_x, y_content)
                            || theme::contains(row.card_rect, dip_x, y_content)
                        {
                            self.focused_id = Some(id);
                            self.focus_zone = FocusZone::Content;
                            self.editing_id = None;
                            return self.activate_id(id, settings);
                        }
                    }
                    SettingRowKind::DrivePickerCard { .. } => {
                        let btn_ids = [
                            SettingId::DriveAddParallel,
                            SettingId::DriveAddGroup,
                            SettingId::DriveRefresh,
                        ];
                        for (idx, br) in row.drive_btn_rects.iter().enumerate() {
                            if theme::contains(*br, dip_x, y_content) {
                                self.focused_id = Some(btn_ids[idx]);
                                self.focus_zone = FocusZone::Content;
                                self.editing_id = None;
                                return self.activate_id(btn_ids[idx], settings);
                            }
                        }
                        for (idx, dr) in row.drive_row_rects.iter().enumerate() {
                            if theme::contains(*dr, dip_x, y_content) {
                                let did = SettingId::DriveItem(idx as u8);
                                self.focused_id = Some(did);
                                self.focus_zone = FocusZone::Content;
                                self.editing_id = None;
                                return self.activate_id(did, settings);
                            }
                        }
                    }
                    SettingRowKind::PresetGrid { .. } => {
                        let ids = [
                            SettingId::PresetBalanced,
                            SettingId::PresetNvme,
                            SettingId::PresetHdd,
                            SettingId::PresetNas,
                            SettingId::PresetCustom,
                        ];
                        for (idx, pr) in row.preset_rects.iter().enumerate() {
                            if theme::contains(*pr, dip_x, y_content) {
                                self.focused_id = Some(ids[idx]);
                                self.editing_id = None;
                                return self.activate_id(ids[idx], settings);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        if self.editing_id.is_some() {
            self.editing_id = None;
            return SettingsAction::EndInlineEdit;
        }
        SettingsAction::None
    }

    pub fn commit_inline_edit(&mut self, text: &str, settings: &mut Settings) -> SettingsAction {
        let Some(id) = self.editing_id.take() else {
            return SettingsAction::None;
        };
        let trimmed = text.trim();
        if let Some((min_v, max_v, _)) = Self::numeric_bounds(id) {
            let digits: String = trimmed.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(parsed) = digits.parse::<i64>() {
                return self.apply_numeric_value(id, parsed.clamp(min_v, max_v), settings);
            }
            return SettingsAction::None;
        }
        let mut theme_changed = false;
        match id {
            SettingId::DefaultDestDir => settings.default_destination_dir = trimmed.to_owned(),
            SettingId::ShortcutNewTransfer => settings.shortcut_new_transfer = trimmed.to_owned(),
            SettingId::ShortcutOpenSettings => settings.shortcut_open_settings = trimmed.to_owned(),
            SettingId::ShortcutToggleConsole => settings.shortcut_toggle_console = trimmed.to_owned(),
            SettingId::ShortcutToggleGraph => settings.shortcut_toggle_graph = trimmed.to_owned(),
            SettingId::ShortcutEditPath => settings.shortcut_edit_path = trimmed.to_owned(),
            SettingId::GlobalHotkey => {
                match crate::platform::hotkey::parse_hotkey_chord(trimmed) {
                    Ok(chord) => {
                        settings.global_hotkey = crate::platform::hotkey::format_hotkey_chord(chord);
                    }
                    Err(err) => {
                        self.validation_toast = Some(err);
                    }
                }
            }
            SettingId::IncludeFilter => settings.filter_include_files = trimmed.to_owned(),
            SettingId::ExcludeFiles => settings.filter_exclude_files = trimmed.to_owned(),
            SettingId::ExcludeFolders => settings.filter_exclude_folders = trimmed.to_owned(),
            SettingId::FilterFromDate => {
                match crate::core::user_validation::validate_iso_date_input(trimmed) {
                    Ok(v) => settings.filter_from_date = v,
                    Err(err) => {
                        self.validation_toast = Some(crate::ui::i18n::fill_template(
                            crate::ui::i18n::t(err.i18n_key),
                            &[&err.detail],
                        ));
                    }
                }
            }
            SettingId::FilterToDate => {
                match crate::core::user_validation::validate_iso_date_input(trimmed) {
                    Ok(v) => settings.filter_to_date = v,
                    Err(err) => {
                        self.validation_toast = Some(crate::ui::i18n::fill_template(
                            crate::ui::i18n::t(err.i18n_key),
                            &[&err.detail],
                        ));
                    }
                }
            }
            SettingId::PostCommand => settings.post_command = trimmed.to_owned(),
            SettingId::WebhookUrl => settings.webhook_url = trimmed.to_owned(),
            SettingId::LogPath => settings.log_path = trimmed.to_owned(),
            SettingId::BackgroundImage => settings.background_image = trimmed.to_owned(),
            SettingId::CustomCanvasColor
            | SettingId::CustomSurfaceColor
            | SettingId::CustomSidebarColor
            | SettingId::CustomAccentHex => {
                // Snapshot the previously active preset's 4 colors before switching to Custom
                // so changing 1 color preserves the other 3 colors seamlessly.
                let is_dark = !settings.theme_mode.eq_ignore_ascii_case("light");
                let base = theme::preset_theme_colors(&settings.color_theme_preset, is_dark);
                if settings.color_theme_preset != "custom" {
                    if theme::parse_hex_rgb(&settings.custom_canvas_color).is_none() {
                        settings.custom_canvas_color = theme::rgb_to_hex(base.canvas);
                    }
                    if theme::parse_hex_rgb(&settings.custom_surface_color).is_none() {
                        settings.custom_surface_color = theme::rgb_to_hex(base.surface);
                    }
                    if theme::parse_hex_rgb(&settings.custom_sidebar_color).is_none() {
                        settings.custom_sidebar_color = theme::rgb_to_hex(base.sidebar);
                    }
                    if theme::parse_hex_rgb(&settings.custom_accent_hex).is_none() {
                        let acc_rgb = theme::parse_hex_rgb(&settings.accent_color)
                            .unwrap_or(base.accent);
                        settings.custom_accent_hex = theme::rgb_to_hex(acc_rgb);
                    }
                }
                let normalized = match crate::core::user_validation::validate_hex_color_input(trimmed) {
                    Ok(v) => v,
                    Err(err) => {
                        self.validation_toast = Some(crate::ui::i18n::fill_template(
                            crate::ui::i18n::t(err.i18n_key),
                            &[&err.detail],
                        ));
                        return SettingsAction::None;
                    }
                };
                match id {
                    SettingId::CustomCanvasColor => settings.custom_canvas_color = normalized,
                    SettingId::CustomSurfaceColor => settings.custom_surface_color = normalized,
                    SettingId::CustomSidebarColor => settings.custom_sidebar_color = normalized,
                    SettingId::CustomAccentHex => settings.custom_accent_hex = normalized,
                    _ => {}
                }
                if !trimmed.is_empty() {
                    settings.color_theme_preset = "custom".to_owned();
                }
                theme_changed = true;
            }
            SettingId::UpdateFeedUrl => settings.update_feed_url = trimmed.to_owned(),
            SettingId::ParallelDrives => settings.parallel_drives = trimmed.to_ascii_uppercase(),
            SettingId::DriveGroups => settings.drive_groups = trimmed.to_ascii_uppercase(),
            SettingId::LanBoreServer => {
                settings.lan_relay_server = if trimmed.is_empty() {
                    "bore.pub".to_owned()
                } else {
                    trimmed.to_owned()
                };
            }
            SettingId::LanHotspotPassword => {
                if trimmed.is_empty()
                    || crate::p2p::validate_hotspot_password(trimmed).is_ok()
                {
                    settings.hotspot_custom_password = trimmed.to_owned();
                } else {
                    self.validation_toast = Some(
                        crate::ui::i18n::t("validation.err.hotspot_pw").to_owned(),
                    );
                }
            }
            SettingId::LanGoogleDriveFolder => {
                settings.google_drive_folder_name = if trimmed.is_empty() {
                    "SuperCopy".to_owned()
                } else {
                    trimmed.to_owned()
                };
            }
            _ => return SettingsAction::None,
        }
        self.saved_flash_t = 1.0;
        let _ = &mut theme_changed;
        SettingsAction::Changed {
            render_mode_changed: false,
            language_changed: false,
            theme_changed,
        }
    }

    pub fn on_key_down(
        &mut self,
        vk: u16,
        ctrl: bool,
        shift: bool,
        settings: &mut Settings,
        reduced_motion: bool,
    ) -> SettingsAction {
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            VK_DOWN, VK_ESCAPE, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SPACE, VK_TAB,
            VK_UP,
        };

        if let Some(mut dd) = self.open_dropdown.clone() {
            if vk == VK_ESCAPE.0 {
                self.open_dropdown = None;
                return SettingsAction::None;
            }
            if vk == VK_DOWN.0 || vk == VK_RIGHT.0 {
                let next = dd
                    .hovered_opt
                    .map(|i| (i + 1) % dd.options.len().max(1))
                    .unwrap_or(0);
                dd.hovered_opt = Some(next);
                dd.ensure_opt_visible(next);
                self.open_dropdown = Some(dd);
                return SettingsAction::None;
            }
            if vk == VK_UP.0 || vk == VK_LEFT.0 {
                let len = dd.options.len().max(1);
                let next = dd
                    .hovered_opt
                    .map(|i| (i + len - 1) % len)
                    .unwrap_or(len - 1);
                dd.hovered_opt = Some(next);
                dd.ensure_opt_visible(next);
                self.open_dropdown = Some(dd);
                return SettingsAction::None;
            }
            if vk == VK_RETURN.0 || vk == VK_SPACE.0 {
                let choice = dd.hovered_opt.unwrap_or(dd.selected);
                self.open_dropdown = None;
                return self.apply_dropdown_choice(dd.id, choice, settings);
            }
            return SettingsAction::None;
        }

        if vk == VK_ESCAPE.0 {
            if self.editing_id.is_some() {
                self.editing_id = None;
                return SettingsAction::EndInlineEdit;
            }
            return SettingsAction::Back;
        }

        if ctrl && (vk == VK_TAB.0 || vk == VK_NEXT.0 || vk == VK_PRIOR.0) {
            let delta: isize = if vk == VK_PRIOR.0 || (vk == VK_TAB.0 && shift) {
                -1
            } else {
                1
            };
            let next = ((self.active_page as isize + delta + SETTINGS_PAGE_COUNT as isize)
                % SETTINGS_PAGE_COUNT as isize) as usize;
            self.switch_page(next, reduced_motion);
            self.focus_visible = true;
            return SettingsAction::EndInlineEdit;
        }

        if vk == VK_PRIOR.0 {
            self.scroll_by(-240.0);
            return SettingsAction::None;
        }
        if vk == VK_NEXT.0 {
            self.scroll_by(240.0);
            return SettingsAction::None;
        }

        // Zone 1: Left Navigation Rail (Up/Down switch pages, Right/Enter enters content)
        if self.focus_zone == FocusZone::NavRail {
            self.focus_visible = true;
            if vk == VK_UP.0 || vk == VK_DOWN.0 {
                let delta: isize = if vk == VK_UP.0 { -1 } else { 1 };
                let next = ((self.active_page as isize + delta + SETTINGS_PAGE_COUNT as isize)
                    % SETTINGS_PAGE_COUNT as isize) as usize;
                self.switch_page(next, reduced_motion);
                self.focus_zone = FocusZone::NavRail;
                self.focus_visible = true;
                return SettingsAction::EndInlineEdit;
            }
            if vk == VK_RIGHT.0 || vk == VK_RETURN.0 || vk == VK_SPACE.0 || vk == VK_TAB.0 {
                self.focus_zone = FocusZone::Content;
                let ids = self.focusable_ids();
                if let Some(&first) = ids.first() {
                    self.focused_id = Some(first);
                    self.ensure_id_visible(first);
                }
                return SettingsAction::None;
            }
            return SettingsAction::None;
        }

        // Zone 2: Right Content Area
        if vk == VK_TAB.0 {
            let ids = self.focusable_ids();
            if ids.is_empty() {
                return SettingsAction::None;
            }
            self.focus_visible = true;
            let next_id = match self.focused_id.and_then(|f| ids.iter().position(|x| *x == f)) {
                Some(idx) if shift => ids[(idx + ids.len() - 1) % ids.len()],
                Some(idx) => ids[(idx + 1) % ids.len()],
                None if shift => ids[ids.len() - 1],
                None => ids[0],
            };
            self.focused_id = Some(next_id);
            self.ensure_id_visible(next_id);
            return SettingsAction::EndInlineEdit;
        }

        if vk == VK_DOWN.0 || vk == VK_UP.0 {
            let rows = self.focusable_rows();
            if !rows.is_empty() {
                self.focus_visible = true;
                let cur_pos = self.focused_id.and_then(|fid| {
                    rows.iter()
                        .enumerate()
                        .find_map(|(r, cols)| cols.iter().position(|x| *x == fid).map(|c| (r, c)))
                });
                let next_id = match cur_pos {
                    Some((r, c)) => {
                        let next_r = if vk == VK_UP.0 {
                            (r + rows.len() - 1) % rows.len()
                        } else {
                            (r + 1) % rows.len()
                        };
                        let col = c.min(rows[next_r].len().saturating_sub(1));
                        rows[next_r][col]
                    }
                    None => rows[0][0],
                };
                self.focused_id = Some(next_id);
                self.ensure_id_visible(next_id);
                return SettingsAction::None;
            }
        }

        if vk == VK_LEFT.0 || vk == VK_RIGHT.0 {
            self.focus_visible = true;
            let rows = self.focusable_rows();
            let Some(fid) = self.focused_id else {
                if vk == VK_LEFT.0 {
                    self.focus_zone = FocusZone::NavRail;
                } else if let Some(first) = rows.first().and_then(|r| r.first()) {
                    self.focused_id = Some(*first);
                    self.ensure_id_visible(*first);
                }
                return SettingsAction::None;
            };

            // Check horizontal position inside a multi-item row first (PresetGrid, ChipRow, TextWithBrowse, Drive buttons)
            if let Some((r, c)) = rows
                .iter()
                .enumerate()
                .find_map(|(r, cols)| cols.iter().position(|x| *x == fid).map(|c| (r, c)))
            {
                let cols = &rows[r];
                if cols.len() > 1 {
                    if vk == VK_RIGHT.0 && c + 1 < cols.len() {
                        let next_id = cols[c + 1];
                        self.focused_id = Some(next_id);
                        self.ensure_id_visible(next_id);
                        return SettingsAction::None;
                    }
                    if vk == VK_LEFT.0 {
                        if c > 0 {
                            let next_id = cols[c - 1];
                            self.focused_id = Some(next_id);
                            self.ensure_id_visible(next_id);
                            return SettingsAction::None;
                        }
                        self.focus_zone = FocusZone::NavRail;
                        return SettingsAction::None;
                    }
                    return SettingsAction::None;
                }
            }

            // Single-item row: Toggle (Left=Off/NavRail, Right=On), Dropdown (Left/Right cycles options), others (Left=NavRail)
            for row in self.last_snapshot.rows.clone() {
                match row.kind {
                    SettingRowKind::Toggle {
                        id,
                        checked,
                        disabled_reason,
                        ..
                    } if id == fid && disabled_reason.is_none() => {
                        if vk == VK_RIGHT.0 && !checked {
                            return self.activate_id(id, settings);
                        }
                        if vk == VK_LEFT.0 {
                            if checked {
                                return self.activate_id(id, settings);
                            }
                            self.focus_zone = FocusZone::NavRail;
                            return SettingsAction::None;
                        }
                        return SettingsAction::None;
                    }
                    SettingRowKind::Dropdown {
                        id,
                        options,
                        selected,
                        disabled_reason,
                        ..
                    } if id == fid && disabled_reason.is_none() && !options.is_empty() => {
                        let len = options.len();
                        let next = if vk == VK_RIGHT.0 {
                            (selected + 1) % len
                        } else {
                            (selected + len - 1) % len
                        };
                        return self.apply_dropdown_choice(id, next, settings);
                    }
                    SettingRowKind::Slider { id, value, .. } if id == fid => {
                        let step = if shift { 0.10 } else { 0.05 };
                        let next = if vk == VK_RIGHT.0 {
                            (value + step).clamp(0.0, 1.0)
                        } else {
                            (value - step).clamp(0.0, 1.0)
                        };
                        apply_slider_setting(id, next, settings);
                        self.saved_flash_t = 1.0;
                        return SettingsAction::SetGlassStrength(next);
                    }
                    _ => {}
                }
            }
            if vk == VK_LEFT.0 {
                self.focus_zone = FocusZone::NavRail;
            }
            return SettingsAction::None;
        }

        if vk == VK_SPACE.0 || vk == VK_RETURN.0 {
            self.focus_visible = true;
            if let Some(fid) = self.focused_id {
                return self.activate_id(fid, settings);
            }
            let ids = self.focusable_ids();
            if let Some(&first) = ids.first() {
                self.focused_id = Some(first);
                self.ensure_id_visible(first);
                return self.activate_id(first, settings);
            }
        }

        SettingsAction::None
    }

    fn apply_dropdown_choice(
        &mut self,
        id: SettingId,
        choice: usize,
        settings: &mut Settings,
    ) -> SettingsAction {
        let mut render_mode_changed = false;
        let mut language_changed = false;
        let mut theme_changed = false;
        match id {
            SettingId::Language => {
                let code = match choice {
                    1 => "zh-tw",
                    2 => "zh-hk",
                    3 => "zh-cn",
                    4 => "ja",
                    5 => "de",
                    _ => "en",
                };
                if !settings.language.eq_ignore_ascii_case(code) {
                    settings.language = code.to_owned();
                    language_changed = true;
                }
            }
            SettingId::ConflictPolicy => {
                settings.default_conflict_policy = match choice {
                    1 => ConflictPolicy::Overwrite,
                    2 => ConflictPolicy::Skip,
                    3 => ConflictPolicy::Rename,
                    4 => ConflictPolicy::OverwriteIfOlderOrDiff,
                    _ => ConflictPolicy::Ask,
                };
            }
            SettingId::DefaultMode => {
                let mode_opts = [
                    "Diff (No Overwrite)",
                    "Diff (Size/date)",
                    "Diff (Newer)",
                    "Copy (Overwrite all)",
                    "Sync (Size/date)",
                    "Move (Overwrite all)",
                    "Delete All",
                ];
                if let Some(m) = mode_opts.get(choice) {
                    settings.default_mode = (*m).to_owned();
                }
            }
            SettingId::SpeedDisplayMode => settings.speed_display_mode = (choice as u32).min(3),
            SettingId::InfoUpdateSpan => {
                settings.info_update_span_ms = match choice {
                    0 => 250,
                    1 => 500,
                    _ => 1000,
                };
            }
            SettingId::RenderMode => {
                let next = match choice {
                    1 => "cpu",
                    2 => "gpu",
                    _ => "hybrid",
                };
                if settings.render_mode != next {
                    settings.render_mode = next.to_owned();
                    render_mode_changed = true;
                }
            }
            SettingId::CpuAffinity => {
                settings.cpu_affinity = match choice {
                    1 => "one",
                    2 => "separate",
                    _ => "none",
                }
                .to_owned();
            }
            SettingId::HashAlgo => {
                settings.hash_algo = match choice {
                    1 => "sha256",
                    2 => "sha512",
                    3 => "md5",
                    4 => "sha1",
                    _ => "xxh64",
                }
                .to_owned();
            }
            SettingId::VerifyPerfect => settings.verify_perfect = choice == 1,
            SettingId::AtVerifyError => {
                settings.at_verify_error = match choice {
                    1 => "delete",
                    2 => "timestamp1980",
                    3 => "none",
                    _ => "rename",
                }
                .to_owned();
            }
            SettingId::DstMode => settings.dst_mode = (choice as u32).min(2),
            SettingId::SymlinkPolicy => {
                settings.symlink_policy = match choice {
                    1 => SymlinkPolicy::CopyAsLink,
                    2 => SymlinkPolicy::Follow,
                    _ => SymlinkPolicy::Skip,
                };
            }
            SettingId::OnCompletion => {
                settings.on_completion = match choice {
                    1 => CompletionAction::Notify,
                    2 => CompletionAction::RunCommand,
                    3 => CompletionAction::Sleep,
                    4 => CompletionAction::Shutdown,
                    _ => CompletionAction::None,
                };
            }
            SettingId::ShellCopyMode => {
                let smodes = [
                    "Diff (No Overwrite)",
                    "Diff (Size/date)",
                    "Diff (Newer)",
                    "Copy (Overwrite all)",
                    "Sync (Size/date)",
                ];
                if let Some(m) = smodes.get(choice) {
                    settings.shell_copy_mode = (*m).to_owned();
                }
            }
            SettingId::LogVerbosity => settings.log_verbosity = (choice as i32).clamp(0, 2),
            SettingId::CloudPolicy => {
                use crate::core::types::CloudPlaceholderPolicy::*;
                settings.cloud_placeholder_policy = match choice { 1 => Skip, 2 => Fail, _ => Hydrate };
            }
            SettingId::HddMode => {
                settings.hdd_mode = match choice {
                    1 => "same_hdd",
                    2 => "diff_hdd",
                    _ => "auto",
                }
                .to_owned();
            }
            SettingId::UncPolicy => settings.unc_policy = (choice as u32).min(2),
            SettingId::ThemeMode => {
                let next = match choice {
                    1 => "light",
                    2 => "dark",
                    _ => "system",
                };
                if settings.theme_mode != next {
                    settings.theme_mode = next.to_owned();
                    theme_changed = true;
                }
            }
            SettingId::BackdropMaterial => {
                settings.backdrop_material = match choice {
                    1 => "mica",
                    2 => "mica_alt",
                    3 => "acrylic",
                    4 => "solid",
                    _ => "liquid_glass",
                }
                .to_owned();
                settings.window_glass = settings.backdrop_material != "solid";
                theme_changed = true;
            }
            SettingId::PopupMaterial => {
                settings.popup_material = match choice {
                    1 => "acrylic",
                    2 => "solid",
                    _ => "auto",
                }
                .to_owned();
            }
            SettingId::AccentColor => {
                settings.accent_color = match choice {
                    1 => "#0EA5E9",
                    2 => "#0078D4",
                    3 => "#8B5CF6",
                    4 => "#EC4899",
                    5 => "#EF4444",
                    6 => "#F59E0B",
                    7 => "#10B981",
                    8 => "#14B8A6",
                    9 => "#64748B",
                    _ => "system",
                }
                .to_owned();
                settings.custom_accent_hex.clear();
                theme_changed = true;
            }
            SettingId::WanTransportPref => {
                settings.wan_transport_pref = match choice {
                    1 => "bbr_direct",
                    2 => "http3_quic",
                    3 => "http2_443",
                    _ => "auto",
                }
                .to_owned();
            }
            SettingId::FontFamily => {
                if choice == 0 {
                    settings.custom_font_name.clear();
                    theme_changed = true;
                } else if let Some(f) = self.installed_fonts.get(choice - 1) {
                    settings.custom_font_name = f.clone();
                    theme_changed = true;
                } else {
                    let families = [
                        "Segoe UI Variable",
                        "Segoe UI",
                        "Microsoft JhengHei UI",
                        "Microsoft YaHei UI",
                        "Meiryo UI",
                    ];
                    if let Some(f) = families.get(choice - 1) {
                        settings.custom_font_name = (*f).to_owned();
                        theme_changed = true;
                    }
                }
            }
            SettingId::BackgroundSource => {
                match choice {
                    1 => {
                        settings.background_source = "supercopy_girl".to_owned();
                        settings.background_image =
                            crate::ui::background::PRESET_SUPERCOPY_GIRL.to_owned();
                        if settings.backdrop_material != "solid" {
                            settings.window_glass = true;
                            settings.backdrop_material = "liquid_glass".to_owned();
                        }
                    }
                    2 => {
                        settings.background_source = "supercopy_girl_cyber".to_owned();
                        settings.background_image =
                            crate::ui::background::PRESET_SUPERCOPY_GIRL_CYBER.to_owned();
                        if settings.backdrop_material != "solid" {
                            settings.window_glass = true;
                            settings.backdrop_material = "liquid_glass".to_owned();
                        }
                    }
                    3 => {
                        settings.background_source = "supercopy_girl_live".to_owned();
                        settings.background_image =
                            crate::ui::background::PRESET_SUPERCOPY_GIRL_LIVE.to_owned();
                        if settings.backdrop_material != "solid" {
                            settings.window_glass = true;
                            settings.backdrop_material = "liquid_glass".to_owned();
                        }
                    }
                    4 => {
                        settings.background_source = "puppet_sakura".to_owned();
                        settings.background_image =
                            crate::ui::puppet::PRESET_PUPPET_SAKURA.to_owned();
                        if settings.backdrop_material != "solid" {
                            settings.window_glass = true;
                            settings.backdrop_material = "liquid_glass".to_owned();
                        }
                    }
                    5 => {
                        settings.background_source = "puppet_aqua".to_owned();
                        settings.background_image =
                            crate::ui::puppet::PRESET_PUPPET_AQUA.to_owned();
                        if settings.backdrop_material != "solid" {
                            settings.window_glass = true;
                            settings.backdrop_material = "liquid_glass".to_owned();
                        }
                    }
                    6 => {
                        settings.background_source = "puppet_violet".to_owned();
                        settings.background_image =
                            crate::ui::puppet::PRESET_PUPPET_VIOLET.to_owned();
                        if settings.backdrop_material != "solid" {
                            settings.window_glass = true;
                            settings.backdrop_material = "liquid_glass".to_owned();
                        }
                    }
                    7 => {
                        settings.background_source = "puppet_ember".to_owned();
                        settings.background_image =
                            crate::ui::puppet::PRESET_PUPPET_EMBER.to_owned();
                        if settings.backdrop_material != "solid" {
                            settings.window_glass = true;
                            settings.backdrop_material = "liquid_glass".to_owned();
                        }
                    }
                    8 => {
                        settings.background_source = "live2d_custom".to_owned();
                        if settings.background_image.starts_with("preset:")
                            || settings.background_image.starts_with("http://")
                            || settings.background_image.starts_with("https://")
                        {
                            settings.background_image.clear();
                        }
                        if settings.backdrop_material != "solid" {
                            settings.window_glass = true;
                            settings.backdrop_material = "liquid_glass".to_owned();
                        }
                    }
                    9 => {
                        settings.background_source = "local".to_owned();
                        if settings.background_image.starts_with("preset:")
                            || settings.background_image.starts_with("http://")
                            || settings.background_image.starts_with("https://")
                        {
                            settings.background_image.clear();
                        }
                    }
                    10 => {
                        settings.background_source = "url".to_owned();
                        if !settings.background_image.starts_with("http://")
                            && !settings.background_image.starts_with("https://")
                        {
                            settings.background_image.clear();
                        }
                    }
                    _ => {
                        settings.background_source = "none".to_owned();
                        settings.background_image.clear();
                    }
                }
                theme_changed = true;
            }
            SettingId::ColorThemePreset => {
                let active_month = theme::current_local_month();
                let mut visible_seasonal = theme::visible_seasonal_themes(
                    active_month,
                    self.seasonal_easter_egg_unlocked,
                );
                if let Some(cur_st) = theme::SeasonalTheme::from_preset(&settings.color_theme_preset) {
                    if !visible_seasonal.contains(&cur_st) {
                        visible_seasonal.push(cur_st);
                    }
                }
                let next_preset = match choice {
                    1 => "nord",
                    2 => "dracula",
                    3 => "catppuccin",
                    4 => "tokyo_night",
                    5 => "rose_pine",
                    6 => "forest",
                    7 => "ocean",
                    8 => "midnight_oled",
                    9 => "solarized",
                    10 => "custom",
                    11 => "auto_seasonal",
                    idx if idx >= 12 => visible_seasonal
                        .get(idx - 12)
                        .map(|st| st.id())
                        .unwrap_or("default"),
                    _ => "default",
                };
                if next_preset == "custom" {
                    let is_dark = !settings.theme_mode.eq_ignore_ascii_case("light");
                    let base = theme::preset_theme_colors(&settings.color_theme_preset, is_dark);
                    if theme::parse_hex_rgb(&settings.custom_canvas_color).is_none() {
                        settings.custom_canvas_color = theme::rgb_to_hex(base.canvas);
                    }
                    if theme::parse_hex_rgb(&settings.custom_surface_color).is_none() {
                        settings.custom_surface_color = theme::rgb_to_hex(base.surface);
                    }
                    if theme::parse_hex_rgb(&settings.custom_sidebar_color).is_none() {
                        settings.custom_sidebar_color = theme::rgb_to_hex(base.sidebar);
                    }
                    if theme::parse_hex_rgb(&settings.custom_accent_hex).is_none() {
                        settings.custom_accent_hex = theme::rgb_to_hex(base.accent);
                    }
                } else {
                    // Selecting a built-in theme replaces all 4 custom overrides cleanly.
                    settings.custom_canvas_color.clear();
                    settings.custom_surface_color.clear();
                    settings.custom_sidebar_color.clear();
                    settings.custom_accent_hex.clear();
                }
                settings.color_theme_preset = next_preset.to_owned();
                theme_changed = true;
            }
            SettingId::TitleAccessoryMode => {
                let active_month = theme::current_local_month();
                let mut visible_hats = theme::visible_seasonal_themes(
                    active_month,
                    self.seasonal_easter_egg_unlocked,
                );
                if let Some(cur_hat) = theme::SeasonalTheme::from_preset(&settings.title_accessory_mode) {
                    if !visible_hats.contains(&cur_hat) {
                        visible_hats.push(cur_hat);
                    }
                }
                settings.title_accessory_mode = match choice {
                    1 => "none",
                    idx if idx >= 2 => visible_hats
                        .get(idx - 2)
                        .map(|st| st.id())
                        .unwrap_or("auto"),
                    _ => "auto",
                }
                .to_owned();
                theme_changed = true;
            }
            SettingId::RemoteIpVersion => {
                settings.remote_ip_version = (choice as u8).min(2);
            }
            SettingId::RemoteMinTls => {
                settings.remote_min_tls_version = (choice as u8).min(3);
            }
            SettingId::RemoteMaxTls => {
                settings.remote_max_tls_version = (choice as u8).min(1);
            }
            SettingId::RemoteHostKeyPolicy => {
                settings.remote_host_key_policy = (choice as u8).min(2);
            }
            SettingId::RemoteTransferMode => {
                settings.remote_transfer_mode = (choice as u8).min(1);
            }
            SettingId::ProgressBarStyle => {
                settings.progress_bar_style = match choice {
                    0 => "solid",
                    2 => "rainbow",
                    _ => "gradient",
                }
                .to_owned();
                theme_changed = true;
            }
            SettingId::SparklineColorScheme => {
                settings.sparkline_color_scheme = match choice {
                    1 => "cyan",
                    2 => "emerald",
                    3 => "amber",
                    _ => "accent",
                }
                .to_owned();
                theme_changed = true;
            }
            SettingId::CardCornerRadius => {
                settings.card_corner_radius = [4, 8, 12, 16].get(choice).copied().unwrap_or(8);
                theme_changed = true;
            }
            SettingId::ButtonCornerRadius => {
                settings.button_corner_radius = [4, 6, 10, 16].get(choice).copied().unwrap_or(6);
                theme_changed = true;
            }
            SettingId::CardBorderWidth => {
                settings.card_border_width = (choice as u32).min(2);
                theme_changed = true;
            }
            SettingId::ShadowDepth => {
                settings.shadow_depth = match choice {
                    0 => "none",
                    2 => "deep",
                    _ => "soft",
                }
                .to_owned();
                theme_changed = true;
            }
            SettingId::UiDensity => {
                settings.ui_density = match choice {
                    0 => "compact",
                    2 => "spacious",
                    _ => "comfortable",
                }
                .to_owned();
                theme_changed = true;
            }
            SettingId::SidebarWidthMode => {
                settings.sidebar_width_mode = match choice {
                    0 => "slim",
                    2 => "wide",
                    _ => "normal",
                }
                .to_owned();
                theme_changed = true;
            }
            SettingId::SidebarIndicatorStyle => {
                settings.sidebar_indicator_style = match choice {
                    1 => "full_row",
                    2 => "underline",
                    _ => "pill",
                }
                .to_owned();
                theme_changed = true;
            }
            SettingId::ProgressBarHeight => {
                settings.progress_bar_height = [4, 8, 12].get(choice).copied().unwrap_or(8);
                theme_changed = true;
            }
            SettingId::AnimationSpeed => {
                settings.animation_speed = match choice {
                    0 => "0.5x",
                    2 => "1.5x",
                    3 => "2.0x",
                    _ => "1.0x",
                }
                .to_owned();
                theme_changed = true;
            }
            SettingId::HeadingFontWeight => {
                settings.heading_font_weight = match choice {
                    0 => "regular",
                    2 => "bold",
                    _ => "semibold",
                }
                .to_owned();
                theme_changed = true;
            }
            SettingId::LanTransportMode => {
                settings.lan_transport_mode = match choice {
                    1 => "hybrid",
                    2 => "udp",
                    3 => "tcp",
                    _ => "duplex",
                }
                .to_owned();
            }
            SettingId::LanParallelStreams => {
                let vals = [1u32, 2, 4, 8, 16, 32, 64, 128];
                if let Some(&v) = vals.get(choice) {
                    settings.lan_parallel_streams = v;
                }
            }
            SettingId::LanUdpMtuPayload => {
                let vals = [1200u32, 1400, 4096, 8192];
                if let Some(&v) = vals.get(choice) {
                    settings.lan_udp_mtu_payload = v;
                }
            }
            SettingId::LanUdpWindowSize => {
                let vals = [16u32, 32, 64, 128];
                if let Some(&v) = vals.get(choice) {
                    settings.lan_udp_window_size = v;
                }
            }
            SettingId::LanUdpSocketBufMb => {
                let vals = [2u32, 4, 8, 16, 32];
                if let Some(&v) = vals.get(choice) {
                    settings.lan_udp_socket_buf_mb = v;
                }
            }
            SettingId::LanUdpSackTimeoutMs => {
                let vals = [10u32, 25, 50, 100];
                if let Some(&v) = vals.get(choice) {
                    settings.lan_udp_sack_timeout_ms = v;
                }
            }
            SettingId::LanUdpMaxRetries => {
                let vals = [5u32, 10, 20, 50];
                if let Some(&v) = vals.get(choice) {
                    settings.lan_udp_max_retries = v;
                }
            }
            SettingId::LanUdpRateLimitMbps => {
                let vals = [0u32, 100, 500, 1000, 2500];
                if let Some(&v) = vals.get(choice) {
                    settings.lan_udp_rate_limit_mbps = v;
                }
            }
            SettingId::LanBeaconIntervalSec => {
                let vals = [1u32, 2, 5, 10];
                if let Some(&v) = vals.get(choice) {
                    settings.lan_beacon_interval_sec = v;
                }
            }
            SettingId::LanReceiveConfirm => {
                settings.lan_receive_confirm = match choice {
                    1 => "trusted",
                    2 => "auto",
                    _ => "ask",
                }
                .to_owned();
            }
            SettingId::LanWanRelayMode => {
                settings.lan_relay_mode = if choice == 1 {
                    "cloudflare".to_owned()
                } else {
                    "bore".to_owned()
                };
            }
            _ => {
                // Handle ComboInput preset selection: extract leading token (e.g., "0 (Auto)" -> "0")
                for row in self.last_snapshot.rows.clone() {
                    if let SettingRowKind::ComboInput {
                        id: rid, presets, ..
                    } = row.kind
                    {
                        if rid == id {
                            if let Some(opt) = presets.get(choice) {
                                let num_tok = opt.split_whitespace().next().unwrap_or(opt);
                                self.editing_id = Some(id);
                                return self.commit_inline_edit(num_tok, settings);
                            }
                        }
                    }
                }
                return SettingsAction::None;
            }
        }
        self.saved_flash_t = 1.0;
        SettingsAction::Changed {
            render_mode_changed,
            language_changed,
            theme_changed,
        }
    }

    pub fn activate_id(&mut self, id: SettingId, settings: &mut Settings) -> SettingsAction {
        for row in self.last_snapshot.rows.clone() {
            match row.kind {
                SettingRowKind::Dropdown {
                    id: rid,
                    options,
                    selected,
                    disabled_reason,
                    ..
                } if rid == id && disabled_reason.is_none() => {
                    let mut anchor = row.control_rect;
                    anchor.top -= self.scroll_current;
                    anchor.bottom -= self.scroll_current;
                    self.open_dropdown = Some(OpenDropdown {
                        id,
                        anchor,
                        options,
                        selected,
                        hovered_opt: Some(selected),
                        scroll_offset: selected.saturating_sub(OpenDropdown::MAX_VISIBLE / 2),
                    });
                    return SettingsAction::None;
                }
                SettingRowKind::TextInput {
                    id: rid,
                    value,
                    disabled_reason,
                    ..
                } if rid == id && disabled_reason.is_none() => {
                    self.editing_id = Some(id);
                    let r = row.control_rect;
                    let initial_text = if value == tf("settings.filter.date_unset") {
                        String::new()
                    } else {
                        value
                    };
                    return SettingsAction::StartInlineEdit {
                        id,
                        rect_dip: [
                            r.left + 4.0,
                            r.top - self.scroll_current + 4.0,
                            r.right - 4.0,
                            r.bottom - self.scroll_current - 4.0,
                        ],
                        initial_text,
                    };
                }
                SettingRowKind::ComboInput {
                    id: rid,
                    value,
                    presets,
                    disabled_reason,
                    ..
                } if rid == id && disabled_reason.is_none() => {
                    let mut anchor = row.control_rect;
                    anchor.top -= self.scroll_current;
                    anchor.bottom -= self.scroll_current;
                    let sel = presets
                        .iter()
                        .position(|p| p.split_whitespace().next().unwrap_or(p) == value.as_str())
                        .unwrap_or(0);
                    self.open_dropdown = Some(OpenDropdown {
                        id,
                        anchor,
                        options: presets,
                        selected: sel,
                        hovered_opt: Some(sel),
                        scroll_offset: sel.saturating_sub(OpenDropdown::MAX_VISIBLE / 2),
                    });
                    return SettingsAction::EndInlineEdit;
                }
                SettingRowKind::DatePickerButton { id: rid, .. } if rid == id => {
                    let r = row.control_rect;
                    return SettingsAction::PickFilterDate {
                        is_from: id == SettingId::FilterFromDate,
                        anchor_dip: [
                            r.left,
                            r.top - self.scroll_current,
                            r.right,
                            r.bottom - self.scroll_current,
                        ],
                    };
                }
                SettingRowKind::TextWithBrowse {
                    id: rid, value, ..
                } if rid == id => {
                    self.editing_id = Some(id);
                    let r = row.control_rect;
                    return SettingsAction::StartInlineEdit {
                        id,
                        rect_dip: [
                            r.left + 4.0,
                            r.top - self.scroll_current + 4.0,
                            r.right - 4.0,
                            r.bottom - self.scroll_current - 4.0,
                        ],
                        initial_text: value,
                    };
                }
                SettingRowKind::ActionButton {
                    id: rid,
                    disabled_reason,
                    ..
                } if rid == id && disabled_reason.is_some() => {
                    return SettingsAction::None;
                }
                _ => {}
            }
        }

        let mut theme_changed = false;
        match id {
            SettingId::BackButton => return SettingsAction::Back,
            SettingId::RestoreDefaults => {
                return SettingsAction::ConfirmRestoreDefaults;
            }
            SettingId::ReopenWelcome => return SettingsAction::ReopenWelcomeWizard,
            SettingId::DefaultDestBrowse => return SettingsAction::BrowseDefaultDest,
            SettingId::ExcludeFilesBrowse => return SettingsAction::BrowseExcludeFiles,
            SettingId::ExcludeFoldersBrowse => return SettingsAction::BrowseExcludeFolders,
            SettingId::LogPathBrowse => return SettingsAction::BrowseLogPath,
            SettingId::BackgroundImageBrowse => return SettingsAction::BrowseBackgroundImage,
            SettingId::OpenLogDir => return SettingsAction::OpenLogDir,
            SettingId::WebhookTest => return SettingsAction::TestWebhook,
            SettingId::SettingsExport => return SettingsAction::ExportSettings,
            SettingId::SettingsImport => return SettingsAction::ImportSettings,
            SettingId::SettingsResetAll => return SettingsAction::ConfirmRestoreDefaults,
            SettingId::ShellInstall => return SettingsAction::ShellInstall,
            SettingId::ShellUninstall => return SettingsAction::ShellUninstall,
            SettingId::ShellElevate => return SettingsAction::ShellElevate,
            SettingId::LanCloudflaredAction => return SettingsAction::DownloadCloudflared,
            SettingId::LanMobileClearTrusted => return SettingsAction::ClearMobileTrusted,
            SettingId::LanGoogleAccountManage => return SettingsAction::OpenGoogleAccount,
            SettingId::OpenLegacyAdvanced => return SettingsAction::OpenLegacyAdvanced,
            SettingId::DriveRefresh => return SettingsAction::RefreshDrives,
            SettingId::DriveAddParallel => return SettingsAction::AddParallelDrives,
            SettingId::DriveAddGroup => return SettingsAction::AddDriveGroup,
            SettingId::DriveItem(idx) => {
                if let Some(entry) = self.drive_entries.get(idx as usize) {
                    let letter = entry.letter;
                    if let Some(pos) = self
                        .selected_drives
                        .iter()
                        .position(|ch| ch.eq_ignore_ascii_case(&letter))
                    {
                        self.selected_drives.remove(pos);
                    } else {
                        self.selected_drives.push(letter);
                    }
                }
                return SettingsAction::None;
            }
            SettingId::ShortcutReset => {
                let def = Settings::defaults();
                settings.shortcut_new_transfer = def.shortcut_new_transfer;
                settings.shortcut_open_settings = def.shortcut_open_settings;
                settings.shortcut_toggle_console = def.shortcut_toggle_console;
                settings.shortcut_toggle_graph = def.shortcut_toggle_graph;
                settings.shortcut_edit_path = def.shortcut_edit_path;
                settings.global_hotkey = def.global_hotkey;
            }
            SettingId::FontReset => {
                settings.custom_font_name.clear();
                settings.custom_font_size = 0;
                theme_changed = true;
            }
            // Filter quick-chips
            SettingId::FilterFmtAll => settings.filter_include_files = "*".to_owned(),
            SettingId::FilterFmtImages => {
                settings.filter_include_files = "*.jpg;*.jpeg;*.png;*.webp;*.gif;*.bmp;*.heic;*.raw".to_owned()
            }
            SettingId::FilterFmtVideo => {
                settings.filter_include_files = "*.mp4;*.mkv;*.mov;*.avi;*.webm;*.wmv".to_owned()
            }
            SettingId::FilterFmtAudio => {
                settings.filter_include_files = "*.mp3;*.flac;*.wav;*.aac;*.ogg;*.m4a".to_owned()
            }
            SettingId::FilterFmtDocs => {
                settings.filter_include_files = "*.pdf;*.doc;*.docx;*.xls;*.xlsx;*.ppt;*.pptx;*.txt;*.md".to_owned()
            }
            SettingId::FilterFmtArchive => {
                settings.filter_include_files = "*.zip;*.7z;*.rar;*.tar;*.gz;*.xz".to_owned()
            }
            SettingId::FilterDateToday => {
                let d = local_date_days_ago(0);
                settings.filter_from_date = d.clone();
                settings.filter_to_date = d;
            }
            SettingId::FilterDate7d => {
                settings.filter_from_date = local_date_days_ago(7);
                settings.filter_to_date = local_date_days_ago(0);
            }
            SettingId::FilterDate30d => {
                settings.filter_from_date = local_date_days_ago(30);
                settings.filter_to_date = local_date_days_ago(0);
            }
            SettingId::FilterDateYear => {
                let today = local_date_days_ago(0);
                let yr = today.get(..4).unwrap_or("2026");
                settings.filter_from_date = format!("{yr}-01-01");
                settings.filter_to_date = today;
            }
            SettingId::FilterDateClear => {
                settings.filter_from_date.clear();
                settings.filter_to_date.clear();
            }
            // Presets
            SettingId::PresetBalanced => TransferPreset::Balanced.apply_to_settings(settings),
            SettingId::PresetNvme => TransferPreset::NvmeTurbo.apply_to_settings(settings),
            SettingId::PresetHdd => TransferPreset::HddQuiet.apply_to_settings(settings),
            SettingId::PresetNas => TransferPreset::NasNetwork.apply_to_settings(settings),
            SettingId::PresetCustom => {}
            // Toggles
            SettingId::DecimalUnits => settings.decimal_speed_units = !settings.decimal_speed_units,
            SettingId::ConfirmExecute => settings.confirm_before_execute = !settings.confirm_before_execute,
            SettingId::CtrlConfirm => settings.ctrl_execute_confirm = !settings.ctrl_execute_confirm,
            SettingId::SpeedSrc => settings.speed_src_enabled = !settings.speed_src_enabled,
            SettingId::SpeedDest => settings.speed_dest_enabled = !settings.speed_dest_enabled,
            SettingId::SpeedBoth => settings.speed_both_enabled = !settings.speed_both_enabled,
            SettingId::QueueWhenBusy => settings.queue_when_busy = !settings.queue_when_busy,
            SettingId::UseWindowsIcons => settings.use_windows_file_icons = !settings.use_windows_file_icons,
            SettingId::ArrivalEffect => settings.show_transfer_arrival_effect = !settings.show_transfer_arrival_effect,
            SettingId::AutoExpandGraph => settings.auto_expand_speed_graph = !settings.auto_expand_speed_graph,
            SettingId::DeveloperMode => settings.developer_mode = !settings.developer_mode,
            SettingId::DiskAwareQueue => settings.disk_aware_queue = !settings.disk_aware_queue,
            SettingId::NoOverlapRemovable => settings.no_overlap_removable = !settings.no_overlap_removable,
            SettingId::DirectIo => settings.direct_io_enabled = !settings.direct_io_enabled,
            SettingId::WriteThrough => settings.write_through = !settings.write_through,
            SettingId::LowIo => settings.low_io = !settings.low_io,
            SettingId::VerifyAfterCopy => settings.verify_by_default = !settings.verify_by_default,
            SettingId::Timestamp1980 => settings.timestamp_1980_until_verified = !settings.timestamp_1980_until_verified,
            SettingId::Resume1980 => settings.resume_1980 = !settings.resume_1980,
            SettingId::AddVerifyInfo => settings.add_verify_info = !settings.add_verify_info,
            SettingId::LogSrcHash => settings.log_src_hash = !settings.log_src_hash,
            SettingId::RateIncludesVerify => settings.rate_includes_verify = !settings.rate_includes_verify,
            SettingId::DstGrace => settings.dst_grace = !settings.dst_grace,
            SettingId::FtpResumeUploads => settings.ftp_resume_uploads = !settings.ftp_resume_uploads,
            SettingId::SkipEmptyDirs => settings.skip_empty_dirs = !settings.skip_empty_dirs,
            SettingId::PreserveTimestamps => settings.preserve_timestamps = !settings.preserve_timestamps,
            SettingId::PreserveAttributes => settings.preserve_attributes = !settings.preserve_attributes,
            SettingId::ForceReadOnly => settings.force_overwrite_readonly = !settings.force_overwrite_readonly,
            SettingId::PreserveAltStream => settings.preserve_ads = !settings.preserve_ads,
            SettingId::PreserveAcl => settings.preserve_acl = !settings.preserve_acl,
            SettingId::PreserveOwner => settings.preserve_owner = !settings.preserve_owner,
            SettingId::PreallocateSpace => settings.preallocate_space = !settings.preallocate_space,
            SettingId::PreserveHardlinks => settings.reproduce_hardlink = !settings.reproduce_hardlink,
            SettingId::SharedOpenDest => settings.shared_open_dest = !settings.shared_open_dest,
            SettingId::WipeAndDelete => settings.wipe_and_delete = !settings.wipe_and_delete,
            SettingId::NsaWipe => settings.nsa_wipe = !settings.nsa_wipe,
            SettingId::GlobalHotkeyEnabled => {
                settings.global_hotkey_enabled = !settings.global_hotkey_enabled
            }
            SettingId::StartWithWindows => {
                settings.start_with_windows = !settings.start_with_windows
            }
            SettingId::StartMinimizedToTray => {
                settings.start_minimized_to_tray = !settings.start_minimized_to_tray
            }
            SettingId::SingleClickTrayToggle => {
                settings.single_click_tray_toggle = !settings.single_click_tray_toggle
            }
            SettingId::ConfirmExitDuringTransfer => {
                settings.confirm_exit_during_transfer = !settings.confirm_exit_during_transfer
            }
            SettingId::OpenDestOnComplete => {
                settings.open_dest_on_complete = !settings.open_dest_on_complete
            }
            SettingId::AutoClearCompleted => {
                settings.auto_clear_completed = !settings.auto_clear_completed
            }
            SettingId::RememberLastTab => {
                settings.remember_last_tab = !settings.remember_last_tab
            }
            SettingId::ClipboardQuickPastePrompt => {
                settings.clipboard_quick_paste_prompt = !settings.clipboard_quick_paste_prompt
            }
            SettingId::MinimizeToTray => settings.minimize_to_tray = !settings.minimize_to_tray,
            SettingId::CloseToTray => settings.close_to_tray = !settings.close_to_tray,
            SettingId::ShowNotifications => settings.show_notifications = !settings.show_notifications,
            SettingId::PlaySounds => settings.play_sounds = !settings.play_sounds,
            SettingId::BalloonNotify => {
                settings.balloon_notify_finish_minimized = !settings.balloon_notify_finish_minimized
            }
            SettingId::ConfirmMove => settings.confirm_on_move = !settings.confirm_on_move,
            SettingId::ConfirmSyncDelete => settings.confirm_on_sync_delete = !settings.confirm_on_sync_delete,
            SettingId::SerialMove => settings.serial_move = !settings.serial_move,
            SettingId::MoveSizeDate => settings.move_size_date = !settings.move_size_date,
            SettingId::MoveVerify => settings.move_verify = !settings.move_verify,
            SettingId::SyncDeleteFirst => settings.sync_delete_first = !settings.sync_delete_first,
            SettingId::ModifiedNameSameDir => settings.modified_name_same_dir = !settings.modified_name_same_dir,
            SettingId::PreventSleep => settings.prevent_sleep = !settings.prevent_sleep,
            SettingId::ShellEnable => {
                settings.shell_enabled = !settings.shell_enabled;
                if crate::platform::shell::right_drag_installed() {
                    let _ = crate::platform::shell::set_default_drop_handler(
                        settings.shell_enabled && settings.shell_hook_default_dd,
                    );
                }
            }
            SettingId::ShellRcCopy => settings.shell_right_click_copy = !settings.shell_right_click_copy,
            SettingId::ShellRcDelete => settings.shell_right_click_delete = !settings.shell_right_click_delete,
            SettingId::ShellRcPaste => settings.shell_right_click_paste = !settings.shell_right_click_paste,
            SettingId::ShellSubMenu => settings.shell_sub_menu = !settings.shell_sub_menu,
            SettingId::ShellDdCopy => settings.shell_dd_copy = !settings.shell_dd_copy,
            SettingId::ShellDdMove => settings.shell_dd_move = !settings.shell_dd_move,
            SettingId::ShellDdSubMenu => settings.shell_dd_sub_menu = !settings.shell_dd_sub_menu,
            SettingId::ShellHookDefaultDd => {
                settings.shell_hook_default_dd = !settings.shell_hook_default_dd;
                if crate::platform::shell::right_drag_installed() {
                    if let Err(err) = crate::platform::shell::set_default_drop_handler(
                        settings.shell_enabled && settings.shell_hook_default_dd,
                    ) {
                        self.status_text = err;
                    }
                }
            }
            SettingId::ShellDdConfirmEveryTime => settings.shell_dd_confirm_every_time = !settings.shell_dd_confirm_every_time,
            SettingId::ShellAutoClose => settings.shell_auto_close = !settings.shell_auto_close,
            SettingId::ShellNoConfirmDel => settings.shell_no_confirm_del = !settings.shell_no_confirm_del,
            SettingId::ShellNoConfirmOps => settings.shell_no_confirm_ops = !settings.shell_no_confirm_ops,
            SettingId::ShellNoTopWin11 => settings.shell_no_top_win11 = !settings.shell_no_top_win11,
            SettingId::ShellMoveNoOverwrite => settings.shell_move_no_overwrite = !settings.shell_move_no_overwrite,
            SettingId::ShellRunInTasktray => settings.shell_run_in_tasktray = !settings.shell_run_in_tasktray,
            SettingId::NoWaitProcs => settings.no_wait_procs = !settings.no_wait_procs,
            SettingId::AutoSaveLog => settings.file_log_enabled = !settings.file_log_enabled,
            SettingId::ErrorLog => settings.error_log_enabled = !settings.error_log_enabled,
            SettingId::LogAclErrors => settings.log_acl_errors = !settings.log_acl_errors,
            SettingId::LogAdsErrors => settings.log_ads_errors = !settings.log_ads_errors,
            SettingId::AlwaysOnTop => settings.always_on_top = !settings.always_on_top,
            SettingId::NonStop => settings.non_stop = !settings.non_stop,
            SettingId::EstimateMode => settings.estimate_mode = !settings.estimate_mode,
            SettingId::DefenderBypass => settings.defender_bypass = !settings.defender_bypass,
            SettingId::EnhancedMedia => settings.enhanced_media = !settings.enhanced_media,
            SettingId::LargeFetch => settings.large_fetch = !settings.large_fetch,
            SettingId::AutoCheckUpdates => settings.check_for_updates = !settings.check_for_updates,
            SettingId::WindowGlass => settings.window_glass = !settings.window_glass,
            SettingId::GlassFreezeUnfocused => {
                settings.glass_freeze_unfocused = !settings.glass_freeze_unfocused
            }
            SettingId::GlassReset => {
                settings.glass_blur = 0.52;
                settings.glass_tint = 0.50;
                settings.glass_refraction = 0.67;
                settings.glass_saturation = 0.62;
                settings.glass_surface_opacity = 0.50;
                settings.glass_strength = 0.55;
                settings.glass_freeze_unfocused = true;
                theme_changed = true;
            }
            SettingId::LanUdpFallbackTcp => settings.lan_udp_fallback_tcp = !settings.lan_udp_fallback_tcp,
            SettingId::LanEnabled => settings.lan_multicast_enable = !settings.lan_multicast_enable,
            SettingId::LanFilterVirtualNic => settings.lan_filter_virtual_nic = !settings.lan_filter_virtual_nic,
            SettingId::LanRequirePin => settings.lan_require_pin = !settings.lan_require_pin,
            SettingId::LanAutoAcceptTrusted => settings.lan_auto_accept_trusted = !settings.lan_auto_accept_trusted,
            SettingId::LanDedupeFiles => settings.lan_dedupe_files = !settings.lan_dedupe_files,
            SettingId::LanPackFoldersZip => settings.lan_pack_folders_zip = !settings.lan_pack_folders_zip,
            SettingId::LanExtractArchives => settings.lan_extract_archives = !settings.lan_extract_archives,
            SettingId::LanSha256Verify => settings.lan_sha256_verify = !settings.lan_sha256_verify,
            SettingId::LanResumeScpart => settings.lan_resume_scpart = !settings.lan_resume_scpart,
            SettingId::LanPreallocateFile => settings.lan_preallocate_file = !settings.lan_preallocate_file,
            SettingId::LanPreventSleep => settings.lan_prevent_sleep = !settings.lan_prevent_sleep,
            SettingId::LanFirewallCheck => settings.lan_auto_firewall = !settings.lan_auto_firewall,
            SettingId::LanMobileShareAutoStart => {
                settings.mobile_share_auto_start = !settings.mobile_share_auto_start
            }
            SettingId::LanMobileShareQuickSave => {
                settings.mobile_share_quick_save = !settings.mobile_share_quick_save
            }
            SettingId::LanGoogleSyncName => {
                settings.google_account_sync_name = !settings.google_account_sync_name
            }
            SettingId::ListZebraStriping => {
                settings.list_zebra_striping = !settings.list_zebra_striping;
                theme_changed = true;
            }
            SettingId::ProgressShimmer => {
                settings.progress_shimmer = !settings.progress_shimmer;
                theme_changed = true;
            }
            SettingId::SeasonalDecorationsEnabled => {
                settings.seasonal_decorations_enabled = !settings.seasonal_decorations_enabled;
                theme_changed = true;
            }
            SettingId::SeasonalBackdropEnabled => {
                settings.seasonal_backdrop_enabled = !settings.seasonal_backdrop_enabled;
                theme_changed = true;
            }
            SettingId::SeasonalAnimateUnfocused => {
                settings.seasonal_animate_unfocused = !settings.seasonal_animate_unfocused;
                theme_changed = true;
            }
            SettingId::PreventSleepDuringTransfer => {
                settings.prevent_sleep_during_transfer = !settings.prevent_sleep_during_transfer;
            }
            SettingId::EcoThrottleOnBattery => {
                settings.eco_throttle_on_battery = !settings.eco_throttle_on_battery;
            }
            SettingId::ResetCustomColors => {
                settings.color_theme_preset = "default".to_owned();
                settings.custom_canvas_color.clear();
                settings.custom_surface_color.clear();
                settings.custom_sidebar_color.clear();
                settings.custom_accent_hex.clear();
                theme_changed = true;
            }
            SettingId::RemoteKeepaliveEnabled => {
                settings.remote_keepalive_enabled = !settings.remote_keepalive_enabled;
            }
            SettingId::RemoteReuseTls => {
                settings.remote_reuse_tls_session = !settings.remote_reuse_tls_session;
            }
            SettingId::RemoteUseUserKnownHosts => {
                settings.remote_use_user_known_hosts = !settings.remote_use_user_known_hosts;
            }
            SettingId::RemoteFtpPassive => {
                settings.remote_ftp_passive = !settings.remote_ftp_passive;
            }
            SettingId::RemoteCacheDir => {
                settings.remote_cache_directory = !settings.remote_cache_directory;
            }
            _ => return SettingsAction::None,
        }
        self.saved_flash_t = 1.0;
        SettingsAction::Changed {
            render_mode_changed: false,
            language_changed: false,
            theme_changed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyboard_tab_and_space_toggles_setting_and_auto_scrolls() {
        let mut s = Settings::defaults();
        let initial_dev = s.developer_mode;
        let mut view = SettingsViewState::default();
        let client = theme::rect(0.0, 0.0, 1100.0, 720.0);
        let _ = view.build_snapshot(client, &s);

        let mut found = false;
        for _ in 0..40 {
            let _ = view.on_key_down(0x09, false, false, &mut s, true); // VK_TAB
            if view.focused_id == Some(SettingId::DeveloperMode) {
                found = true;
                break;
            }
        }
        assert!(found, "DeveloperMode must be reachable by Tab");
        let act = view.on_key_down(0x20, false, false, &mut s, true); // VK_SPACE
        assert!(matches!(act, SettingsAction::Changed { .. }));
        assert_eq!(s.developer_mode, !initial_dev);
    }

    #[test]
    fn all_nine_pages_have_full_parity_and_build_without_panic() {
        let s = Settings::defaults();
        let mut view = SettingsViewState::default();
        let client = theme::rect(0.0, 0.0, 1100.0, 720.0);
        let mut total_rows = 0usize;
        for page in 0..SETTINGS_PAGE_COUNT {
            view.switch_page(page, true);
            let snap = view.build_snapshot(client, &s);
            assert!(!snap.rows.is_empty(), "Page {page} should have rows");
            total_rows += snap.rows.len();
        }
        assert!(
            total_rows >= 140,
            "Expected full 1:1 parity (>=140 rows across 9 pages), got {total_rows}"
        );
    }

    #[test]
    fn keyboard_dual_zone_arrows_nav_rail_and_horizontal_controls() {
        let mut s = Settings::defaults();
        let mut view = SettingsViewState::default();
        let client = theme::rect(0.0, 0.0, 1100.0, 720.0);
        // Start on Transfer page (page 1) which has PresetGrid at top
        view.switch_page(1, true);
        view.build_snapshot(client, &s);
        view.enter_keyboard_focus();
        assert_eq!(view.focus_zone, FocusZone::Content);
        assert_eq!(view.focused_id, Some(SettingId::PresetBalanced));

        // Right moves horizontally across PresetGrid row 1
        let _ = view.on_key_down(0x27, false, false, &mut s, true); // VK_RIGHT
        assert_eq!(view.focused_id, Some(SettingId::PresetNvme));
        let _ = view.on_key_down(0x25, false, false, &mut s, true); // VK_LEFT
        assert_eq!(view.focused_id, Some(SettingId::PresetBalanced));

        // Left at leftmost edge moves focus to NavRail
        let _ = view.on_key_down(0x25, false, false, &mut s, true); // VK_LEFT
        assert_eq!(view.focus_zone, FocusZone::NavRail);

        // Down on NavRail switches page from 1 (Transfer) -> 2 (Filters)
        let _ = view.on_key_down(0x28, false, false, &mut s, true); // VK_DOWN
        assert_eq!(view.active_page, 2);
        assert_eq!(view.focus_zone, FocusZone::NavRail);

        // Right on NavRail enters Filters content
        view.build_snapshot(client, &s);
        let _ = view.on_key_down(0x27, false, false, &mut s, true); // VK_RIGHT
        assert_eq!(view.focus_zone, FocusZone::Content);
        assert!(view.focused_id.is_some());

        // Activating FilterFromDate emits PickFilterDate
        let act = view.activate_id(SettingId::FilterFromDate, &mut s);
        assert!(matches!(act, SettingsAction::PickFilterDate { is_from: true, .. }));
    }

    #[test]
    fn combo_input_opens_preset_list_handles_wheel_and_parses_auto() {
        let mut s = Settings::defaults();
        s.workers = 8;
        let mut view = SettingsViewState::default();
        let client = theme::rect(0.0, 0.0, 1100.0, 720.0);
        view.switch_page(1, true); // Transfer page
        view.build_snapshot(client, &s);

        // Activating Workers ComboInput opens preset dropdown list
        let _ = view.activate_id(SettingId::Workers, &mut s);
        assert!(view.open_dropdown.is_some());
        let dd = view.open_dropdown.as_ref().unwrap();
        assert_eq!(dd.options[0], "0 (Auto)");

        // Mouse wheel while dropdown is open moves hovered_opt instead of scrolling page
        let prev_scroll = view.scroll_target;
        assert!(view.on_mouse_wheel(-1));
        assert_eq!(view.scroll_target, prev_scroll);

        // Selecting "0 (Auto)" parses leading 0 and updates settings.workers
        let act = view.apply_dropdown_choice(SettingId::Workers, 0, &mut s);
        assert!(matches!(act, SettingsAction::Changed { .. }));
        assert_eq!(s.workers, 0);
    }

    #[test]
    fn combo_input_mouse_scrub_wheel_and_strict_max_bounds() {
        let mut s = Settings::defaults();
        s.workers = 4;
        let mut view = SettingsViewState::default();
        let client = theme::rect(0.0, 0.0, 1100.0, 720.0);
        view.switch_page(1, true);
        let snap = view.build_snapshot(client, &s);

        let workers_row = snap
            .rows
            .iter()
            .find(|r| matches!(r.kind, SettingRowKind::ComboInput { id: SettingId::Workers, .. }))
            .expect("Workers ComboInput row must exist");
        let cx = workers_row.control_rect.left + 20.0;
        let cy = (workers_row.control_rect.top + workers_row.control_rect.bottom) * 0.5;

        // Hovering over text area reports scrubbable
        assert!(view.is_over_scrubbable_box(cx, cy));

        // Mouse down + horizontal drag scrubs value and clamps at max (32)
        let _ = view.on_mouse_down(cx, cy, &mut s, true);
        assert!(view.active_scrub.is_some());
        let (changed, _) = view.on_mouse_move_with_settings(cx + 500.0, cy, &mut s);
        assert!(changed);
        assert_eq!(s.workers, 32, "Workers must clamp to strict max 32");
        let up_act = view.on_mouse_up(&mut s);
        assert!(matches!(up_act, SettingsAction::Changed { .. }));

        // Hover mouse wheel steps down from 32 -> 31
        view.build_snapshot(client, &s);
        let (handled, _) = view.on_mouse_wheel_with_settings(cx, cy, -1, &mut s);
        assert!(handled);
        assert_eq!(s.workers, 31);

        // Typing an out-of-range huge value strictly clamps to max (32)
        view.editing_id = Some(SettingId::Workers);
        let _ = view.commit_inline_edit("999999", &mut s);
        assert_eq!(s.workers, 32);
    }

    #[test]
    fn shell_elevate_button_disables_and_shows_admin_when_elevated() {
        let mut s = Settings::defaults();
        let mut view = SettingsViewState::default();
        let client = theme::rect(0.0, 0.0, 1100.0, 720.0);
        view.switch_page(5, true);

        // Non-admin mode: button is enabled and clicking/activating requests ShellElevate.
        view.is_elevated = false;
        let snap = view.build_snapshot(client, &s);
        let elevate_row = snap
            .rows
            .iter()
            .find(|r| matches!(r.kind, SettingRowKind::ActionButton { id: SettingId::ShellElevate, .. }))
            .expect("ShellElevate row must exist on page 5");
        if let SettingRowKind::ActionButton {
            button_text,
            disabled_reason,
            ..
        } = &elevate_row.kind
        {
            assert_eq!(button_text, t("settings.shell.elevate"));
            assert!(disabled_reason.is_none());
        } else {
            panic!("expected ActionButton");
        }
        assert_eq!(
            view.activate_id(SettingId::ShellElevate, &mut s),
            SettingsAction::ShellElevate
        );

        // Admin mode: button is disabled (gray) with Admin label and refuses activation.
        view.is_elevated = true;
        let snap = view.build_snapshot(client, &s);
        let elevate_row = snap
            .rows
            .iter()
            .find(|r| matches!(r.kind, SettingRowKind::ActionButton { id: SettingId::ShellElevate, .. }))
            .expect("ShellElevate row must exist on page 5");
        if let SettingRowKind::ActionButton {
            button_text,
            disabled_reason,
            ..
        } = &elevate_row.kind
        {
            assert_eq!(button_text, t("settings.shell.elevated_btn"));
            assert_eq!(
                disabled_reason.as_deref(),
                Some(t("settings.shell.elevated_status"))
            );
        } else {
            panic!("expected ActionButton");
        }
        assert_eq!(
            view.activate_id(SettingId::ShellElevate, &mut s),
            SettingsAction::None
        );

        let banner = snap
            .rows
            .iter()
            .find(|r| matches!(r.kind, SettingRowKind::InfoBanner { .. }))
            .expect("Integration InfoBanner must exist");
        if let SettingRowKind::InfoBanner { text, .. } = &banner.kind {
            assert!(text.contains(t("settings.shell.elevated_status")));
        }
    }

    #[test]
    fn appearance_page_controls_align_safe_footer_and_restore_requires_confirm() {
        let mut view = SettingsViewState::default();
        view.active_page = 7; // Appearance & Font
        let mut s = Settings::defaults();
        s.custom_font_name = "Microsoft JhengHei UI".to_owned();
        s.custom_font_size = 16;

        let client = theme::rect(0.0, 0.0, 960.0, 580.0);
        let snap = view.build_snapshot(client, &s);

        let find_ctrl = |target: SettingId| {
            snap.rows
                .iter()
                .find(|r| match &r.kind {
                    SettingRowKind::Dropdown { id, .. }
                    | SettingRowKind::ComboInput { id, .. }
                    | SettingRowKind::ActionButton { id, .. } => *id == target,
                    _ => false,
                })
                .expect("appearance row exists")
                .control_rect
        };
        let theme_rc = find_ctrl(SettingId::ThemeMode);
        let font_rc = find_ctrl(SettingId::FontFamily);
        let size_rc = find_ctrl(SettingId::FontSizePt);
        assert!(
            (theme_rc.left - font_rc.left).abs() < 0.01 && (font_rc.left - size_rc.left).abs() < 0.01,
            "all three appearance selectors must share an exact left edge: theme={:?}, font={:?}, size={:?}",
            theme_rc,
            font_rc,
            size_rc
        );
        assert!(
            (theme_rc.right - size_rc.right).abs() < 0.01,
            "all three appearance selectors must share an exact right edge"
        );

        // Font reset row uses distinct concise button text rather than duplicating the label.
        let reset_row = snap
            .rows
            .iter()
            .find(|r| matches!(r.kind, SettingRowKind::ActionButton { id: SettingId::FontReset, .. }))
            .expect("FontReset row exists");
        if let SettingRowKind::ActionButton { label, button_text, .. } = &reset_row.kind {
            assert_ne!(label, button_text);
        }

        // Bottom-left RestoreDefaults stays safely above the bottom client border.
        assert!(
            snap.restore_rect.bottom <= client.bottom - 10.0,
            "restore button clips bottom edge: {:?} vs {}",
            snap.restore_rect,
            client.bottom
        );
        // Pressing RestoreDefaults returns a confirmation action without mutating settings yet.
        assert_eq!(
            view.activate_id(SettingId::RestoreDefaults, &mut s),
            SettingsAction::ConfirmRestoreDefaults
        );
        assert_eq!(s.custom_font_name, "Microsoft JhengHei UI");
        assert_eq!(s.custom_font_size, 16);

        // Curated font list prioritizes modern UI/CJK fonts and excludes symbol/vertical fonts.
        let curated = crate::ui::font_dialog::curate_ui_font_list(&[
            "@SimSun".to_owned(),
            "Wingdings".to_owned(),
            "Baskerville Old Face".to_owned(),
            "Microsoft JhengHei UI".to_owned(),
            "Segoe UI".to_owned(),
            "Webdings".to_owned(),
        ]);
        assert_eq!(curated[0], "Segoe UI");
        assert_eq!(curated[1], "Microsoft JhengHei UI");
        assert!(!curated.iter().any(|f| f.contains("Wingdings") || f.contains("Webdings") || f.starts_with('@')));
    }

    #[test]
    fn shortcut_chord_capture_formats_and_cancels() {
        assert_eq!(format_shortcut_chord(0x11, true, false, false), None); // bare Ctrl ignored
        assert_eq!(format_shortcut_chord('N' as u32, false, false, false), None); // bare letter ignored
        assert_eq!(
            format_shortcut_chord('N' as u32, true, true, false),
            Some("Ctrl+Shift+N".to_owned())
        );
        assert_eq!(
            format_shortcut_chord(0x74, false, false, false),
            Some("F5".to_owned())
        );

        let mut view = SettingsViewState::default();
        let mut s = Settings::default();
        view.capturing_shortcut = Some(SettingId::ShortcutNewTransfer);
        let act = view.handle_shortcut_key('K' as u32, true, true, false, &mut s);
        assert!(matches!(act, Some(SettingsAction::Changed { .. })));
        assert_eq!(s.shortcut_new_transfer, "Ctrl+Shift+K");
        assert_eq!(view.capturing_shortcut, None);

        view.capturing_shortcut = Some(SettingId::ShortcutNewTransfer);
        let esc = view.handle_shortcut_key(0x1B, false, false, false, &mut s);
        assert_eq!(esc, Some(SettingsAction::None));
        assert_eq!(s.shortcut_new_transfer, "Ctrl+Shift+K");
        assert_eq!(view.capturing_shortcut, None);
    }

    #[test]
    fn dropdown_scrollbar_color_theme_auto_custom_and_remote_sites_page() {
        let mut view = SettingsViewState::default();
        let mut s = Settings::default();
        let client = theme::rect(0.0, 0.0, 1080.0, 720.0);

        // 1. Page 9 (10th tab) is Remote Sites and includes global remote controls
        assert_eq!(SETTINGS_PAGE_COUNT, 10);
        assert_eq!(SettingsViewState::nav_titles().len(), 10);
        view.active_page = 9;
        let snap9 = view.build_snapshot(client, &s);
        assert!(snap9.rows.iter().any(|r| matches!(
            r.kind,
            SettingRowKind::ComboInput {
                id: SettingId::RemoteDefaultTimeout,
                ..
            }
        )));
        assert!(snap9.rows.iter().any(|r| matches!(
            r.kind,
            SettingRowKind::Dropdown {
                id: SettingId::RemoteHostKeyPolicy,
                ..
            }
        )));

        // 2. Acrylic backdrop exposes the continuous GlassBlur slider
        s.backdrop_material = "acrylic".to_owned();
        view.active_page = 7;
        let snap_app = view.build_snapshot(client, &s);
        assert!(snap_app.rows.iter().any(|r| matches!(
            r.kind,
            SettingRowKind::Slider {
                id: SettingId::GlassBlur,
                ..
            }
        )));

        // 3. Built-in theme shows real hex colors; editing one switches to Custom while keeping the rest
        s.color_theme_preset = "ocean".to_owned();
        let snap_ocean = view.build_snapshot(client, &s);
        let canvas_val = snap_ocean.rows.iter().find_map(|r| match &r.kind {
            SettingRowKind::TextInput {
                id: SettingId::CustomCanvasColor,
                value,
                ..
            } => Some(value.clone()),
            _ => None,
        });
        assert_eq!(canvas_val.as_deref(), Some("#0F172A"));

        view.editing_id = Some(SettingId::CustomSidebarColor);
        let _ = view.commit_inline_edit("#8B5CF6", &mut s);
        assert_eq!(s.color_theme_preset, "custom");
        assert_eq!(s.custom_sidebar_color, "#8B5CF6");
        assert_eq!(s.custom_canvas_color, "#0F172A");

        // Selecting Dracula clears overrides cleanly
        let _ = view.apply_dropdown_choice(SettingId::ColorThemePreset, 2, &mut s);
        assert_eq!(s.color_theme_preset, "dracula");
        assert!(s.custom_sidebar_color.is_empty());

        // 4. Dropdown MAX_VISIBLE == 6 and scrollbar appears for 7+ items
        assert_eq!(OpenDropdown::MAX_VISIBLE, 6);
        let dd = OpenDropdown {
            id: SettingId::DefaultMode,
            anchor: theme::rect(400.0, 200.0, 660.0, 232.0),
            options: (0..7).map(|i| format!("Mode {i}")).collect(),
            selected: 0,
            hovered_opt: None,
            scroll_offset: 0,
        };
        assert!(view.dropdown_scrollbar_rects(&dd).is_some());
    }

    #[test]
    fn touch_pan_respects_deadzone_scrolls_and_coasts_with_inertia() {
        let mut s = Settings::defaults();
        let mut view = SettingsViewState::default();
        view.active_page = 7; // Appearance page (tall, scrollable)
        let client = theme::rect(0.0, 0.0, 1080.0, 620.0);
        view.build_snapshot(client, &s);
        assert!(view.scroll_max > 100.0, "Appearance page should be scrollable");
        let cx = (view.last_snapshot.content_viewport.left + view.last_snapshot.content_viewport.right) * 0.5;
        let cy = view.last_snapshot.content_viewport.top + 220.0;

        // Small movement (< 8 DIP) must NOT trigger pan dragging (preserves tap accuracy)
        assert!(view.on_touch_down(1, cx, cy));
        assert!(!view.on_touch_move(1, cx, cy - 4.0));
        let (was_drag, _) = view.on_touch_up(1, cx, cy - 4.0, &mut s, false);
        assert!(!was_drag);

        // Vertical swipe upward (>= 8 DIP) enters pan mode and scrolls content down
        assert!(view.on_touch_down(2, cx, cy));
        assert!(view.on_touch_move(2, cx, cy - 28.0));
        assert!(view.on_touch_move(2, cx, cy - 76.0));
        let after_drag = view.scroll_current;
        assert!(after_drag > 40.0, "touch drag should scroll downward, got {after_drag}");

        let (was_drag2, _) = view.on_touch_up(2, cx, cy - 76.0, &mut s, false);
        assert!(was_drag2);
        // Inertia should continue coasting forward smoothly and settle cleanly
        assert!(view.has_touch_inertia());
        for _ in 0..80 {
            view.tick_animations(0.016, false, &s);
        }
        assert!(view.scroll_current >= after_drag);
        assert!(!view.has_touch_inertia(), "inertia should damp to zero cleanly");
    }

    #[test]
    fn seasonal_easter_egg_hides_out_of_season_themes_until_unlocked() {
        let s = Settings::defaults();
        let mut view = SettingsViewState::default();
        view.active_page = 7;
        let client = theme::rect(0.0, 0.0, 1080.0, 720.0);

        let count_theme_opts = |v: &mut SettingsViewState| -> usize {
            v.build_snapshot(client, &s);
            v.last_snapshot
                .rows
                .iter()
                .find_map(|r| match &r.kind {
                    SettingRowKind::Dropdown {
                        id: SettingId::ColorThemePreset,
                        options,
                        ..
                    } => Some(options.len()),
                    _ => None,
                })
                .unwrap_or(0)
        };

        view.seasonal_easter_egg_unlocked = false;
        let locked_count = count_theme_opts(&mut view);
        view.seasonal_easter_egg_unlocked = true;
        let unlocked_count = count_theme_opts(&mut view);
        // 12 base options + 6 holidays = 18 when unlocked; strictly fewer when locked
        assert_eq!(unlocked_count, 18);
        assert!(locked_count < unlocked_count);
    }

    #[test]
    fn touch_outside_open_dropdown_dismisses_and_absorbs_tap() {
        let mut s = Settings::defaults();
        let mut view = SettingsViewState::default();
        view.active_page = 9; // Remote Sites page
        let client = theme::rect(0.0, 0.0, 1080.0, 720.0);
        view.build_snapshot(client, &s);

        let before_keepalive = s.remote_keepalive_enabled;
        // Open a dropdown on the page
        view.open_dropdown = Some(OpenDropdown {
            id: SettingId::RemoteRetryCount,
            anchor: theme::rect(620.0, 180.0, 920.0, 212.0),
            options: vec!["0".into(), "1".into(), "3".into(), "5".into(), "10".into()],
            selected: 2,
            hovered_opt: None,
            scroll_offset: 0,
        });
        // Find a toggle row to tap outside the dropdown
        let toggle_pt = view
            .last_snapshot
            .rows
            .iter()
            .find_map(|r| match r.kind {
                SettingRowKind::Toggle { .. } => Some((
                    (r.control_rect.left + r.control_rect.right) * 0.5,
                    (r.control_rect.top + r.control_rect.bottom) * 0.5 - view.scroll_current,
                )),
                _ => None,
            })
            .unwrap_or((300.0, 300.0));

        assert!(view.on_touch_down(10, toggle_pt.0, toggle_pt.1));
        assert!(view.open_dropdown.is_none(), "touching outside must immediately close dropdown");
        assert!(view.has_active_touch(10));
        let (was_drag, action) = view.on_touch_up(10, toggle_pt.0, toggle_pt.1, &mut s, false);
        assert!(!was_drag);
        assert!(matches!(action, SettingsAction::None), "dismiss tap must not activate underlying control");
        assert_eq!(s.remote_keepalive_enabled, before_keepalive);
    }

    #[test]
    fn touch_drag_outside_open_dropdown_dismisses_and_scrolls_settings_list() {
        let mut s = Settings::defaults();
        let mut view = SettingsViewState::default();
        view.active_page = 7; // Appearance page (scrollable)
        let client = theme::rect(0.0, 0.0, 1080.0, 620.0);
        view.build_snapshot(client, &s);
        assert!(view.scroll_max > 80.0);

        view.open_dropdown = Some(OpenDropdown {
            id: SettingId::ColorThemePreset,
            anchor: theme::rect(700.0, 120.0, 960.0, 152.0),
            options: vec!["A".into(), "B".into(), "C".into()],
            selected: 0,
            hovered_opt: None,
            scroll_offset: 0,
        });
        let cx = view.last_snapshot.content_viewport.left + 80.0;
        let cy = view.last_snapshot.content_viewport.top + 240.0;

        assert!(view.on_touch_down(11, cx, cy));
        assert!(view.open_dropdown.is_none());
        assert!(view.on_touch_move(11, cx, cy - 30.0));
        assert!(view.on_touch_move(11, cx, cy - 70.0));
        assert!(view.scroll_current > 30.0, "dragging outside open dropdown should scroll settings list");
        let (was_drag, action) = view.on_touch_up(11, cx, cy - 70.0, &mut s, false);
        assert!(was_drag);
        assert!(matches!(action, SettingsAction::None));
    }

    #[test]
    fn touch_tap_inside_open_dropdown_selects_option_and_closes() {
        let mut s = Settings::defaults();
        let mut view = SettingsViewState::default();
        view.active_page = 9;
        let client = theme::rect(0.0, 0.0, 1080.0, 720.0);
        view.build_snapshot(client, &s);

        let dd = OpenDropdown {
            id: SettingId::RemoteRetryCount,
            anchor: theme::rect(620.0, 180.0, 920.0, 212.0),
            options: vec!["0".into(), "1".into(), "3".into(), "5".into(), "10".into()],
            selected: 2,
            hovered_opt: None,
            scroll_offset: 0,
        };
        let pop_rc = view.dropdown_popup_rect(&dd);
        view.open_dropdown = Some(dd);
        // Tap option index 4 ("10")
        let tx = (pop_rc.left + pop_rc.right) * 0.5;
        let ty = pop_rc.top + 4.0 + 4.0 * 32.0 + 16.0;

        assert!(view.on_touch_down(12, tx, ty));
        assert!(view.open_dropdown.is_some(), "dropdown stays open until finger lifts for inside tap");
        let (was_drag, action) = view.on_touch_up(12, tx, ty, &mut s, false);
        assert!(!was_drag);
        assert!(view.open_dropdown.is_none());
        assert!(!matches!(action, SettingsAction::None));
        assert_eq!(s.remote_retry_count, 10);
    }

    #[test]
    fn touch_outside_open_color_picker_dismisses_and_absorbs_tap() {
        let mut s = Settings::defaults();
        let mut view = SettingsViewState::default();
        view.active_page = 7;
        let client = theme::rect(0.0, 0.0, 1080.0, 720.0);
        view.build_snapshot(client, &s);

        view.open_color_picker = Some(OpenColorPicker {
            id: SettingId::AccentColor,
            anchor: theme::rect(700.0, 180.0, 920.0, 212.0),
            current_hex: "#0078D4".into(),
            hovered_swatch: None,
            hovered_more: false,
            hovered_clear: false,
        });
        let ox = view.last_snapshot.content_viewport.left + 40.0;
        let oy = view.last_snapshot.content_viewport.top + 40.0;

        assert!(view.on_touch_down(13, ox, oy));
        assert!(view.open_color_picker.is_none());
        let (was_drag, action) = view.on_touch_up(13, ox, oy, &mut s, false);
        assert!(!was_drag);
        assert!(matches!(action, SettingsAction::None));
    }

    #[test]
    fn lan_hybrid_mode_and_128_parallel_streams_combo_input_work() {
        let mut s = Settings::defaults();
        let mut view = SettingsViewState::default();
        view.active_page = 8; // LAN / P2P page
        let client = theme::rect(0.0, 0.0, 1080.0, 720.0);

        // Select Hybrid TCP+UDP mode (index 1) and verify RUDP controls remain enabled
        let _ = view.apply_dropdown_choice(SettingId::LanTransportMode, 1, &mut s);
        assert_eq!(s.lan_transport_mode, "hybrid");
        view.build_snapshot(client, &s);
        let rudp_disabled = view.last_snapshot.rows.iter().any(|r| match &r.kind {
            SettingRowKind::Dropdown {
                id: SettingId::LanUdpMtuPayload,
                disabled_reason,
                ..
            } => disabled_reason.is_some(),
            _ => false,
        });
        assert!(!rudp_disabled, "RUDP controls must stay enabled in hybrid mode");

        // Free numeric input up to 128 and clamping above 128
        let _ = view.apply_numeric_value(SettingId::LanParallelStreams, 96, &mut s);
        assert_eq!(s.lan_parallel_streams, 96);
        let _ = view.apply_numeric_value(SettingId::LanParallelStreams, 256, &mut s);
        assert_eq!(s.lan_parallel_streams, 128);
        let _ = view.apply_dropdown_choice(SettingId::LanParallelStreams, 7, &mut s);
        assert_eq!(s.lan_parallel_streams, 128);
    }
}

#[cfg(test)]
mod ftp_placement_tests {
    use super::*;

    #[test]
    fn ftp_resume_is_only_on_remote_sites() {
        let mut settings = Settings::defaults();
        settings.ftp_resume_uploads = true;
        let count = |page| SettingsViewState::build_rows_for_page(page, &settings).into_iter().filter(|row| {
            matches!(row, SettingRowKind::Toggle { id: SettingId::FtpResumeUploads, .. })
        }).count();
        assert_eq!(count(1), 0);
        assert_eq!(count(9), 1);
    }
}
