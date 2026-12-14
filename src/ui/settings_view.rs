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

pub const SETTINGS_PAGE_COUNT: usize = 9;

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
    // Page 4: Behavior (16)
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
    BackgroundPresetGirl,
    /// Optional background image path (Appearance) + its browse action.
    BackgroundImage,
    BackgroundImageBrowse,
    FontFamily,
    FontSizePt,
    FontReset,
    // Page 8: LAN / P2P (24 — RUDP/P2P + WAN Relay + Bore + Cloudflared + Restricted WAN Pref)
    LanTransportMode,
    WanTransportPref,
    LanUdpFallbackTcp,
    LanPort,
    LanShareCodePort,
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
    LanResumeScpart,
    LanPreallocateFile,
    LanPreventSleep,
    LanFirewallCheck,
    LanWanRelayMode,
    LanBoreServer,
    LanCloudflaredAction,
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
    pub const MAX_VISIBLE: usize = 10;
    pub fn visible_count(&self) -> usize {
        self.options.len().clamp(1, Self::MAX_VISIBLE)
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
    pub toggle_anim: HashMap<SettingId, f32>,
    pub saved_flash_t: f32,
    pub status_text: String,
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
    pub toggle_anim: HashMap<SettingId, f32>,
    pub saved_flash_t: f32,
    pub status_text: String,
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
            toggle_anim: HashMap::new(),
            saved_flash_t: 0.0,
            status_text: String::new(),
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
            _ => t("settings.page.lan_p2p.subtitle").to_owned(),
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
        self.editing_id = None;
        self.focused_id = None;
        self.page_enter_t = if reduced_motion { 1.0 } else { 0.0 };
    }

    pub fn scroll_by(&mut self, delta_dip: f32) {
        self.open_dropdown = None;
        self.scroll_target = (self.scroll_target + delta_dip).clamp(0.0, self.scroll_max);
    }

    pub fn tick_animations(&mut self, dt: f32, reduced_motion: bool, _settings: &Settings) -> bool {
        let mut active = false;
        let alpha = if reduced_motion {
            1.0
        } else {
            (1.0 - (-16.0 * dt).exp()).clamp(0.05, 1.0)
        };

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
                        "Total".to_owned(),
                        "Source".to_owned(),
                        "Destination".to_owned(),
                        "Source + Destination".to_owned(),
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
                    vec!["Stream (Fast)".to_owned(), "Perfect (Re-read)".to_owned()],
                    usize::from(s.verify_perfect),
                    None,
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
                        "Disallow".to_owned(),
                        "Allow on FAT".to_owned(),
                        "Always Allow".to_owned(),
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
                rows.push(toggle_row(
                    SettingId::FtpResumeUploads,
                    t("settings.copy.ftp_resume"),
                    "",
                    s.ftp_resume_uploads,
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
                // Page 4: Behavior (all 16 controls)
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
                        "None".to_owned(),
                        "Notify".to_owned(),
                        "Run Command".to_owned(),
                        "Sleep".to_owned(),
                        "Shutdown".to_owned(),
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
                rows.push(toggle_row(
                    SettingId::ShellHookDefaultDd,
                    t("settings.shell.hook_default_dd"),
                    "",
                    s.shell_hook_default_dd,
                    Some(t("settings.inert.hook_default_dd").to_owned()),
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
                        "Liquid Glass".to_owned(),
                        "Mica (Windows 11)".to_owned(),
                        "Mica Alt (Windows 11)".to_owned(),
                        "Acrylic (Desktop Blur)".to_owned(),
                        "Solid".to_owned(),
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
                rows.push(toggle_row(
                    SettingId::WindowGlass,
                    t("settings.appearance.glass"),
                    t("settings.desc.window_glass"),
                    s.window_glass,
                    None,
                ));
                rows.push(SettingRowKind::Slider {
                    id: SettingId::GlassBlur,
                    label: t("settings.appearance.glass_blur").to_owned(),
                    desc: t("settings.desc.glass_blur").to_owned(),
                    value: s.glass_blur.clamp(0.0, 1.0),
                });
                rows.push(SettingRowKind::Slider {
                    id: SettingId::GlassTint,
                    label: t("settings.appearance.glass_tint").to_owned(),
                    desc: t("settings.desc.glass_tint").to_owned(),
                    value: s.glass_tint.clamp(0.0, 1.0),
                });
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
                rows.push(SettingRowKind::Slider {
                    id: SettingId::GlassSurfaceOpacity,
                    label: t("settings.appearance.glass_surface_opacity").to_owned(),
                    desc: t("settings.desc.glass_surface_opacity").to_owned(),
                    value: s.glass_surface_opacity.clamp(0.0, 1.0),
                });
                rows.push(toggle_row(
                    SettingId::GlassFreezeUnfocused,
                    t("settings.appearance.glass_freeze_unfocused"),
                    t("settings.desc.glass_freeze_unfocused"),
                    s.glass_freeze_unfocused,
                    None,
                ));
                rows.push(SettingRowKind::ActionButton {
                    id: SettingId::GlassReset,
                    label: t("settings.appearance.glass_reset").to_owned(),
                    desc: String::new(),
                    button_text: t("settings.appearance.glass_reset").to_owned(),
                    disabled_reason: None,
                    accent: false,
                });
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
                rows.push(SettingRowKind::ActionButton {
                    id: SettingId::BackgroundPresetGirl,
                    label: t("settings.appearance.bg_preset_girl").to_owned(),
                    desc: t("settings.desc.background_image").to_owned(),
                    button_text: t("settings.appearance.bg_preset_girl").to_owned(),
                    disabled_reason: None,
                    accent: s
                        .background_image
                        .eq_ignore_ascii_case(crate::ui::background::PRESET_SUPERCOPY_GIRL),
                });
                rows.push(SettingRowKind::TextWithBrowse {
                    id: SettingId::BackgroundImage,
                    browse_id: SettingId::BackgroundImageBrowse,
                    label: t("settings.appearance.background_image").to_owned(),
                    desc: t("settings.desc.background_image").to_owned(),
                    value: s.background_image.clone(),
                    browse_text: t("ui.browse").to_owned(),
                });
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
            _ => {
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
                        t("settings.lan.mode_auto").to_owned(),
                        t("settings.lan.mode_udp").to_owned(),
                        t("settings.lan.mode_tcp").to_owned(),
                    ],
                    match s.lan_transport_mode.as_str() {
                        "auto" => 1,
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
                let ps_vals = [1u32, 2, 4, 8, 16];
                rows.push(dropdown_row(
                    SettingId::LanParallelStreams,
                    t("settings.lan.parallel_streams"),
                    "",
                    ps_vals.iter().map(|v| v.to_string()).collect(),
                    ps_vals.iter().position(|&v| v == s.lan_parallel_streams).unwrap_or(2),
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
                        "Auto (TCP BBRv2 + HTTP/3 → HTTP/2)".to_owned(),
                        "Direct TCP BBRv2".to_owned(),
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

        let mut raw_rows = Self::build_rows_for_page(self.active_page, settings);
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
            let has_sub = match &kind {
                SettingRowKind::Toggle { desc, disabled_reason, .. }
                | SettingRowKind::Dropdown { desc, disabled_reason, .. }
                | SettingRowKind::TextInput { desc, disabled_reason, .. }
                | SettingRowKind::ComboInput { desc, disabled_reason, .. }
                | SettingRowKind::ActionButton { desc, disabled_reason, .. } => {
                    !desc.is_empty() || disabled_reason.is_some()
                }
                SettingRowKind::Slider { desc, .. } => !desc.is_empty(),
                SettingRowKind::TextWithBrowse { desc, .. }
                | SettingRowKind::DatePickerButton { desc, .. } => !desc.is_empty(),
                _ => false,
            };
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
                _ => if has_sub { 68.0 } else { 54.0 },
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
            toggle_anim: self.toggle_anim.clone(),
            saved_flash_t: self.saved_flash_t,
            status_text: self.status_text.clone(),
        };
        self.last_snapshot = snap.clone();
        snap
    }

    pub fn dropdown_popup_rect(&self, dd: &OpenDropdown) -> D2D_RECT_F {
        let item_h = 32.0f32;
        let vis = dd.visible_count();
        let pop_h = (vis as f32) * item_h + 8.0;
        let max_bot = self.last_snapshot.footer_rect.top - 6.0;
        let min_top = theme::K_FLUENT_TITLE_BAR_HEIGHT + 6.0;
        let below_top = dd.anchor.bottom + 4.0;
        let pop_top = if below_top + pop_h <= max_bot {
            below_top
        } else {
            (dd.anchor.top - 4.0 - pop_h).max(min_top)
        };
        theme::rect(dd.anchor.left, pop_top, dd.anchor.right, pop_top + pop_h)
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
                let cur = dd.hovered_opt.unwrap_or(dd.selected) as isize;
                let delta: isize = if steps > 0 { -1 } else { 1 };
                let next = (cur + delta).clamp(0, (len - 1) as isize) as usize;
                dd.hovered_opt = Some(next);
                dd.ensure_opt_visible(next);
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

        if let Some(dd_copy) = self.open_dropdown.clone() {
            let pop_rc = self.dropdown_popup_rect(&dd_copy);
            let item_h = 32.0f32;
            let next_opt = if theme::contains(pop_rc, dip_x, dip_y) {
                let slot = ((dip_y - pop_rc.top - 4.0) / item_h).floor() as isize;
                let idx = dd_copy.scroll_offset as isize + slot;
                if slot >= 0 && (slot as usize) < dd_copy.visible_count() && idx >= 0 && (idx as usize) < dd_copy.options.len() {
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
            return next_opt != prev_opt;
        }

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

    pub fn on_click(
        &mut self,
        dip_x: f32,
        dip_y: f32,
        settings: &mut Settings,
        reduced_motion: bool,
    ) -> SettingsAction {
        self.focus_visible = false;

        if let Some(dd) = self.open_dropdown.clone() {
            let pop_rc = self.dropdown_popup_rect(&dd);
            let item_h = 32.0f32;
            self.open_dropdown = None;
            if theme::contains(pop_rc, dip_x, dip_y) {
                let slot = ((dip_y - pop_rc.top - 4.0) / item_h).floor() as isize;
                let idx = dd.scroll_offset as isize + slot;
                if slot >= 0 && (slot as usize) < dd.visible_count() && idx >= 0 && (idx as usize) < dd.options.len() {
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
                            self.open_dropdown = Some(OpenDropdown {
                                id,
                                anchor,
                                options,
                                selected,
                                hovered_opt: Some(selected),
                                scroll_offset: selected
                                    .saturating_sub(OpenDropdown::MAX_VISIBLE / 2),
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
            let parsed = digits.parse::<i64>().unwrap_or(max_v).clamp(min_v, max_v);
            return self.apply_numeric_value(id, parsed, settings);
        }
        let mut theme_changed = false;
        match id {
            SettingId::DefaultDestDir => settings.default_destination_dir = trimmed.to_owned(),
            SettingId::ShortcutNewTransfer => settings.shortcut_new_transfer = trimmed.to_owned(),
            SettingId::ShortcutOpenSettings => settings.shortcut_open_settings = trimmed.to_owned(),
            SettingId::ShortcutToggleConsole => settings.shortcut_toggle_console = trimmed.to_owned(),
            SettingId::ShortcutToggleGraph => settings.shortcut_toggle_graph = trimmed.to_owned(),
            SettingId::ShortcutEditPath => settings.shortcut_edit_path = trimmed.to_owned(),
            SettingId::IncludeFilter => settings.filter_include_files = trimmed.to_owned(),
            SettingId::ExcludeFiles => settings.filter_exclude_files = trimmed.to_owned(),
            SettingId::ExcludeFolders => settings.filter_exclude_folders = trimmed.to_owned(),
            SettingId::FilterFromDate => settings.filter_from_date = trimmed.to_owned(),
            SettingId::FilterToDate => settings.filter_to_date = trimmed.to_owned(),
            SettingId::PostCommand => settings.post_command = trimmed.to_owned(),
            SettingId::WebhookUrl => settings.webhook_url = trimmed.to_owned(),
            SettingId::LogPath => settings.log_path = trimmed.to_owned(),
            SettingId::BackgroundImage => settings.background_image = trimmed.to_owned(),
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
            SettingId::LanTransportMode => {
                settings.lan_transport_mode = match choice {
                    1 => "auto",
                    2 => "udp",
                    3 => "tcp",
                    _ => "duplex",
                }
                .to_owned();
            }
            SettingId::LanParallelStreams => {
                let vals = [1u32, 2, 4, 8, 16];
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
            SettingId::ShellInstall => return SettingsAction::ShellInstall,
            SettingId::ShellUninstall => return SettingsAction::ShellUninstall,
            SettingId::ShellElevate => return SettingsAction::ShellElevate,
            SettingId::LanCloudflaredAction => return SettingsAction::DownloadCloudflared,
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
            SettingId::MinimizeToTray => settings.minimize_to_tray = !settings.minimize_to_tray,
            SettingId::CloseToTray => settings.close_to_tray = !settings.close_to_tray,
            SettingId::ShowNotifications => settings.show_notifications = !settings.show_notifications,
            SettingId::PlaySounds => settings.play_sounds = !settings.play_sounds,
            SettingId::ConfirmMove => settings.confirm_on_move = !settings.confirm_on_move,
            SettingId::ConfirmSyncDelete => settings.confirm_on_sync_delete = !settings.confirm_on_sync_delete,
            SettingId::SerialMove => settings.serial_move = !settings.serial_move,
            SettingId::MoveSizeDate => settings.move_size_date = !settings.move_size_date,
            SettingId::MoveVerify => settings.move_verify = !settings.move_verify,
            SettingId::SyncDeleteFirst => settings.sync_delete_first = !settings.sync_delete_first,
            SettingId::ModifiedNameSameDir => settings.modified_name_same_dir = !settings.modified_name_same_dir,
            SettingId::PreventSleep => settings.prevent_sleep = !settings.prevent_sleep,
            SettingId::ShellEnable => settings.shell_enabled = !settings.shell_enabled,
            SettingId::ShellRcCopy => settings.shell_right_click_copy = !settings.shell_right_click_copy,
            SettingId::ShellRcDelete => settings.shell_right_click_delete = !settings.shell_right_click_delete,
            SettingId::ShellRcPaste => settings.shell_right_click_paste = !settings.shell_right_click_paste,
            SettingId::ShellSubMenu => settings.shell_sub_menu = !settings.shell_sub_menu,
            SettingId::ShellDdCopy => settings.shell_dd_copy = !settings.shell_dd_copy,
            SettingId::ShellDdMove => settings.shell_dd_move = !settings.shell_dd_move,
            SettingId::ShellDdSubMenu => settings.shell_dd_sub_menu = !settings.shell_dd_sub_menu,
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
            SettingId::BackgroundPresetGirl => {
                settings.background_image =
                    crate::ui::background::PRESET_SUPERCOPY_GIRL.to_owned();
                settings.window_glass = true;
                if settings.backdrop_material == "solid" {
                    settings.backdrop_material = "liquid_glass".to_owned();
                }
                theme_changed = true;
            }
            SettingId::LanUdpFallbackTcp => settings.lan_udp_fallback_tcp = !settings.lan_udp_fallback_tcp,
            SettingId::LanEnabled => settings.lan_multicast_enable = !settings.lan_multicast_enable,
            SettingId::LanFilterVirtualNic => settings.lan_filter_virtual_nic = !settings.lan_filter_virtual_nic,
            SettingId::LanRequirePin => settings.lan_require_pin = !settings.lan_require_pin,
            SettingId::LanAutoAcceptTrusted => settings.lan_auto_accept_trusted = !settings.lan_auto_accept_trusted,
            SettingId::LanSha256Verify => settings.lan_sha256_verify = !settings.lan_sha256_verify,
            SettingId::LanResumeScpart => settings.lan_resume_scpart = !settings.lan_resume_scpart,
            SettingId::LanPreallocateFile => settings.lan_preallocate_file = !settings.lan_preallocate_file,
            SettingId::LanPreventSleep => settings.lan_prevent_sleep = !settings.lan_prevent_sleep,
            SettingId::LanFirewallCheck => settings.lan_auto_firewall = !settings.lan_auto_firewall,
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
}
