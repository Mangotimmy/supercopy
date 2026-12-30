//! Main-window layout model and hit-testing primitives.
//!
//! Port of the `Layout`, `UiHit`, `HitResult` and list-geometry helpers declared in
//! `src/ui/Renderer.h` (design contract section 9). All rectangles are DIPs and are filled in by
//! `MainWindow`; drawing and hit-testing share the same rectangles so they can never drift.

use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;

use crate::ui::theme;

/// Every clickable region in the main window (port of `UiHit`).
///
/// The first block (`None`..=`List`) keeps the original numbering; the second block is appended by
/// the design contract (9.2) and must never renumber the values above it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum UiHit {
    /// Nothing.
    #[default]
    None,
    /// Command-row "Add Files".
    AddFiles,
    /// Command-row "Add Folder".
    AddFolder,
    /// Command-row "Remove".
    Remove,
    /// Command-row "Clear".
    Clear,
    /// Destination "Browse".
    Browse,
    /// Copy action (legacy).
    Copy,
    /// Move action (legacy).
    Move,
    /// Legacy advanced-panel toggle.
    AdvancedToggle,
    /// Legacy verify checkbox.
    AdvancedVerify,
    /// Legacy timestamps checkbox.
    AdvancedTimestamps,
    /// Legacy attributes checkbox.
    AdvancedAttributes,
    /// Legacy ACL checkbox.
    AdvancedAcl,
    /// Legacy conflict-policy control.
    AdvancedPolicy,
    /// Legacy workers "-".
    AdvancedWorkersMinus,
    /// Legacy workers "+".
    AdvancedWorkersPlus,
    /// Pause action.
    Pause,
    /// Resume action.
    Resume,
    /// Cancel action.
    Cancel,
    /// File-list body.
    List,
    // Appended by the design contract (9.2): never renumber the values above.
    /// Source summary field/drop target.
    SourceField,
    /// Destination text field.
    DestinationField,
    /// Transfer segmented control: Copy.
    RailModeCopy,
    /// Transfer segmented control: Move.
    RailModeMove,
    /// Overwrite policy segment.
    RailPolicyOverwrite,
    /// Skip policy segment.
    RailPolicySkip,
    /// Rename policy segment.
    RailPolicyRename,
    /// Verify checkbox.
    RailVerify,
    /// Timestamps checkbox.
    RailTimestamps,
    /// Attributes checkbox.
    RailAttributes,
    /// ACL checkbox.
    RailAcl,
    /// Workers "-".
    RailWorkersMinus,
    /// Workers "+".
    RailWorkersPlus,
    /// Empty-state "Add Files".
    EmptyAddFiles,
    /// Empty-state "Add Folder".
    EmptyAddFolder,
    /// Empty-state interactive seasonal mascot centerpiece (click -> strike -> roll out -> return).
    EmptySeasonalCenterpiece,
    /// Empty-state one-click "Paste N copied items from clipboard (Ctrl+V)" pill.
    EmptyPasteClipboard,
    /// Swap source and target paths.
    SwapPaths,
    // Fluent Redesign Hit Targets
    SidebarHamburger,
    /// Title bar `⋯` button: opens the application menu (the old top bar's five menus).
    AppMenuOverflow,
    SidebarNavTransfers,
    SidebarNavHistory,
    /// Home page (new in 1.0.29).
    SidebarNavHome,
    /// Job Management page (new in 1.0.29).
    SidebarNavJobs,
    /// Home choice card (`0..=3`) and the receive-code button.
    HomeCard(u8),
    HomeReceive,
    /// Jobs page actions and row selection.
    JobsNew,
    JobsRun,
    JobsEdit,
    JobsDelete,
    JobRow(u8),
    SidebarDevicePc,
    SidebarDeviceT7,
    SidebarDriveCard,
    SidebarSettings,
    NewTransfer,
    SearchBox,
    ActivePause,
    ActiveCancel,
    ActiveGraphToggle,
    ActiveRetryFailed,
    ActiveErrorToggle,
    QueueCancel0,
    QueueCancel1,
    QueueCancel2,
    QueueScrollbar,
    /// Self-drawn window caption buttons.
    CaptionMinimize,
    CaptionMaximize,
    CaptionClose,
    /// Closes the composer page.
    ComposerClose,
    /// Command-palette / file search result row.
    SearchResult(usize),
    /// Sidebar mount row.
    SidebarMount(usize),
    /// Scrollable sidebar device row (unlimited disks).
    SidebarDeviceIdx(usize),
    EmptyShareCode,
    LanShareCode,
    LanEnterCode,
    LanRecvSendBack,
    LanDropSend,
    LanShowShareCode,
    LanRefreshPeers,
    LanDirect,
    LanHotspot,
    LanMobileShare,
    LanQuickSave,
    LanGoogleAccount,
    LanQuickShareQr,
    LanMobileOpenFolder,
    LanMobileDismissBanner,
    SidebarAddMount,
    SidebarManageSites,
    BrowserUp,
    BrowserRefresh,
    BrowserAddTransfer,
    BrowserSetDest,
    BrowserRow(usize),
    SidebarMountAction(usize),
    BrowserSelectAll,
    BrowserSortName,
    BrowserSortSize,
    BrowserSortModified,
    BrowserRowCheck(usize),
    ConsoleDrawerClose,
    ConsoleDrawerClear,
    ConsoleDrawerCopy,
    ConsoleDrawerNative,
    FooterMiniPause,
    FooterSpeedLimit,
    BrowserDualToggle,
    BrowserDestChange,
    BrowserDestClear,
    BrowserCrumb(usize, usize),
    BrowserCrumbsEmpty(usize),
    BrowserEditPath(usize),
    BrowserFilterClear(usize),
    BrowserPaneActivate(usize),
    BrowserPaneSelectAll(usize),
    BrowserPaneSort(usize, u8),
    BrowserPaneRowCheck(usize, usize),
    BrowserPaneRow(usize, usize),
    EmptyAddRemote,
    BrowserDualCopy,
    BrowserDualMove,
    BrowserDualSwap,
    BrowserToggleHidden,
    BrowserSplitter,
    BrowserPaneDrivePicker(usize),
    BrowserPaneUp(usize),
    BrowserPaneRefresh(usize),
    SidebarNavSites,
    SidebarNavLan,
    SiteSelect(usize),
    SiteTab(u8),
    SiteProtoNext,
    SiteSmbRescan,
    SiteSmbSelect(usize),
    SitePassiveToggle,
    SiteUntrustedToggle,
    SiteAnonToggle,
    SiteUncAuthToggle,
    SiteKeepaliveToggle,
    SiteReuseTlsToggle,
    SiteCacheDirToggle,
    SitePassEye,
    SiteEditField(u8),
    SiteNew,
    SiteDelete,
    SiteSave,
    SiteTest,
    SiteMount,
    SiteIpVerNext,
    SiteMinTlsNext,
    SiteMaxTlsNext,
    SiteHostKeyNext,
    SiteKnownHostsToggle,
    SiteCharsetNext,
    SiteXferModeNext,
    SiteBufferNext,
    LanFixFirewall,
    LanRefreshNetwork,
    LanAddFiles,
    LanAddFolder,
    LanClearFiles,
    LanQueuedToggle(usize),
    LanQueuedRemove(usize),
    HistoryRow(usize),
    HistoryOpenExplorer(usize),
    LanSelectPeer(usize),
    LanSend,
    LanPickDest,
    LanOpenDest,
    LanToggleMode,
    LanOfferAccept,
    LanOfferDecline,
    LanOfferTrust,
    SidebarNavTransfersSub,
    SidebarNavLanSub,
    LanDropAddFiles,
    LanDropAddFolder,
    LanDropDisconnect,
    LanTabSend,
    LanTabReceive,
    LanDropZone,
    LanDestPath,
    // Phase 1C–1F: Remote recovery, mount path suggestions, P2P floating hint card & diagnostics
    SiteRecoverAction,
    SitePathSuggest(usize),
    SiteAutocorrectUndo,
    P2pHintAction(usize),
    P2pHintExpand,
    P2pHintClose,
    P2pHintDismissSession,
    RecoveryBannerSafeMode,
    RecoveryBannerTroubleshooter,
    RecoveryBannerDismiss,
    DiagRescan,
    DiagExportZip,
    DiagOpenLogs,
    DiagFixItem(usize),
    DiagSelectLog(usize),
    // Phase 2: Branded hat, Quick Theme Popover, Empty/Home/Queue/Snackbar upgrades
    TitleBrandHat,
    QuickThemeBtn,
    QuickThemePopover,
    ThemePopoverMode(u8),
    ThemePopoverPreset(usize),
    ThemePopoverDecorToggle,
    ThemePopoverBackdropToggle,
    ThemePopoverHat(usize),
    EmptyRecentDest(usize),
    HomeCustomizeTheme,
    HomeRecentRerun(usize),
    HomeRecentOpen(usize),
    QueuePromote(usize),
    SnackbarAction,
    SnackbarDismiss,
    // Phase 3: Mini-Mode, Pinned Destinations, History Filters, Space Runway, Breadcrumb & Inspector
    MiniModeToggle,
    MiniPauseToggle,
    MiniCancel,
    MiniRestore,
    SidebarPinnedDest(usize),
    ComposerPinCurrent,
    ComposerPinnedDest(usize),
    HistoryFilter(u8),
    HistoryRerun(usize),
    HistoryExport(usize),
    RunwayChangeDest,
    BrowserCrumbChevron(usize, usize),
    BrowserInspectorToggle,
    BrowserInspectorHash,
    BrowserInspectorCopy,
}

/// Result of a hit test: the region plus the absolute list row under the pointer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HitResult {
    /// Hit region.
    pub hit: UiHit,
    /// Absolute row index (`-1` when not over a row).
    pub row: i32,
}

/// Per-pane geometry for Single-Pane (`browser_panes[0]`) or Dual-Pane (`browser_panes[0..2]`).
#[derive(Debug, Clone, PartialEq)]
pub struct PaneLayout {
    pub bounds: D2D_RECT_F,
    pub mini_bar: D2D_RECT_F,
    pub role_badge: D2D_RECT_F,
    pub drive_picker: D2D_RECT_F,
    pub btn_up: D2D_RECT_F,
    pub btn_refresh: D2D_RECT_F,
    pub crumbs: D2D_RECT_F,
    pub crumbs_edit_btn: D2D_RECT_F,
    pub filter_bar: D2D_RECT_F,
    pub filter_clear: D2D_RECT_F,
    pub header: D2D_RECT_F,
    pub col_check: D2D_RECT_F,
    pub col_name: D2D_RECT_F,
    pub col_size: D2D_RECT_F,
    pub col_modified: D2D_RECT_F,
    pub rows: [D2D_RECT_F; 32],
    pub visible_rows: usize,
    pub scrollbar: D2D_RECT_F,
    pub status: D2D_RECT_F,
}

impl Default for PaneLayout {
    fn default() -> Self {
        Self {
            bounds: theme::EMPTY_RECT,
            mini_bar: theme::EMPTY_RECT,
            role_badge: theme::EMPTY_RECT,
            drive_picker: theme::EMPTY_RECT,
            btn_up: theme::EMPTY_RECT,
            btn_refresh: theme::EMPTY_RECT,
            crumbs: theme::EMPTY_RECT,
            crumbs_edit_btn: theme::EMPTY_RECT,
            filter_bar: theme::EMPTY_RECT,
            filter_clear: theme::EMPTY_RECT,
            header: theme::EMPTY_RECT,
            col_check: theme::EMPTY_RECT,
            col_name: theme::EMPTY_RECT,
            col_size: theme::EMPTY_RECT,
            col_modified: theme::EMPTY_RECT,
            rows: [theme::EMPTY_RECT; 32],
            visible_rows: 0,
            scrollbar: theme::EMPTY_RECT,
            status: theme::EMPTY_RECT,
        }
    }
}

/// Layout of the main window in device-independent pixels (port of `struct Layout`).
///
/// Legacy fields stay for compatibility; the design-contract fields are appended and default to
/// empty so the layout computation can fill only what the current renderer consumes.
/// Dynamically estimates a UI button/label width in DIPs from its translated text,
/// accurately weighting CJK full-width glyphs (~13.5 DIP) vs Latin/ASCII (~7.6 DIP).
pub fn measure_ui_text_width(text: &str, pad_x: f32, min_w: f32) -> f32 {
    let mut w = 0.0f32;
    for ch in text.chars() {
        if ch as u32 >= 0x2E80 {
            w += 15.0;
        } else if ch.is_ascii_uppercase() || ch == 'W' || ch == 'M' {
            w += 9.4;
        } else if ch == 'i' || ch == 'l' || ch == 'I' || ch == '.' || ch == ' ' {
            w += 5.2;
        } else {
            w += 8.0;
        }
    }
    (w + pad_x * 2.0).max(min_w)
}

/// Estimates natural button/chip width at a specific DIP font size (e.g. 13px standard buttons or
/// 12px compact controls) with exact horizontal padding (`pad_x` per side) so labels never clip.
pub fn measure_text_width_at_px(text: &str, font_px: f32, pad_x: f32, min_w: f32) -> f32 {
    let scale = (font_px / 14.0).clamp(0.75, 1.5);
    let mut w = 0.0f32;
    for ch in text.chars() {
        if ch as u32 >= 0x2E80 {
            w += 14.5 * scale;
        } else if ch.is_ascii_uppercase() || ch == 'W' || ch == 'M' {
            w += 9.0 * scale;
        } else if ch == 'i' || ch == 'l' || ch == 'I' || ch == '.' || ch == ' ' {
            w += 4.8 * scale;
        } else {
            w += 7.6 * scale;
        }
    }
    (w + pad_x * 2.0).ceil().max(min_w)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Layout {
    /// Whole client area.
    pub client: D2D_RECT_F,
    /// Legacy command/toolbar row.
    pub toolbar: D2D_RECT_F,
    /// Legacy Add Files button.
    pub add_files: D2D_RECT_F,
    /// Legacy Add Folder button.
    pub add_folder: D2D_RECT_F,
    /// Legacy Remove button.
    pub remove_button: D2D_RECT_F,
    /// Legacy Clear button.
    pub clear_button: D2D_RECT_F,
    /// Legacy list frame.
    pub list_frame: D2D_RECT_F,
    /// Legacy advanced-panel toggle.
    pub advanced_toggle: D2D_RECT_F,
    /// Legacy advanced panel.
    pub advanced_panel: D2D_RECT_F,
    /// Legacy advanced verify checkbox.
    pub advanced_verify: D2D_RECT_F,
    /// Legacy advanced timestamps checkbox.
    pub advanced_timestamps: D2D_RECT_F,
    /// Legacy advanced attributes checkbox.
    pub advanced_attributes: D2D_RECT_F,
    /// Legacy advanced ACL checkbox.
    pub advanced_acl: D2D_RECT_F,
    /// Legacy advanced policy control.
    pub advanced_policy: D2D_RECT_F,
    /// Legacy workers "-".
    pub advanced_workers_minus: D2D_RECT_F,
    /// Legacy workers "+".
    pub advanced_workers_plus: D2D_RECT_F,
    /// Legacy destination label.
    pub destination_label: D2D_RECT_F,
    /// Legacy destination box.
    pub destination_box: D2D_RECT_F,
    /// Legacy browse button.
    pub browse_button: D2D_RECT_F,
    /// Legacy copy button.
    pub copy_button: D2D_RECT_F,
    /// Legacy move button.
    pub move_button: D2D_RECT_F,
    /// Legacy status strip.
    pub status_strip: D2D_RECT_F,
    /// Legacy progress track.
    pub progress_track: D2D_RECT_F,
    /// Legacy pause button.
    pub pause_button: D2D_RECT_F,
    /// Legacy resume button.
    pub resume_button: D2D_RECT_F,
    /// Legacy cancel button.
    pub cancel_button: D2D_RECT_F,

    /// Legacy row height (the design-contract layout sets 32 DIP).
    pub row_height: f32,
    /// Number of fully visible rows.
    pub visible_rows: i32,
    /// Legacy advanced panel open flag.
    pub advanced_open: bool,

    // ---- Design-contract additions (02-design-system.md 9.2), all defaulted ----
    /// Command row (Add Files / Add Folder / Remove / Clear + selection summary).
    pub command_row: D2D_RECT_F,
    /// Source/destination form row.
    pub source_row: D2D_RECT_F,
    /// Source label.
    pub source_label: D2D_RECT_F,
    /// Source summary field (drop target).
    pub source_field: D2D_RECT_F,
    /// Swap source and target button.
    pub swap_button: D2D_RECT_F,
    /// Destination row.
    pub destination_row: D2D_RECT_F,
    /// Destination field.
    pub destination_field: D2D_RECT_F,
    /// List header band.
    pub list_header: D2D_RECT_F,
    /// List body (virtualized rows).
    pub list_body: D2D_RECT_F,
    /// List header "Name" cell.
    pub list_header_name: D2D_RECT_F,
    /// List header "Size" cell.
    pub list_header_size: D2D_RECT_F,
    /// List header "State" cell.
    pub list_header_state: D2D_RECT_F,
    /// List header "Progress" cell.
    pub list_header_progress: D2D_RECT_F,
    /// Options rail card.
    pub options_rail: D2D_RECT_F,
    /// Rail "Transfer" group.
    pub rail_transfer: D2D_RECT_F,
    /// Rail transfer segmented control.
    pub rail_mode: D2D_RECT_F,
    /// Rail "If exists" policy group.
    pub rail_policy: D2D_RECT_F,
    /// Rail "Options" group.
    pub rail_options: D2D_RECT_F,
    /// Rail verify checkbox.
    pub rail_verify: D2D_RECT_F,
    /// Rail timestamps checkbox.
    pub rail_timestamps: D2D_RECT_F,
    /// Rail attributes checkbox.
    pub rail_attributes: D2D_RECT_F,
    /// Rail ACL checkbox.
    pub rail_acl: D2D_RECT_F,
    /// Rail "Performance" group.
    pub rail_performance: D2D_RECT_F,
    /// Rail workers stepper.
    pub rail_workers: D2D_RECT_F,
    /// Rail workers "-".
    pub rail_workers_minus: D2D_RECT_F,
    /// Rail workers value.
    pub rail_workers_value: D2D_RECT_F,
    /// Rail workers "+".
    pub rail_workers_plus: D2D_RECT_F,
    /// Action strip (bottom of the window).
    pub action_strip: D2D_RECT_F,
    /// Progress percent text.
    pub progress_percent: D2D_RECT_F,
    /// Status state line.
    pub state_text: D2D_RECT_F,
    /// Status detail line.
    pub detail_text: D2D_RECT_F,
    /// Copy primary action.
    pub action_copy: D2D_RECT_F,
    /// Move primary action.
    pub action_move: D2D_RECT_F,
    /// Pause action.
    pub action_pause: D2D_RECT_F,
    /// Resume action.
    pub action_resume: D2D_RECT_F,
    /// Cancel action.
    pub action_cancel: D2D_RECT_F,
    /// Empty-state block.
    pub empty_state: D2D_RECT_F,
    /// Empty-state title.
    pub empty_title: D2D_RECT_F,
    /// Empty-state body.
    pub empty_body: D2D_RECT_F,
    /// Empty-state "Add Files".
    pub empty_add_files: D2D_RECT_F,
    /// Empty-state "Add Folder".
    pub empty_add_folder: D2D_RECT_F,
    /// List header height.
    pub list_header_height: f32,
    /// Options rail width.
    pub rail_width: f32,
    /// Rail scroll offset in DIPs (compact only; 0 at regular sizes).
    pub rail_scroll_offset: f32,
    /// Action cluster width.
    pub action_cluster_width: f32,
    /// Status strip height.
    pub status_height: f32,
    /// Compact layout active.
    pub compact: bool,
    /// Tight layout active.
    pub tight: bool,
    // Fluent Redesign Rectangles
    pub sidebar: D2D_RECT_F,
    pub sidebar_hamburger: D2D_RECT_F,
    pub sidebar_workspace_label: D2D_RECT_F,
    pub sidebar_nav_transfers: D2D_RECT_F,
    pub sidebar_nav_transfers_sub: D2D_RECT_F,
    pub sidebar_nav_history: D2D_RECT_F,
    /// Home page entry (new in 1.0.29) and Job Management entry.
    pub sidebar_nav_home: D2D_RECT_F,
    pub sidebar_nav_jobs: D2D_RECT_F,
    pub sidebar_devices_label: D2D_RECT_F,
    pub sidebar_devices_viewport: D2D_RECT_F,
    pub sidebar_devices_scrollbar: D2D_RECT_F,
    pub sidebar_device_pc: D2D_RECT_F,
    pub sidebar_device_t7: D2D_RECT_F,
    pub sidebar_drive_card: D2D_RECT_F,
    pub sidebar_drive_bar: D2D_RECT_F,
    pub sidebar_settings: D2D_RECT_F,
    /// `false` when the sidebar is collapsed (the hamburger's other state). Every `sidebar_*`
    /// rectangle above is then empty, so drawing and hit-testing skip the pane for free.
    pub sidebar_visible: bool,
    /// The `⋯` application-menu button in the title bar, left of the caption cluster.
    pub app_menu_button: D2D_RECT_F,
    pub title_bar: D2D_RECT_F,
    pub search_box: D2D_RECT_F,
    pub search_panel: D2D_RECT_F,
    pub search_rows: [D2D_RECT_F; 8],
    pub sidebar_mounts_label: D2D_RECT_F,
    pub sidebar_add_mount: D2D_RECT_F,
    pub sidebar_manage_sites: D2D_RECT_F,
    pub sidebar_devices_region: D2D_RECT_F,
    pub sidebar_mount_rows: [D2D_RECT_F; 6],
    pub browser_crumbs: D2D_RECT_F,
    pub browser_up: D2D_RECT_F,
    pub browser_refresh: D2D_RECT_F,
    pub browser_add_transfer: D2D_RECT_F,
    pub browser_set_dest: D2D_RECT_F,
    pub browser_header: D2D_RECT_F,
    pub browser_rows: [D2D_RECT_F; 24],
    pub browser_visible_rows: usize,
    pub browser_status: D2D_RECT_F,
    pub content_area: D2D_RECT_F,
    pub content_title: D2D_RECT_F,
    pub content_subtitle: D2D_RECT_F,
    pub new_transfer_btn: D2D_RECT_F,
    pub active_card: D2D_RECT_F,
    pub active_card_icon: D2D_RECT_F,
    pub active_card_title: D2D_RECT_F,
    pub active_card_subtitle: D2D_RECT_F,
    pub active_card_retry_failed: D2D_RECT_F,
    pub active_card_pause: D2D_RECT_F,
    pub active_card_cancel: D2D_RECT_F,
    pub active_card_graph_toggle: D2D_RECT_F,
    pub active_card_paths: D2D_RECT_F,
    pub active_card_percent: D2D_RECT_F,
    pub active_card_progress_text: D2D_RECT_F,
    pub active_card_fly_stage: D2D_RECT_F,
    pub active_card_eta: D2D_RECT_F,
    pub active_card_progress_bar: D2D_RECT_F,
    pub active_card_chart: D2D_RECT_F,
    pub active_card_error_banner: D2D_RECT_F,
    pub active_card_error_toggle: D2D_RECT_F,
    pub active_card_stats_col1: D2D_RECT_F,
    pub active_card_stats_col2: D2D_RECT_F,
    pub active_card_stats_col3: D2D_RECT_F,
    pub queue_header: D2D_RECT_F,
    pub queue_card: D2D_RECT_F,
    pub queue_row_0: D2D_RECT_F,
    pub queue_row_1: D2D_RECT_F,
    pub queue_row_2: D2D_RECT_F,
    pub queue_cancel_0: D2D_RECT_F,
    pub queue_cancel_1: D2D_RECT_F,
    pub queue_cancel_2: D2D_RECT_F,
    pub queue_scrollbar: D2D_RECT_F,
    pub footer_status: D2D_RECT_F,
    pub footer_left: D2D_RECT_F,
    pub footer_center: D2D_RECT_F,
    pub footer_right: D2D_RECT_F,
    pub startup_spinner: D2D_RECT_F,
    pub startup_title: D2D_RECT_F,
    pub startup_subtitle: D2D_RECT_F,
    pub startup_status: D2D_RECT_F,
    /// Self-drawn caption buttons (the window has no OS caption).
    pub caption_minimize: D2D_RECT_F,
    pub caption_maximize: D2D_RECT_F,
    pub caption_close: D2D_RECT_F,
    /// Column that an empty transfer list occupies.
    pub fluent_empty_zone: D2D_RECT_F,
    /// Region the composer page (legacy form/list/rail) is laid out for and drawn into.
    pub composer_sheet: D2D_RECT_F,
    /// The composer page's close control.
    pub composer_close: D2D_RECT_F,
    /// Whole queue rows the current height allows (`0` hides the queue card entirely).
    pub queue_rows_visible: i32,
    /// The one effective DPI this layout was computed for (contract 4.4: `renderer.dpi()` must
    /// equal this value; all geometry here stays in DIPs).
    pub dpi: u32,
    pub sidebar_device_bars: [D2D_RECT_F; 2],
    pub sidebar_mount_actions: [D2D_RECT_F; 6],
    pub browser_col_check: D2D_RECT_F,
    pub browser_col_name: D2D_RECT_F,
    pub browser_col_size: D2D_RECT_F,
    pub browser_col_modified: D2D_RECT_F,
    pub browser_scrollbar: D2D_RECT_F,
    pub console_drawer: D2D_RECT_F,
    pub console_drawer_header: D2D_RECT_F,
    pub console_drawer_body: D2D_RECT_F,
    pub console_btn_clear: D2D_RECT_F,
    pub console_btn_copy: D2D_RECT_F,
    pub console_btn_native: D2D_RECT_F,
    pub console_btn_close: D2D_RECT_F,
    pub browser_dual_pane: bool,
    pub browser_dual_toggle: D2D_RECT_F,
    pub browser_dest_bar: D2D_RECT_F,
    pub browser_dest_change: D2D_RECT_F,
    pub browser_dest_clear: D2D_RECT_F,
    pub browser_panes: [PaneLayout; 2],
    pub footer_mini_bar: D2D_RECT_F,
    pub footer_mini_pause: D2D_RECT_F,
    pub footer_speed_pill: D2D_RECT_F,
    pub fluent_empty_add_files: D2D_RECT_F,
    pub fluent_empty_add_folder: D2D_RECT_F,
    pub fluent_empty_add_remote: D2D_RECT_F,
    pub fluent_empty_share_code: D2D_RECT_F,
    pub fluent_empty_centerpiece: D2D_RECT_F,
    pub fluent_empty_paste_clipboard: D2D_RECT_F,
    /// Home page ("what do you want to do") card grid + receive-code button.
    pub home_cards: [D2D_RECT_F; 4],
    pub home_receive_btn: D2D_RECT_F,
    /// Jobs page list + action buttons and row height.
    pub jobs_list: D2D_RECT_F,
    pub jobs_new_btn: D2D_RECT_F,
    pub jobs_run_btn: D2D_RECT_F,
    pub jobs_edit_btn: D2D_RECT_F,
    pub jobs_delete_btn: D2D_RECT_F,
    pub jobs_row_height: f32,
    pub browser_dual_copy: D2D_RECT_F,
    pub browser_dual_move: D2D_RECT_F,
    pub browser_dual_swap: D2D_RECT_F,
    pub browser_show_hidden: D2D_RECT_F,
    pub browser_splitter: D2D_RECT_F,
    pub sidebar_nav_sites: D2D_RECT_F,
    pub sidebar_nav_lan: D2D_RECT_F,
    pub sidebar_nav_lan_sub: D2D_RECT_F,
    pub lan_drop_zone: D2D_RECT_F,
    pub lan_drop_add_files: D2D_RECT_F,
    pub lan_drop_add_folder: D2D_RECT_F,
    pub lan_drop_send: D2D_RECT_F,
    pub lan_drop_show_code: D2D_RECT_F,
    pub lan_drop_list_area: D2D_RECT_F,
    pub lan_drop_disconnect: D2D_RECT_F,
    pub sites_list_card: D2D_RECT_F,
    pub sites_rows: [D2D_RECT_F; 16],
    pub sites_btn_new: D2D_RECT_F,
    pub sites_btn_delete: D2D_RECT_F,
    pub sites_detail_card: D2D_RECT_F,
    pub sites_tabs: [D2D_RECT_F; 3],
    pub site_field_name: D2D_RECT_F,
    pub site_proto_btn: D2D_RECT_F,
    pub site_field_host: D2D_RECT_F,
    pub site_field_port: D2D_RECT_F,
    pub site_field_user: D2D_RECT_F,
    pub site_field_pass: D2D_RECT_F,
    pub site_pass_eye: D2D_RECT_F,
    pub site_field_path: D2D_RECT_F,
    pub site_smb_card: D2D_RECT_F,
    pub site_smb_rescan: D2D_RECT_F,
    pub site_smb_rows: Vec<D2D_RECT_F>,
    pub site_chk_passive: D2D_RECT_F,
    pub site_chk_untrusted: D2D_RECT_F,
    pub site_chk_anon: D2D_RECT_F,
    pub site_chk_unc_auth: D2D_RECT_F,
    pub site_unc_field_user: D2D_RECT_F,
    pub site_unc_field_pass: D2D_RECT_F,
    pub site_unc_pass_eye: D2D_RECT_F,
    pub site_field_timeout: D2D_RECT_F,
    pub site_chk_keepalive: D2D_RECT_F,
    pub site_field_keepalive_secs: D2D_RECT_F,
    pub site_btn_ip_ver: D2D_RECT_F,
    pub site_btn_min_tls: D2D_RECT_F,
    pub site_btn_max_tls: D2D_RECT_F,
    pub site_chk_reuse_tls: D2D_RECT_F,
    pub site_btn_host_key: D2D_RECT_F,
    pub site_chk_known_hosts: D2D_RECT_F,
    pub site_btn_charset: D2D_RECT_F,
    pub site_chk_cache_dir: D2D_RECT_F,
    pub site_btn_xfer_mode: D2D_RECT_F,
    pub site_btn_buffer: D2D_RECT_F,
    pub site_btn_save: D2D_RECT_F,
    pub site_btn_test: D2D_RECT_F,
    pub site_btn_mount: D2D_RECT_F,
    pub site_recover_btn: D2D_RECT_F,
    pub site_autocorrect_undo_btn: D2D_RECT_F,
    pub site_suggest_popup: D2D_RECT_F,
    pub site_suggest_rows: [D2D_RECT_F; 8],
    pub quick_theme_btn: D2D_RECT_F,
    pub mini_mode_btn: D2D_RECT_F,
    pub mini_restore_btn: D2D_RECT_F,
    pub title_brand_rect: D2D_RECT_F,
    pub p2p_hint_card: D2D_RECT_F,
    pub p2p_hint_close: D2D_RECT_F,
    pub p2p_hint_expand: D2D_RECT_F,
    pub p2p_hint_dismiss_chk: D2D_RECT_F,
    pub p2p_hint_actions: [D2D_RECT_F; 4],
    pub snackbar_rect: D2D_RECT_F,
    pub snackbar_action_btn: D2D_RECT_F,
    pub snackbar_close_btn: D2D_RECT_F,
    pub empty_recent_chips: [D2D_RECT_F; 3],
    pub home_stats_rects: [D2D_RECT_F; 3],
    pub home_recent_rows: [D2D_RECT_F; 4],
    pub home_recent_rerun: [D2D_RECT_F; 4],
    pub home_recent_open: [D2D_RECT_F; 4],
    pub home_customize_theme_btn: D2D_RECT_F,
    pub queue_promote_btns: [D2D_RECT_F; 3],
    pub history_filter_chips: [D2D_RECT_F; 5],
    pub runway_bar_rect: D2D_RECT_F,
    pub runway_change_btn: D2D_RECT_F,
    pub browser_inspector_btn: D2D_RECT_F,
    pub browser_inspector_panel: D2D_RECT_F,
    pub browser_inspector_hash_btn: D2D_RECT_F,
    pub browser_inspector_copy_btn: D2D_RECT_F,
    pub theme_popover_rect: D2D_RECT_F,
    pub recovery_banner_rect: D2D_RECT_F,
    pub recovery_btn_safe: D2D_RECT_F,
    pub recovery_btn_diag: D2D_RECT_F,
    pub recovery_btn_dismiss: D2D_RECT_F,
    pub lan_status_banner: D2D_RECT_F,
    pub lan_btn_fix_firewall: D2D_RECT_F,
    pub lan_btn_refresh_network: D2D_RECT_F,
    pub lan_btn_hotspot: D2D_RECT_F,
    pub lan_btn_direct: D2D_RECT_F,
    pub lan_btn_mobile_share: D2D_RECT_F,
    pub lan_btn_quick_save: D2D_RECT_F,
    pub lan_btn_google_account: D2D_RECT_F,
    pub lan_btn_quick_share_qr: D2D_RECT_F,
    pub lan_mobile_banner: D2D_RECT_F,
    pub lan_mobile_banner_open: D2D_RECT_F,
    pub lan_mobile_banner_dismiss: D2D_RECT_F,
    pub lan_btn_refresh_peers: D2D_RECT_F,
    pub lan_offer_banner: D2D_RECT_F,
    pub lan_btn_offer_accept: D2D_RECT_F,
    pub lan_btn_offer_decline: D2D_RECT_F,
    pub lan_btn_offer_trust: D2D_RECT_F,
    pub lan_peers_card: D2D_RECT_F,
    pub lan_peer_rows: [D2D_RECT_F; 8],
    pub lan_send_card: D2D_RECT_F,
    pub lan_tab_strip: D2D_RECT_F,
    pub lan_tab_send: D2D_RECT_F,
    pub lan_tab_receive: D2D_RECT_F,
    pub lan_drop_area: D2D_RECT_F,
    pub lan_dest_path_rect: D2D_RECT_F,
    pub lan_btn_add_files: D2D_RECT_F,
    pub lan_btn_add_folder: D2D_RECT_F,
    pub lan_btn_clear_files: D2D_RECT_F,
    pub lan_btn_send: D2D_RECT_F,
    pub lan_btn_share_code: D2D_RECT_F,
    pub lan_btn_show_code: D2D_RECT_F,
    pub lan_btn_enter_code: D2D_RECT_F,
    pub lan_btn_recv_send_back: D2D_RECT_F,
    pub lan_receive_list: D2D_RECT_F,
    pub lan_btn_pick_dest: D2D_RECT_F,
    pub lan_btn_open_dest: D2D_RECT_F,
    pub lan_btn_mode_toggle: D2D_RECT_F,
    pub lan_progress_bar: D2D_RECT_F,
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            client: theme::EMPTY_RECT,
            toolbar: theme::EMPTY_RECT,
            add_files: theme::EMPTY_RECT,
            add_folder: theme::EMPTY_RECT,
            remove_button: theme::EMPTY_RECT,
            clear_button: theme::EMPTY_RECT,
            list_frame: theme::EMPTY_RECT,
            advanced_toggle: theme::EMPTY_RECT,
            advanced_panel: theme::EMPTY_RECT,
            advanced_verify: theme::EMPTY_RECT,
            advanced_timestamps: theme::EMPTY_RECT,
            advanced_attributes: theme::EMPTY_RECT,
            advanced_acl: theme::EMPTY_RECT,
            advanced_policy: theme::EMPTY_RECT,
            advanced_workers_minus: theme::EMPTY_RECT,
            advanced_workers_plus: theme::EMPTY_RECT,
            destination_label: theme::EMPTY_RECT,
            destination_box: theme::EMPTY_RECT,
            browse_button: theme::EMPTY_RECT,
            copy_button: theme::EMPTY_RECT,
            move_button: theme::EMPTY_RECT,
            status_strip: theme::EMPTY_RECT,
            progress_track: theme::EMPTY_RECT,
            pause_button: theme::EMPTY_RECT,
            resume_button: theme::EMPTY_RECT,
            cancel_button: theme::EMPTY_RECT,
            row_height: 30.0,
            visible_rows: 0,
            advanced_open: false,
            command_row: theme::EMPTY_RECT,
            source_row: theme::EMPTY_RECT,
            source_label: theme::EMPTY_RECT,
            source_field: theme::EMPTY_RECT,
            swap_button: theme::EMPTY_RECT,
            destination_row: theme::EMPTY_RECT,
            destination_field: theme::EMPTY_RECT,
            list_header: theme::EMPTY_RECT,
            list_body: theme::EMPTY_RECT,
            list_header_name: theme::EMPTY_RECT,
            list_header_size: theme::EMPTY_RECT,
            list_header_state: theme::EMPTY_RECT,
            list_header_progress: theme::EMPTY_RECT,
            options_rail: theme::EMPTY_RECT,
            rail_transfer: theme::EMPTY_RECT,
            rail_mode: theme::EMPTY_RECT,
            rail_policy: theme::EMPTY_RECT,
            rail_options: theme::EMPTY_RECT,
            rail_verify: theme::EMPTY_RECT,
            rail_timestamps: theme::EMPTY_RECT,
            rail_attributes: theme::EMPTY_RECT,
            rail_acl: theme::EMPTY_RECT,
            rail_performance: theme::EMPTY_RECT,
            rail_workers: theme::EMPTY_RECT,
            rail_workers_minus: theme::EMPTY_RECT,
            rail_workers_value: theme::EMPTY_RECT,
            rail_workers_plus: theme::EMPTY_RECT,
            action_strip: theme::EMPTY_RECT,
            progress_percent: theme::EMPTY_RECT,
            state_text: theme::EMPTY_RECT,
            detail_text: theme::EMPTY_RECT,
            action_copy: theme::EMPTY_RECT,
            action_move: theme::EMPTY_RECT,
            action_pause: theme::EMPTY_RECT,
            action_resume: theme::EMPTY_RECT,
            action_cancel: theme::EMPTY_RECT,
            empty_state: theme::EMPTY_RECT,
            empty_title: theme::EMPTY_RECT,
            empty_body: theme::EMPTY_RECT,
            empty_add_files: theme::EMPTY_RECT,
            empty_add_folder: theme::EMPTY_RECT,
            list_header_height: theme::K_LIST_HEADER_HEIGHT,
            rail_width: 320.0,
            rail_scroll_offset: 0.0,
            action_cluster_width: 300.0,
            status_height: theme::K_STATUS_STRIP_HEIGHT,
            compact: false,
            tight: false,
            sidebar: theme::EMPTY_RECT,
            sidebar_hamburger: theme::EMPTY_RECT,
            sidebar_nav_home: theme::EMPTY_RECT,
            sidebar_nav_jobs: theme::EMPTY_RECT,
            sidebar_workspace_label: theme::EMPTY_RECT,
            sidebar_nav_transfers: theme::EMPTY_RECT,
            sidebar_nav_transfers_sub: theme::EMPTY_RECT,
            sidebar_nav_history: theme::EMPTY_RECT,
            sidebar_devices_label: theme::EMPTY_RECT,
            sidebar_devices_viewport: theme::EMPTY_RECT,
            sidebar_devices_scrollbar: theme::EMPTY_RECT,
            sidebar_device_pc: theme::EMPTY_RECT,
            sidebar_device_t7: theme::EMPTY_RECT,
            sidebar_drive_card: theme::EMPTY_RECT,
            sidebar_drive_bar: theme::EMPTY_RECT,
            sidebar_settings: theme::EMPTY_RECT,
            sidebar_visible: true,
            app_menu_button: theme::EMPTY_RECT,
            title_bar: theme::EMPTY_RECT,
            search_box: theme::EMPTY_RECT,
            search_panel: theme::EMPTY_RECT,
            search_rows: [theme::EMPTY_RECT; 8],
            sidebar_mounts_label: theme::EMPTY_RECT,
            sidebar_add_mount: theme::EMPTY_RECT,
            sidebar_manage_sites: theme::EMPTY_RECT,
            sidebar_devices_region: theme::EMPTY_RECT,
            sidebar_mount_rows: [theme::EMPTY_RECT; 6],
            browser_crumbs: theme::EMPTY_RECT,
            browser_up: theme::EMPTY_RECT,
            browser_refresh: theme::EMPTY_RECT,
            browser_add_transfer: theme::EMPTY_RECT,
            browser_set_dest: theme::EMPTY_RECT,
            browser_header: theme::EMPTY_RECT,
            browser_rows: [theme::EMPTY_RECT; 24],
            browser_visible_rows: 0,
            browser_status: theme::EMPTY_RECT,
            content_area: theme::EMPTY_RECT,
            content_title: theme::EMPTY_RECT,
            content_subtitle: theme::EMPTY_RECT,
            new_transfer_btn: theme::EMPTY_RECT,
            active_card: theme::EMPTY_RECT,
            active_card_icon: theme::EMPTY_RECT,
            active_card_title: theme::EMPTY_RECT,
            active_card_subtitle: theme::EMPTY_RECT,
            active_card_retry_failed: theme::EMPTY_RECT,
            active_card_pause: theme::EMPTY_RECT,
            active_card_cancel: theme::EMPTY_RECT,
            active_card_graph_toggle: theme::EMPTY_RECT,
            active_card_paths: theme::EMPTY_RECT,
            active_card_percent: theme::EMPTY_RECT,
            active_card_progress_text: theme::EMPTY_RECT,
            active_card_fly_stage: theme::EMPTY_RECT,
            active_card_eta: theme::EMPTY_RECT,
            active_card_progress_bar: theme::EMPTY_RECT,
            active_card_chart: theme::EMPTY_RECT,
            active_card_error_banner: theme::EMPTY_RECT,
            active_card_error_toggle: theme::EMPTY_RECT,
            active_card_stats_col1: theme::EMPTY_RECT,
            active_card_stats_col2: theme::EMPTY_RECT,
            active_card_stats_col3: theme::EMPTY_RECT,
            queue_header: theme::EMPTY_RECT,
            queue_card: theme::EMPTY_RECT,
            queue_row_0: theme::EMPTY_RECT,
            queue_row_1: theme::EMPTY_RECT,
            queue_row_2: theme::EMPTY_RECT,
            queue_cancel_0: theme::EMPTY_RECT,
            queue_cancel_1: theme::EMPTY_RECT,
            queue_cancel_2: theme::EMPTY_RECT,
            queue_scrollbar: theme::EMPTY_RECT,
            footer_status: theme::EMPTY_RECT,
            footer_left: theme::EMPTY_RECT,
            footer_center: theme::EMPTY_RECT,
            footer_right: theme::EMPTY_RECT,
            startup_spinner: theme::EMPTY_RECT,
            startup_title: theme::EMPTY_RECT,
            startup_subtitle: theme::EMPTY_RECT,
            startup_status: theme::EMPTY_RECT,
            caption_minimize: theme::EMPTY_RECT,
            caption_maximize: theme::EMPTY_RECT,
            caption_close: theme::EMPTY_RECT,
            fluent_empty_zone: theme::EMPTY_RECT,
            composer_sheet: theme::EMPTY_RECT,
            composer_close: theme::EMPTY_RECT,
            queue_rows_visible: 0,
            dpi: 96,
            sidebar_device_bars: [theme::EMPTY_RECT; 2],
            sidebar_mount_actions: [theme::EMPTY_RECT; 6],
            browser_col_check: theme::EMPTY_RECT,
            browser_col_name: theme::EMPTY_RECT,
            browser_col_size: theme::EMPTY_RECT,
            browser_col_modified: theme::EMPTY_RECT,
            browser_scrollbar: theme::EMPTY_RECT,
            console_drawer: theme::EMPTY_RECT,
            console_drawer_header: theme::EMPTY_RECT,
            console_drawer_body: theme::EMPTY_RECT,
            console_btn_clear: theme::EMPTY_RECT,
            console_btn_copy: theme::EMPTY_RECT,
            console_btn_native: theme::EMPTY_RECT,
            console_btn_close: theme::EMPTY_RECT,
            browser_dual_pane: false,
            browser_dual_toggle: theme::EMPTY_RECT,
            browser_dest_bar: theme::EMPTY_RECT,
            browser_dest_change: theme::EMPTY_RECT,
            browser_dest_clear: theme::EMPTY_RECT,
            browser_panes: [PaneLayout::default(), PaneLayout::default()],
            footer_mini_bar: theme::EMPTY_RECT,
            footer_mini_pause: theme::EMPTY_RECT,
            footer_speed_pill: theme::EMPTY_RECT,
            fluent_empty_add_files: theme::EMPTY_RECT,
            fluent_empty_add_folder: theme::EMPTY_RECT,
            fluent_empty_add_remote: theme::EMPTY_RECT,
            fluent_empty_share_code: theme::EMPTY_RECT,
            fluent_empty_centerpiece: theme::EMPTY_RECT,
            fluent_empty_paste_clipboard: theme::EMPTY_RECT,
            home_cards: [theme::EMPTY_RECT; 4],
            home_receive_btn: theme::EMPTY_RECT,
            jobs_list: theme::EMPTY_RECT,
            jobs_new_btn: theme::EMPTY_RECT,
            jobs_run_btn: theme::EMPTY_RECT,
            jobs_edit_btn: theme::EMPTY_RECT,
            jobs_delete_btn: theme::EMPTY_RECT,
            jobs_row_height: 44.0,
            browser_dual_copy: theme::EMPTY_RECT,
            browser_dual_move: theme::EMPTY_RECT,
            browser_dual_swap: theme::EMPTY_RECT,
            browser_show_hidden: theme::EMPTY_RECT,
            browser_splitter: theme::EMPTY_RECT,
            sidebar_nav_sites: theme::EMPTY_RECT,
            sidebar_nav_lan: theme::EMPTY_RECT,
            sidebar_nav_lan_sub: theme::EMPTY_RECT,
            lan_drop_zone: theme::EMPTY_RECT,
            lan_drop_add_files: theme::EMPTY_RECT,
            lan_drop_add_folder: theme::EMPTY_RECT,
            lan_drop_send: theme::EMPTY_RECT,
            lan_drop_show_code: theme::EMPTY_RECT,
            lan_drop_list_area: theme::EMPTY_RECT,
            lan_drop_disconnect: theme::EMPTY_RECT,
            sites_list_card: theme::EMPTY_RECT,
            sites_rows: [theme::EMPTY_RECT; 16],
            sites_btn_new: theme::EMPTY_RECT,
            sites_btn_delete: theme::EMPTY_RECT,
            sites_detail_card: theme::EMPTY_RECT,
            sites_tabs: [theme::EMPTY_RECT; 3],
            site_field_name: theme::EMPTY_RECT,
            site_proto_btn: theme::EMPTY_RECT,
            site_field_host: theme::EMPTY_RECT,
            site_field_port: theme::EMPTY_RECT,
            site_field_user: theme::EMPTY_RECT,
            site_field_pass: theme::EMPTY_RECT,
            site_pass_eye: theme::EMPTY_RECT,
            site_field_path: theme::EMPTY_RECT,
            site_smb_card: theme::EMPTY_RECT,
            site_smb_rescan: theme::EMPTY_RECT,
            site_smb_rows: Vec::new(),
            site_chk_passive: theme::EMPTY_RECT,
            site_chk_untrusted: theme::EMPTY_RECT,
            site_chk_anon: theme::EMPTY_RECT,
            site_chk_unc_auth: theme::EMPTY_RECT,
            site_unc_field_user: theme::EMPTY_RECT,
            site_unc_field_pass: theme::EMPTY_RECT,
            site_unc_pass_eye: theme::EMPTY_RECT,
            site_field_timeout: theme::EMPTY_RECT,
            site_chk_keepalive: theme::EMPTY_RECT,
            site_field_keepalive_secs: theme::EMPTY_RECT,
            site_btn_ip_ver: theme::EMPTY_RECT,
            site_btn_min_tls: theme::EMPTY_RECT,
            site_btn_max_tls: theme::EMPTY_RECT,
            site_chk_reuse_tls: theme::EMPTY_RECT,
            site_btn_host_key: theme::EMPTY_RECT,
            site_chk_known_hosts: theme::EMPTY_RECT,
            site_btn_charset: theme::EMPTY_RECT,
            site_chk_cache_dir: theme::EMPTY_RECT,
            site_btn_xfer_mode: theme::EMPTY_RECT,
            site_btn_buffer: theme::EMPTY_RECT,
            site_btn_save: theme::EMPTY_RECT,
            site_btn_test: theme::EMPTY_RECT,
            site_btn_mount: theme::EMPTY_RECT,
            site_recover_btn: theme::EMPTY_RECT,
            site_autocorrect_undo_btn: theme::EMPTY_RECT,
            site_suggest_popup: theme::EMPTY_RECT,
            site_suggest_rows: [theme::EMPTY_RECT; 8],
            quick_theme_btn: theme::EMPTY_RECT,
            mini_mode_btn: theme::EMPTY_RECT,
            mini_restore_btn: theme::EMPTY_RECT,
            title_brand_rect: theme::EMPTY_RECT,
            p2p_hint_card: theme::EMPTY_RECT,
            p2p_hint_close: theme::EMPTY_RECT,
            p2p_hint_expand: theme::EMPTY_RECT,
            p2p_hint_dismiss_chk: theme::EMPTY_RECT,
            p2p_hint_actions: [theme::EMPTY_RECT; 4],
            snackbar_rect: theme::EMPTY_RECT,
            snackbar_action_btn: theme::EMPTY_RECT,
            snackbar_close_btn: theme::EMPTY_RECT,
            empty_recent_chips: [theme::EMPTY_RECT; 3],
            home_stats_rects: [theme::EMPTY_RECT; 3],
            home_recent_rows: [theme::EMPTY_RECT; 4],
            home_recent_rerun: [theme::EMPTY_RECT; 4],
            home_recent_open: [theme::EMPTY_RECT; 4],
            home_customize_theme_btn: theme::EMPTY_RECT,
            queue_promote_btns: [theme::EMPTY_RECT; 3],
            history_filter_chips: [theme::EMPTY_RECT; 5],
            runway_bar_rect: theme::EMPTY_RECT,
            runway_change_btn: theme::EMPTY_RECT,
            browser_inspector_btn: theme::EMPTY_RECT,
            browser_inspector_panel: theme::EMPTY_RECT,
            browser_inspector_hash_btn: theme::EMPTY_RECT,
            browser_inspector_copy_btn: theme::EMPTY_RECT,
            theme_popover_rect: theme::EMPTY_RECT,
            recovery_banner_rect: theme::EMPTY_RECT,
            recovery_btn_safe: theme::EMPTY_RECT,
            recovery_btn_diag: theme::EMPTY_RECT,
            recovery_btn_dismiss: theme::EMPTY_RECT,
            lan_status_banner: theme::EMPTY_RECT,
            lan_btn_fix_firewall: theme::EMPTY_RECT,
    lan_btn_refresh_network: theme::EMPTY_RECT,
            lan_btn_hotspot: theme::EMPTY_RECT,
            lan_btn_direct: theme::EMPTY_RECT,
            lan_btn_mobile_share: theme::EMPTY_RECT,
            lan_btn_quick_save: theme::EMPTY_RECT,
            lan_btn_google_account: theme::EMPTY_RECT,
            lan_btn_quick_share_qr: theme::EMPTY_RECT,
            lan_mobile_banner: theme::EMPTY_RECT,
            lan_mobile_banner_open: theme::EMPTY_RECT,
            lan_mobile_banner_dismiss: theme::EMPTY_RECT,
            lan_btn_refresh_peers: theme::EMPTY_RECT,
            lan_offer_banner: theme::EMPTY_RECT,
            lan_btn_offer_accept: theme::EMPTY_RECT,
            lan_btn_offer_decline: theme::EMPTY_RECT,
            lan_btn_offer_trust: theme::EMPTY_RECT,
            lan_peers_card: theme::EMPTY_RECT,
            lan_peer_rows: [theme::EMPTY_RECT; 8],
            lan_send_card: theme::EMPTY_RECT,
            lan_tab_strip: theme::EMPTY_RECT,
            lan_tab_send: theme::EMPTY_RECT,
            lan_tab_receive: theme::EMPTY_RECT,
            lan_drop_area: theme::EMPTY_RECT,
            lan_dest_path_rect: theme::EMPTY_RECT,
            lan_btn_add_files: theme::EMPTY_RECT,
            lan_btn_add_folder: theme::EMPTY_RECT,
            lan_btn_clear_files: theme::EMPTY_RECT,
            lan_btn_send: theme::EMPTY_RECT,
            lan_btn_share_code: theme::EMPTY_RECT,
            lan_btn_show_code: theme::EMPTY_RECT,
            lan_btn_enter_code: theme::EMPTY_RECT,
            lan_btn_recv_send_back: theme::EMPTY_RECT,
            lan_receive_list: theme::EMPTY_RECT,
            lan_btn_pick_dest: theme::EMPTY_RECT,
            lan_btn_open_dest: theme::EMPTY_RECT,
            lan_btn_mode_toggle: theme::EMPTY_RECT,
            lan_progress_bar: theme::EMPTY_RECT,
        }
    }
}

impl Layout {
    /// Expands indented sidebar sub-items (`└ New Transfer` under Transfers when Composer is open,
    /// and `└ <Peer>` under LAN Transfer when a P2P target PC is connected) and computes the
    /// connected P2P drop-zone sub-page rectangles.
    pub fn apply_sidebar_sub_items(&mut self, show_transfers_sub: bool, show_lan_sub: bool) {
        self.sidebar_nav_transfers_sub = theme::EMPTY_RECT;
        self.sidebar_nav_lan_sub = theme::EMPTY_RECT;

        let shift_y = |r: &mut D2D_RECT_F, dy: f32| {
            if !theme::is_empty(*r) {
                r.top += dy;
                r.bottom += dy;
            }
        };

        if self.sidebar_visible && !theme::is_empty(self.sidebar_nav_transfers) {
            let sub_h = 26.0f32;
            let gap = 3.0f32;
            let step = sub_h + gap;
            let mut total_devices_shift = 0.0f32;

            if show_transfers_sub {
                self.sidebar_nav_transfers_sub = theme::rect(
                    self.sidebar_nav_transfers.left + 16.0,
                    self.sidebar_nav_transfers.bottom + gap,
                    self.sidebar_nav_transfers.right,
                    self.sidebar_nav_transfers.bottom + step,
                );
                shift_y(&mut self.sidebar_nav_history, step);
                shift_y(&mut self.sidebar_nav_sites, step);
                shift_y(&mut self.sidebar_nav_lan, step);
                shift_y(&mut self.sidebar_nav_jobs, step);
                total_devices_shift += step;
            }

            if show_lan_sub && !theme::is_empty(self.sidebar_nav_lan) {
                self.sidebar_nav_lan_sub = theme::rect(
                    self.sidebar_nav_lan.left + 16.0,
                    self.sidebar_nav_lan.bottom + gap,
                    self.sidebar_nav_lan.right,
                    self.sidebar_nav_lan.bottom + step,
                );
                // The Jobs row follows the LAN group so the indented "└ peer" label never
                // overlaps it (the shipped 1.0.29 build drew both at the same Y).
                shift_y(&mut self.sidebar_nav_jobs, step);
                total_devices_shift += step;
            }

            if total_devices_shift > 0.0 {
                shift_y(&mut self.sidebar_devices_label, total_devices_shift);
                shift_y(&mut self.sidebar_devices_viewport, total_devices_shift);
                shift_y(&mut self.sidebar_devices_scrollbar, total_devices_shift);
                shift_y(&mut self.sidebar_device_pc, total_devices_shift);
                shift_y(&mut self.sidebar_device_t7, total_devices_shift);
                for bar in &mut self.sidebar_device_bars {
                    shift_y(bar, total_devices_shift);
                }
                shift_y(&mut self.sidebar_mounts_label, total_devices_shift);
                shift_y(&mut self.sidebar_add_mount, total_devices_shift);
                shift_y(&mut self.sidebar_manage_sites, total_devices_shift);
                shift_y(&mut self.sidebar_devices_region, total_devices_shift);
                for r in &mut self.sidebar_mount_rows {
                    shift_y(r, total_devices_shift);
                }
                for r in &mut self.sidebar_mount_actions {
                    shift_y(r, total_devices_shift);
                }
                let max_bottom = (self.sidebar_settings.top - 8.0).max(0.0);
                if self.sidebar_devices_viewport.bottom > max_bottom {
                    self.sidebar_devices_viewport.bottom =
                        max_bottom.max(self.sidebar_devices_viewport.top);
                }
                if self.sidebar_devices_scrollbar.bottom > max_bottom {
                    self.sidebar_devices_scrollbar.bottom =
                        max_bottom.max(self.sidebar_devices_scrollbar.top);
                }
                if self.sidebar_devices_region.bottom > max_bottom {
                    self.sidebar_devices_region.bottom =
                        max_bottom.max(self.sidebar_devices_region.top);
                }
            }
        }

        // Dedicated P2P connected drop-file sub-page layout.
        if !theme::is_empty(self.lan_status_banner) {
            let content_l = self.lan_status_banner.left;
            let content_r = self.lan_status_banner.right;
            let header_top = self.lan_status_banner.top;
            self.lan_drop_disconnect = theme::rect(
                (content_r - 132.0).max(content_l + 140.0),
                header_top + 9.0,
                content_r - 12.0,
                header_top + 39.0,
            );
            let show_w = 128.0f32;
            self.lan_drop_show_code = theme::rect(
                (self.lan_drop_disconnect.left - 8.0 - show_w).max(content_l + 120.0),
                header_top + 9.0,
                (self.lan_drop_disconnect.left - 8.0).max(content_l + 120.0),
                header_top + 39.0,
            );
            let zone_top = self.lan_status_banner.bottom + 14.0;
            let floor_y = (self.client.bottom - 52.0).max(zone_top + 220.0);
            let zone_bottom = floor_y;
            self.lan_drop_zone = theme::rect(content_l, zone_top, content_r, zone_bottom);
            let cx = (content_l + content_r) * 0.5;
            let avail_w = (content_r - content_l - 32.0).max(240.0);
            let gap = 10.0f32;
            let btn_w = 148.0f32.min(((avail_w - gap * 2.0) / 3.0).max(96.0));
            let btn_h = 36.0f32;
            let btn_top = (zone_bottom - 54.0).max(zone_top + 120.0);
            let total_w = btn_w * 3.0 + gap * 2.0;
            let start_x = cx - total_w * 0.5;
            self.lan_drop_add_files =
                theme::rect(start_x, btn_top, start_x + btn_w, btn_top + btn_h);
            self.lan_drop_add_folder = theme::rect(
                start_x + btn_w + gap,
                btn_top,
                start_x + btn_w * 2.0 + gap,
                btn_top + btn_h,
            );
            self.lan_drop_send = theme::rect(
                start_x + (btn_w + gap) * 2.0,
                btn_top,
                start_x + total_w,
                btn_top + btn_h,
            );
            self.lan_drop_list_area = theme::rect(
                content_l + 16.0,
                zone_top + 14.0,
                content_r - 16.0,
                (btn_top - 14.0).max(zone_top + 60.0),
            );
        } else {
            self.lan_drop_zone = theme::EMPTY_RECT;
            self.lan_drop_add_files = theme::EMPTY_RECT;
            self.lan_drop_add_folder = theme::EMPTY_RECT;
            self.lan_drop_send = theme::EMPTY_RECT;
            self.lan_drop_show_code = theme::EMPTY_RECT;
            self.lan_drop_list_area = theme::EMPTY_RECT;
            self.lan_drop_disconnect = theme::EMPTY_RECT;
        }
    }
}

/// One shared inset for list content so drawing and hit-testing agree exactly.
pub const K_LIST_CONTENT_INSET: f32 = 1.0;

/// Width of the title bar's `⋯` application-menu button (design: a 40-DIP square).
pub const K_FLUENT_OVERFLOW_WIDTH: f32 = 40.0;

/// Computes exact clickable pill rectangles inside `crumbs` for each `(label, nav_path)` segment.
///
/// Segments clipped into the overflow `…` region yield [`theme::EMPTY_RECT`] so renderer and
/// hit-testing always agree pixel-for-pixel.
pub fn compute_crumb_rects(crumbs: D2D_RECT_F, segments: &[(String, String)]) -> Vec<D2D_RECT_F> {
    let n = segments.len();
    if n == 0 || rect_is_empty(&crumbs) {
        return Vec::new();
    }
    let left_edge = crumbs.left + 6.0;
    let right_edge = (crumbs.right - 6.0).max(left_edge + 20.0);
    let top = crumbs.top + 3.0;
    let bottom = (crumbs.bottom - 3.0).max(top + 14.0);
    let avail = right_edge - left_edge;
    let chevron_gap = 14.0f32;
    let widths: Vec<f32> = segments
        .iter()
        .map(|(label, _)| {
            let tw: f32 = label
                .chars()
                .map(|c| if (c as u32) > 0x7F { 12.5 } else { 7.2 })
                .sum();
            (tw.clamp(18.0, 176.0) + 14.0).min(avail)
        })
        .collect();
    let total_w: f32 = widths.iter().sum::<f32>() + chevron_gap * ((n - 1) as f32);
    let mut rects = vec![theme::EMPTY_RECT; n];
    if total_w <= avail || n <= 2 {
        let mut x = left_edge;
        for i in 0..n {
            if x >= right_edge - 12.0 {
                break;
            }
            let r = (x + widths[i]).min(right_edge);
            rects[i] = theme::rect(x, top, r, bottom);
            x = r + chevron_gap;
        }
        return rects;
    }

    // Keep root segment (0), show `…`, then as many trailing segments as fit.
    let r0 = (left_edge + widths[0]).min(right_edge - 48.0).max(left_edge + 24.0);
    rects[0] = theme::rect(left_edge, top, r0, bottom);
    let after_ellipsis_x = r0 + chevron_gap + 16.0 + chevron_gap;
    let rem_avail = (right_edge - after_ellipsis_x).max(24.0);
    let mut tail_start = n - 1;
    let mut acc = widths[n - 1];
    while tail_start > 1 {
        let prev = tail_start - 1;
        let next_acc = acc + chevron_gap + widths[prev];
        if next_acc <= rem_avail {
            acc = next_acc;
            tail_start = prev;
        } else {
            break;
        }
    }
    let mut x = after_ellipsis_x;
    for i in tail_start..n {
        if x >= right_edge - 12.0 {
            break;
        }
        let r = (x + widths[i]).min(right_edge);
        rects[i] = theme::rect(x, top, r, bottom);
        x = r + chevron_gap;
    }
    rects
}

/// True for an empty/zero-size DIP rectangle.
pub fn rect_is_empty(rect: &D2D_RECT_F) -> bool {
    rect.right <= rect.left || rect.bottom <= rect.top
}

/// Rows live in `list_body` once the new layout provides it; the legacy frame is the fallback.
pub fn list_body_of(layout: &Layout) -> &D2D_RECT_F {
    if rect_is_empty(&layout.list_body) {
        &layout.list_frame
    } else {
        &layout.list_body
    }
}

/// Rectangle of a visible (viewport-relative) list row.
pub fn list_row_rect(layout: &Layout, visible_index: i32) -> D2D_RECT_F {
    let body = list_body_of(layout);
    let top = body.top + K_LIST_CONTENT_INSET + visible_index as f32 * layout.row_height;
    theme::rect(
        body.left + K_LIST_CONTENT_INSET,
        top,
        body.right - K_LIST_CONTENT_INSET,
        top + layout.row_height,
    )
}

/// Maps a client DIP y coordinate to an absolute row index, or `-1` outside the list content.
pub fn list_row_from_y(layout: &Layout, dip_y: f32, scroll_offset: i32) -> i32 {
    let body = list_body_of(layout);
    let top = body.top + K_LIST_CONTENT_INSET;
    if dip_y < top || dip_y >= body.bottom - K_LIST_CONTENT_INSET {
        return -1;
    }
    scroll_offset + ((dip_y - top) / layout.row_height) as i32
}

// ---------------------------------------------------------------------------------------------
// Layout breakpoints and work-area clamping (contract 4.4/4.5)
// ---------------------------------------------------------------------------------------------

/// Default design client width in DIPs (contract 4.2).
pub const DEFAULT_CLIENT_WIDTH: f32 = 1120.0;
/// Default design client height in DIPs (contract 4.2).
pub const DEFAULT_CLIENT_HEIGHT: f32 = 760.0;
/// Minimum regular client width in DIPs (contract 4.2/4.5).
pub const MIN_CLIENT_WIDTH: f32 = 880.0;
/// Minimum regular client height in DIPs (contract 4.2/4.5).
pub const MIN_CLIENT_HEIGHT: f32 = 620.0;
/// Tight client width in DIPs (contract 4.5).
pub const TIGHT_CLIENT_WIDTH: f32 = 640.0;
/// Tight client height in DIPs (contract 4.5).
pub const TIGHT_CLIENT_HEIGHT: f32 = 400.0;
/// Safety margin subtracted from the work area when deriving the work-area-aware minimum.
pub const WORK_AREA_MINIMUM_MARGIN: f32 = 80.0;
/// Options rail width at the 880-wide and 1040-wide layouts (contract 4.2).
pub const REGULAR_RAIL_WIDTH: f32 = 288.0;
/// Options rail width once the client is at least 1040 DIP wide (contract 4.2).
pub const WIDE_RAIL_WIDTH: f32 = 320.0;
/// Client width at which the rail grows from 288 to 320 DIP (contract 4.2).
pub const WIDE_RAIL_BREAKPOINT: f32 = 1040.0;
/// Options rail width below the 880 minimum (contract 4.5).
pub const COMPACT_RAIL_WIDTH: f32 = 236.0;
/// Compact command-row height (contract 4.5).
pub const COMPACT_COMMAND_HEIGHT: f32 = 40.0;
/// Compact source-row height (contract 4.5).
pub const COMPACT_SOURCE_HEIGHT: f32 = 44.0;
/// Regular source-row height (contract 4.2).
pub const REGULAR_SOURCE_HEIGHT: f32 = 56.0;
/// Compact destination-row height (contract 4.5).
pub const COMPACT_DESTINATION_HEIGHT: f32 = 36.0;
/// Regular destination-row height (contract 4.2).
pub const REGULAR_DESTINATION_HEIGHT: f32 = 40.0;
/// Compact file-list header height (contract 4.5).
pub const COMPACT_LIST_HEADER_HEIGHT: f32 = 32.0;
/// Compact status/action strip height (contract 4.5).
pub const COMPACT_STATUS_HEIGHT: f32 = 88.0;
/// Compact list column widths and gap (contract 4.5: Size 64, State 72, Progress 72, gaps 4).
pub const COMPACT_COLUMN_SIZE_WIDTH: f32 = 64.0;
/// Compact State column width.
pub const COMPACT_COLUMN_STATE_WIDTH: f32 = 72.0;
/// Compact Progress column width.
pub const COMPACT_COLUMN_PROGRESS_WIDTH: f32 = 72.0;
/// Compact column gap.
pub const COMPACT_COLUMN_GAP: f32 = 4.0;
/// Width of the list section at which the wide column set applies (contract 3.8).
pub const WIDE_COLUMN_BREAKPOINT: f32 = 640.0;

/// True when the client is below the 880x620 design minimum (compact layout, contract 4.5).
pub fn is_compact(width_dip: f32, height_dip: f32) -> bool {
    width_dip < MIN_CLIENT_WIDTH || height_dip < MIN_CLIENT_HEIGHT
}

/// True when the client is below 640x400 (tight layout, contract 4.5).
pub fn is_tight(width_dip: f32, height_dip: f32) -> bool {
    width_dip < TIGHT_CLIENT_WIDTH || height_dip < TIGHT_CLIENT_HEIGHT
}

/// Work-area-aware minimum client size in DIPs (contract 4.5):
/// 880x620 when it fits, otherwise `min(work, max(640, work - 80))` per axis.
pub fn minimum_client_size(work_width_dip: f32, work_height_dip: f32) -> (f32, f32) {
    let minimum_for = |work: f32, regular: f32, tight: f32| {
        if work >= regular {
            regular
        } else {
            work.min((work - WORK_AREA_MINIMUM_MARGIN).max(tight))
        }
    };
    (
        minimum_for(work_width_dip, MIN_CLIENT_WIDTH, TIGHT_CLIENT_WIDTH).max(1.0),
        minimum_for(work_height_dip, MIN_CLIENT_HEIGHT, TIGHT_CLIENT_HEIGHT).max(1.0),
    )
}

/// Initial client size in DIPs: the 1120x760 design target clamped to the work area
/// (contract 4.4). Never returns a size larger than the work area.
pub fn initial_client_size(work_width_dip: f32, work_height_dip: f32) -> (f32, f32) {
    clamp_client_size(
        DEFAULT_CLIENT_WIDTH,
        DEFAULT_CLIENT_HEIGHT,
        work_width_dip,
        work_height_dip,
    )
}

/// Clamps a requested client size in DIPs into the work area (contract 4.4/4.5).
pub fn clamp_client_size(
    width_dip: f32,
    height_dip: f32,
    work_width_dip: f32,
    work_height_dip: f32,
) -> (f32, f32) {
    (
        width_dip.min(work_width_dip).max(1.0),
        height_dip.min(work_height_dip).max(1.0),
    )
}

// ---------------------------------------------------------------------------------------------
// Layout computation (port of `MainWindow::ComputeLayout`, contract 4.2/4.5)
// ---------------------------------------------------------------------------------------------

impl Layout {
    /// Computes every documented rectangle for a `width_dip` x `height_dip` client at `dpi`.
    ///
    /// Port of `MainWindow::ComputeLayout` in `src/ui/MainWindow.cpp`. All geometry is in DIPs;
    /// `dpi` is stored on the layout (contract 4.4 requires `renderer.dpi() == layout.dpi`) and
    /// never changes a DIP value. The exact contract values at 880x620 and 1120x760 (section 4.2)
    /// and the compact/tight values (section 4.5) are asserted by the unit tests below.
    pub fn compute(width_dip: f32, height_dip: f32, dpi: u32) -> Self {
        Self::compute_with_sidebar(width_dip, height_dip, dpi, true)
    }

    /// Same geometry as [`Layout::compute`], with the sidebar's collapsed state as an input.
    ///
    /// With `sidebar_visible == false` every `sidebar_*` rectangle is empty and the content column
    /// starts at the window's padding edge. Drawing, hit-testing and the accessibility tree all key
    /// off `theme::is_empty`, so the collapsed state needs no second code path anywhere else.
    pub fn compute_with_sidebar(
        width_dip: f32,
        height_dip: f32,
        dpi: u32,
        sidebar_visible: bool,
    ) -> Self {
        Self::compute_with_options(width_dip, height_dip, dpi, sidebar_visible, false)
    }

    pub fn compute_with_options(
        width_dip: f32,
        height_dip: f32,
        dpi: u32,
        sidebar_visible: bool,
        console_open: bool,
    ) -> Self {
        Self::compute_with_full_options(
            width_dip,
            height_dip,
            dpi,
            sidebar_visible,
            console_open,
            false,
            [false, false],
        )
    }

    pub fn compute_with_full_options(
        width_dip: f32,
        height_dip: f32,
        dpi: u32,
        sidebar_visible: bool,
        console_open: bool,
        dual_pane: bool,
        filter_open: [bool; 2],
    ) -> Self {
        Self::compute_with_split_ratio(
            width_dip,
            height_dip,
            dpi,
            sidebar_visible,
            console_open,
            dual_pane,
            filter_open,
            0.5,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn compute_with_split_ratio(
        width_dip: f32,
        height_dip: f32,
        dpi: u32,
        sidebar_visible: bool,
        console_open: bool,
        dual_pane: bool,
        filter_open: [bool; 2],
        split_ratio: f32,
    ) -> Self {
        Self::compute_with_animations(
            width_dip,
            height_dip,
            dpi,
            sidebar_visible,
            console_open,
            dual_pane,
            filter_open,
            split_ratio,
            if sidebar_visible { 1.0 } else { 0.0 },
            if console_open { 1.0 } else { 0.0 },
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn compute_with_animations(
        width_dip: f32,
        height_dip: f32,
        dpi: u32,
        sidebar_visible: bool,
        console_open: bool,
        dual_pane: bool,
        filter_open: [bool; 2],
        split_ratio: f32,
        sidebar_anim: f32,
        console_anim: f32,
    ) -> Self {
        Self::compute_with_graph_expanded(
            width_dip,
            height_dip,
            dpi,
            sidebar_visible,
            console_open,
            dual_pane,
            filter_open,
            split_ratio,
            sidebar_anim,
            console_anim,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn compute_with_graph_expanded(
        width_dip: f32,
        height_dip: f32,
        dpi: u32,
        sidebar_visible: bool,
        console_open: bool,
        dual_pane: bool,
        filter_open: [bool; 2],
        split_ratio: f32,
        sidebar_anim: f32,
        console_anim: f32,
        active_graph_expanded: bool,
    ) -> Self {
        let dpi = if dpi == 0 { 96 } else { dpi };
        let width = width_dip.max(1.0);
        let height = height_dip.max(1.0);

        // Contract 4.5: compact below the 880x620 design minimum, tight below 640x400.
        let compact = is_compact(width, height);
        let mut layout = Self {
            dpi,
            client: theme::rect(0.0, 0.0, width, height),
            compact,
            tight: is_tight(width, height),
            row_height: theme::K_ROW_HEIGHT,
            sidebar_visible,
            browser_dual_pane: dual_pane,
            ..Self::default()
        };

        let margin = if compact {
            theme::SPACE_3
        } else {
            theme::SPACE_5
        }; // 12 / 24
        let command_top = if compact {
            theme::SPACE_2
        } else {
            theme::SPACE_4
        }; // 8 / 16
        let command_height = if compact {
            COMPACT_COMMAND_HEIGHT
        } else {
            theme::K_COMMAND_ROW_HEIGHT
        }; // 40 / 44
        let content_width = (width - 2.0 * margin).max(1.0);
        layout.command_row = theme::rect(
            margin,
            command_top,
            margin + content_width,
            command_top + command_height,
        );

        let button_top = command_top + (command_height - theme::K_BUTTON_HEIGHT) * 0.5;
        let button_bottom = button_top + theme::K_BUTTON_HEIGHT;
        if compact {
            layout.add_files = theme::rect(margin, button_top, margin + 112.0, button_bottom);
            layout.add_folder =
                theme::rect(margin + 120.0, button_top, margin + 232.0, button_bottom);
            layout.remove_button =
                theme::rect(margin + 240.0, button_top, margin + 320.0, button_bottom);
            layout.clear_button =
                theme::rect(margin + 328.0, button_top, margin + 392.0, button_bottom);
        } else {
            layout.add_files = theme::rect(margin, button_top, margin + 128.0, button_bottom);
            layout.add_folder =
                theme::rect(margin + 136.0, button_top, margin + 264.0, button_bottom);
            layout.remove_button =
                theme::rect(margin + 272.0, button_top, margin + 368.0, button_bottom);
            layout.clear_button =
                theme::rect(margin + 376.0, button_top, margin + 456.0, button_bottom);
        }

        // Source row: 96-DIP label column plus a 12-DIP gap.
        let source_top = command_top + command_height + theme::SPACE_2;
        let source_height = if compact {
            COMPACT_SOURCE_HEIGHT
        } else {
            REGULAR_SOURCE_HEIGHT
        };
        layout.source_row = theme::rect(
            margin,
            source_top,
            margin + content_width,
            source_top + source_height,
        );
        layout.source_label = theme::rect(
            margin,
            source_top,
            margin + 96.0,
            source_top + source_height,
        );
        layout.swap_button = theme::rect(
            margin + content_width - 96.0,
            source_top,
            margin + content_width,
            source_top + source_height,
        );
        layout.source_field = theme::rect(
            margin + 108.0,
            source_top,
            layout.swap_button.left - theme::SPACE_2,
            source_top + source_height,
        );

        // Destination row: label, native EDIT frame, Browse.
        let destination_top = source_top + source_height + theme::SPACE_1;
        let destination_height = if compact {
            COMPACT_DESTINATION_HEIGHT
        } else {
            REGULAR_DESTINATION_HEIGHT
        };
        layout.destination_row = theme::rect(
            margin,
            destination_top,
            margin + content_width,
            destination_top + destination_height,
        );
        layout.destination_label = theme::rect(
            margin,
            destination_top,
            margin + 96.0,
            destination_top + destination_height,
        );
        layout.browse_button = theme::rect(
            margin + content_width - 96.0,
            destination_top,
            margin + content_width,
            destination_top + destination_height,
        );
        layout.destination_field = theme::rect(
            margin + 108.0,
            destination_top,
            layout.browse_button.left - theme::SPACE_2,
            destination_top + destination_height,
        );

        // Body split: left file list, right options rail (contract 4.2).
        let body_top = destination_top + destination_height + theme::SPACE_2;
        let status_height = if compact {
            COMPACT_STATUS_HEIGHT
        } else {
            theme::K_STATUS_STRIP_HEIGHT
        };
        let bottom_margin = if compact {
            theme::SPACE_2
        } else {
            theme::SPACE_4
        };
        let strip_top = height - status_height - bottom_margin;
        let rail_width = if compact {
            COMPACT_RAIL_WIDTH
        } else if width < WIDE_RAIL_BREAKPOINT {
            REGULAR_RAIL_WIDTH
        } else {
            WIDE_RAIL_WIDTH
        };
        let rail_x = margin + content_width - rail_width;
        let rail_gap = if compact {
            theme::SPACE_3
        } else {
            theme::SPACE_5
        };
        let left_width = (content_width - rail_width - rail_gap).max(1.0);
        let body_height = (strip_top - theme::SPACE_2 - body_top).max(1.0);

        layout.list_frame = theme::rect(
            margin,
            body_top,
            margin + left_width,
            body_top + body_height,
        );
        let header_height = if compact {
            COMPACT_LIST_HEADER_HEIGHT
        } else {
            theme::K_LIST_HEADER_HEIGHT
        };
        layout.list_header_height = header_height;
        layout.list_header = theme::rect(
            margin,
            body_top,
            margin + left_width,
            body_top + header_height,
        );
        layout.list_body = theme::rect(
            margin,
            body_top + header_height,
            margin + left_width,
            body_top + body_height,
        );

        layout.options_rail = theme::rect(
            rail_x,
            body_top,
            rail_x + rail_width,
            body_top + body_height,
        );
        layout.rail_width = rail_width;

        // Column rects: exact 4.2 geometry at regular sizes, the 4.5 tight column set at compact.
        let header_top = body_top;
        let column_right = margin + left_width - theme::K_CONTENT_INSET;
        let (size_width, state_width, progress_width, column_gap) = if compact {
            (
                COMPACT_COLUMN_SIZE_WIDTH,
                COMPACT_COLUMN_STATE_WIDTH,
                COMPACT_COLUMN_PROGRESS_WIDTH,
                COMPACT_COLUMN_GAP,
            )
        } else if left_width >= WIDE_COLUMN_BREAKPOINT {
            (
                theme::K_COLUMN_WIDTH_SIZE_WIDE,
                theme::K_COLUMN_WIDTH_STATE_WIDE,
                theme::K_COLUMN_WIDTH_PROGRESS_WIDE,
                theme::K_COLUMN_GAP_WIDE,
            )
        } else {
            (
                theme::K_COLUMN_WIDTH_SIZE_COMPACT,
                theme::K_COLUMN_WIDTH_STATE_COMPACT,
                theme::K_COLUMN_WIDTH_PROGRESS_COMPACT,
                theme::K_COLUMN_GAP_COMPACT,
            )
        };
        let mut cursor = column_right;
        layout.list_header_progress = theme::rect(
            cursor - progress_width,
            header_top,
            cursor,
            header_top + header_height,
        );
        cursor -= progress_width + column_gap;
        layout.list_header_state = theme::rect(
            cursor - state_width,
            header_top,
            cursor,
            header_top + header_height,
        );
        cursor -= state_width + column_gap;
        layout.list_header_size = theme::rect(
            cursor - size_width,
            header_top,
            cursor,
            header_top + header_height,
        );
        cursor -= size_width + column_gap;
        layout.list_header_name = theme::rect(
            margin + theme::K_CONTENT_INSET,
            header_top,
            cursor,
            header_top + header_height,
        );

        // Options rail cards (contract 3.9/4.2): Transfer 128, Copy options 104, Performance 68.
        let card_x = rail_x;
        let card_width = rail_width;
        layout.rail_transfer = theme::rect(card_x, body_top, card_x + card_width, body_top + 128.0);
        layout.rail_mode = theme::rect(
            card_x + theme::K_CARD_PADDING,
            body_top + 28.0,
            card_x + theme::K_CARD_PADDING + 200.0,
            body_top + 60.0,
        );
        layout.rail_policy = theme::rect(
            card_x + theme::K_CARD_PADDING,
            body_top + 88.0,
            card_x + card_width - theme::K_CARD_PADDING,
            body_top + 120.0,
        );
        layout.rail_options = theme::rect(
            card_x,
            body_top + 136.0,
            card_x + card_width,
            body_top + 240.0,
        );
        let column_width = (card_width - 16.0 - 8.0) * 0.5;
        layout.rail_verify = theme::rect(
            card_x + 8.0,
            body_top + 164.0,
            card_x + 8.0 + column_width,
            body_top + 196.0,
        );
        layout.rail_timestamps = theme::rect(
            card_x + 16.0 + column_width,
            body_top + 164.0,
            card_x + 16.0 + 2.0 * column_width,
            body_top + 196.0,
        );
        layout.rail_attributes = theme::rect(
            card_x + 8.0,
            body_top + 200.0,
            card_x + 8.0 + column_width,
            body_top + 232.0,
        );
        layout.rail_acl = theme::rect(
            card_x + 16.0 + column_width,
            body_top + 200.0,
            card_x + 16.0 + 2.0 * column_width,
            body_top + 232.0,
        );
        layout.rail_performance = theme::rect(
            card_x,
            body_top + 248.0,
            card_x + card_width,
            body_top + 316.0,
        );
        layout.rail_workers = theme::rect(
            card_x + theme::K_CARD_PADDING,
            body_top + 276.0,
            card_x + theme::K_CARD_PADDING + theme::K_STEPPER_WIDTH,
            body_top + 308.0,
        );
        layout.rail_workers_minus = theme::rect(
            layout.rail_workers.left,
            layout.rail_workers.top,
            layout.rail_workers.left + theme::K_STEPPER_BUTTON_WIDTH,
            body_top + 308.0,
        );
        layout.rail_workers_value = theme::rect(
            layout.rail_workers_minus.right,
            layout.rail_workers.top,
            layout.rail_workers_minus.right + theme::K_STEPPER_VALUE_WIDTH,
            body_top + 308.0,
        );
        layout.rail_workers_plus = theme::rect(
            layout.rail_workers_value.right,
            layout.rail_workers.top,
            layout.rail_workers_value.right + theme::K_STEPPER_BUTTON_WIDTH,
            body_top + 308.0,
        );

        // Action/status strip (contract 3.10/4.2/4.5): pinned at the bottom at every size.
        layout.action_strip = theme::rect(0.0, strip_top, width, strip_top + status_height);
        layout.status_height = status_height;
        layout.action_cluster_width = 300.0;
        if compact {
            layout.progress_track =
                theme::rect(margin, strip_top + 14.0, width - 312.0, strip_top + 20.0);
            layout.progress_percent = theme::rect(
                width - 300.0,
                strip_top + 8.0,
                width - 256.0,
                strip_top + 24.0,
            );
            layout.state_text =
                theme::rect(margin, strip_top + 24.0, width - 256.0, strip_top + 44.0);
            layout.detail_text =
                theme::rect(margin, strip_top + 46.0, width - 256.0, strip_top + 62.0);
            layout.action_copy = theme::rect(
                width - 220.0,
                strip_top + 28.0,
                width - 116.0,
                strip_top + 60.0,
            );
            layout.action_move = theme::rect(
                width - 108.0,
                strip_top + 28.0,
                width - 12.0,
                strip_top + 60.0,
            );
            layout.action_pause = theme::rect(
                width - 196.0,
                strip_top + 28.0,
                width - 100.0,
                strip_top + 60.0,
            );
            layout.action_cancel = theme::rect(
                width - 92.0,
                strip_top + 28.0,
                width - 12.0,
                strip_top + 60.0,
            );
        } else {
            layout.progress_track =
                theme::rect(margin, strip_top + 20.0, width - 404.0, strip_top + 28.0);
            layout.progress_percent = theme::rect(
                width - 392.0,
                strip_top + 14.0,
                width - 348.0,
                strip_top + 30.0,
            );
            layout.state_text =
                theme::rect(margin, strip_top + 36.0, width - 348.0, strip_top + 60.0);
            layout.detail_text =
                theme::rect(margin, strip_top + 62.0, width - 348.0, strip_top + 80.0);
            layout.action_copy = theme::rect(
                width - 276.0,
                strip_top + 34.0,
                width - 144.0,
                strip_top + 70.0,
            );
            layout.action_move = theme::rect(
                width - 136.0,
                strip_top + 34.0,
                width - 24.0,
                strip_top + 70.0,
            );
            layout.action_pause = theme::rect(
                width - 240.0,
                strip_top + 34.0,
                width - 128.0,
                strip_top + 70.0,
            );
            layout.action_cancel = theme::rect(
                width - 120.0,
                strip_top + 34.0,
                width - 24.0,
                strip_top + 70.0,
            );
        }
        layout.action_resume = layout.action_pause;

        // Empty state (contract 3.8/4.2): centered in the list body, max 360 DIP wide.
        let list_body_top = body_top + header_height;
        let list_body_height = body_height - header_height;
        let center_x = margin + left_width * 0.5;
        let half_width = theme::K_EMPTY_STATE_MAX_WIDTH * 0.5;
        let title_y = list_body_top
            + theme::SPACE_5
                .max((list_body_height - theme::K_EMPTY_STATE_MIN_HEIGHT_FOR_BODY) * 0.5);
        layout.empty_state = layout.list_body;
        layout.empty_title = theme::rect(
            center_x - half_width,
            title_y,
            center_x + half_width,
            title_y + theme::K_EMPTY_STATE_TITLE_HEIGHT,
        );
        layout.empty_body = theme::rect(
            center_x - half_width,
            title_y + theme::SPACE_6,
            center_x + half_width,
            title_y + theme::SPACE_6 + theme::K_EMPTY_STATE_BODY_HEIGHT,
        );
        let empty_button_top = layout.empty_body.bottom + theme::SPACE_2;
        layout.empty_add_files = theme::rect(
            center_x - 136.0,
            empty_button_top,
            center_x - 8.0,
            empty_button_top + theme::K_BUTTON_HEIGHT,
        );
        layout.empty_add_folder = theme::rect(
            center_x + 8.0,
            empty_button_top,
            center_x + 136.0,
            empty_button_top + theme::K_BUTTON_HEIGHT,
        );

        // Fluent Redesign layout computation (matches Figma design 1240x860 base @2x: 2480x1720)
        let full_sidebar_w = if width < 800.0 { 180.0 } else { 224.0 };
        let sb_t = sidebar_anim.clamp(0.0, 1.0);
        let sidebar_visible_eff = sidebar_visible || sb_t > 0.01;
        let sidebar_w = if sidebar_visible_eff {
            full_sidebar_w * sb_t
        } else {
            0.0
        };
        layout.sidebar_visible = sidebar_visible_eff;
        layout.sidebar = if sidebar_visible_eff && sidebar_w > 1.0 {
            theme::rect(0.0, 0.0, sidebar_w, height)
        } else {
            theme::EMPTY_RECT
        };

        // Top bar: hamburger, centred search, and the three real caption buttons on the right.
        layout.title_bar = theme::rect(0.0, 0.0, width, theme::K_FLUENT_TITLE_BAR_HEIGHT);
        layout.sidebar_hamburger = theme::rect(8.0, 6.0, 44.0, 42.0);
        layout.caption_close = theme::rect(
            width - theme::K_FLUENT_CAPTION_WIDTH,
            0.0,
            width,
            theme::K_FLUENT_TITLE_BAR_HEIGHT,
        );
        layout.caption_maximize = theme::rect(
            width - 2.0 * theme::K_FLUENT_CAPTION_WIDTH,
            0.0,
            width - theme::K_FLUENT_CAPTION_WIDTH,
            theme::K_FLUENT_TITLE_BAR_HEIGHT,
        );
        layout.caption_minimize = theme::rect(
            width - 3.0 * theme::K_FLUENT_CAPTION_WIDTH,
            0.0,
            width - 2.0 * theme::K_FLUENT_CAPTION_WIDTH,
            theme::K_FLUENT_TITLE_BAR_HEIGHT,
        );
        // Application menu (`⋯`), Quick Theme & Holiday button, and Compact Mini-Mode toggle.
        layout.app_menu_button = theme::rect(
            layout.caption_minimize.left - 8.0 - K_FLUENT_OVERFLOW_WIDTH,
            4.0,
            layout.caption_minimize.left - 8.0,
            theme::K_FLUENT_TITLE_BAR_HEIGHT - 4.0,
        );
        layout.quick_theme_btn = theme::rect(
            layout.app_menu_button.left - 4.0 - 34.0,
            6.0,
            layout.app_menu_button.left - 4.0,
            theme::K_FLUENT_TITLE_BAR_HEIGHT - 6.0,
        );
        layout.mini_mode_btn = theme::rect(
            layout.quick_theme_btn.left - 4.0 - 34.0,
            6.0,
            layout.quick_theme_btn.left - 4.0,
            theme::K_FLUENT_TITLE_BAR_HEIGHT - 6.0,
        );
        // Single-source-of-truth Compact Mini-Mode "Expand Window" button rect shared by renderer & hit-testing.
        let restore_lbl = crate::ui::i18n::t("mini.restore");
        let restore_w = measure_ui_text_width(restore_lbl, 13.0, 96.0).clamp(96.0, 160.0);
        let restore_r = (width - 12.0).max(110.0);
        let restore_l = (restore_r - restore_w).max(12.0);
        layout.mini_restore_btn = theme::rect(restore_l, 12.0, restore_r, 42.0);
        let nav_edge = if sidebar_visible_eff { sidebar_w } else { 0.0 };
        let search_min_right = layout.mini_mode_btn.left - 8.0;
        let search_w = 320.0f32.min((search_min_right - nav_edge - 48.0).max(160.0));
        let search_center = (nav_edge + search_min_right) * 0.5;
        layout.search_box = theme::rect(
            search_center - search_w * 0.5,
            8.0,
            search_center + search_w * 0.5,
            40.0,
        );
        layout.title_brand_rect = theme::rect(
            layout.sidebar_hamburger.right + 4.0,
            2.0,
            (layout.search_box.left - 8.0).max(layout.sidebar_hamburger.right + 140.0),
            theme::K_FLUENT_TITLE_BAR_HEIGHT - 2.0,
        );
        // Quick Theme & Holiday popover anchored beneath `quick_theme_btn`.
        let pop_w = 336.0f32.min((width - 24.0).max(240.0));
        let pop_h = 372.0f32.min((height - theme::K_FLUENT_TITLE_BAR_HEIGHT - 24.0).max(220.0));
        let pop_r = (layout.quick_theme_btn.right + 12.0).min(width - 12.0);
        let pop_l = (pop_r - pop_w).max(12.0);
        let pop_t = theme::K_FLUENT_TITLE_BAR_HEIGHT + 6.0;
        layout.theme_popover_rect = theme::rect(pop_l, pop_t, pop_l + pop_w, pop_t + pop_h);

        // Non-blocking bottom-right P2P Failure Fallback Hint Card (above footer).
        let hint_w = 368.0f32.min((width - 28.0).max(260.0));
        let hint_h = 196.0f32;
        let hint_r = width - 16.0;
        let hint_b = (height - theme::K_FLUENT_FOOTER_HEIGHT - 12.0).max(hint_h + 60.0);
        layout.p2p_hint_card = theme::rect(hint_r - hint_w, hint_b - hint_h, hint_r, hint_b);
        layout.p2p_hint_close = theme::rect(
            hint_r - 30.0,
            layout.p2p_hint_card.top + 8.0,
            hint_r - 8.0,
            layout.p2p_hint_card.top + 30.0,
        );
        layout.p2p_hint_expand = theme::rect(
            layout.p2p_hint_card.left + 12.0,
            hint_b - 32.0,
            layout.p2p_hint_card.left + 128.0,
            hint_b - 8.0,
        );
        layout.p2p_hint_dismiss_chk = theme::rect(
            layout.p2p_hint_card.left + 136.0,
            hint_b - 32.0,
            hint_r - 12.0,
            hint_b - 8.0,
        );
        for i in 0..4 {
            let ay = layout.p2p_hint_card.top + 56.0 + (i as f32) * 32.0;
            layout.p2p_hint_actions[i] = theme::rect(
                layout.p2p_hint_card.left + 12.0,
                ay,
                hint_r - 12.0,
                ay + 28.0,
            );
        }

        // In-app Fluent Snackbar centered above the status footer.
        let sb_w = 420.0f32.min((width - 40.0).max(240.0));
        let sb_h = 44.0f32;
        let sb_l = (width - sb_w) * 0.5;
        let sb_b = (height - theme::K_FLUENT_FOOTER_HEIGHT - 12.0).max(sb_h + 60.0);
        layout.snackbar_rect = theme::rect(sb_l, sb_b - sb_h, sb_l + sb_w, sb_b);
        layout.snackbar_close_btn =
            theme::rect(sb_l + sb_w - 32.0, sb_b - sb_h + 8.0, sb_l + sb_w - 8.0, sb_b - 8.0);
        layout.snackbar_action_btn = theme::rect(
            sb_l + sb_w - 114.0,
            sb_b - sb_h + 7.0,
            sb_l + sb_w - 38.0,
            sb_b - 7.0,
        );

        // Next-launch abnormal-exit recovery banner at top of content area.
        let rec_l = nav_edge + 16.0;
        let rec_r = (width - 16.0).max(rec_l + 240.0);
        let rec_t = theme::K_FLUENT_TITLE_BAR_HEIGHT + 8.0;
        layout.recovery_banner_rect = theme::rect(rec_l, rec_t, rec_r, rec_t + 44.0);
        layout.recovery_btn_dismiss = theme::rect(rec_r - 34.0, rec_t + 8.0, rec_r - 8.0, rec_t + 36.0);
        layout.recovery_btn_diag =
            theme::rect(rec_r - 170.0, rec_t + 7.0, rec_r - 40.0, rec_t + 37.0);
        layout.recovery_btn_safe =
            theme::rect(rec_r - 314.0, rec_t + 7.0, rec_r - 176.0, rec_t + 37.0);
        let panel_w = 400.0f32.max(search_w).min((width - 24.0).max(200.0));
        let panel_l = (search_center - panel_w * 0.5)
            .max(12.0)
            .min((width - 12.0 - panel_w).max(12.0));
        let panel_t = layout.title_bar.bottom.max(layout.search_box.bottom + 4.0);
        let row_h = 36.0f32;
        layout.search_panel = theme::rect(panel_l, panel_t, panel_l + panel_w, panel_t + 16.0 + row_h * 8.0);
        for i in 0..8 {
            let rt = panel_t + 8.0 + (i as f32) * row_h;
            layout.search_rows[i] = theme::rect(panel_l + 6.0, rt, panel_l + panel_w - 6.0, rt + row_h);
        }

        // Sidebar navigation (all empty while collapsed).
        if sidebar_visible_eff && sidebar_w > 40.0 {
            let nav_top = theme::K_FLUENT_TITLE_BAR_HEIGHT + 8.0;
            layout.sidebar_workspace_label =
                theme::rect(20.0, nav_top, sidebar_w - 12.0, nav_top + 18.0);
            layout.sidebar_nav_home =
                theme::rect(8.0, nav_top + 20.0, sidebar_w - 8.0, nav_top + 50.0);
            layout.sidebar_nav_transfers =
                theme::rect(8.0, nav_top + 53.0, sidebar_w - 8.0, nav_top + 83.0);
            layout.sidebar_nav_history =
                theme::rect(8.0, nav_top + 86.0, sidebar_w - 8.0, nav_top + 116.0);
            layout.sidebar_nav_sites =
                theme::rect(8.0, nav_top + 119.0, sidebar_w - 8.0, nav_top + 149.0);
            layout.sidebar_nav_lan =
                theme::rect(8.0, nav_top + 152.0, sidebar_w - 8.0, nav_top + 182.0);
            layout.sidebar_nav_jobs =
                theme::rect(8.0, nav_top + 185.0, sidebar_w - 8.0, nav_top + 215.0);
            let devices_top = nav_top + 223.0;
            layout.sidebar_devices_label =
                theme::rect(20.0, devices_top, sidebar_w - 12.0, devices_top + 18.0);
            let dev_list_top = devices_top + 20.0;
            let dev_list_h = ((height - 52.0 - dev_list_top) * 0.48).clamp(84.0, 176.0);
            layout.sidebar_devices_viewport =
                theme::rect(8.0, dev_list_top, sidebar_w - 8.0, dev_list_top + dev_list_h);
            layout.sidebar_devices_scrollbar = theme::rect(
                sidebar_w - 12.0,
                dev_list_top + 2.0,
                sidebar_w - 8.0,
                dev_list_top + dev_list_h - 2.0,
            );
            layout.sidebar_device_pc =
                theme::rect(8.0, dev_list_top, sidebar_w - 14.0, dev_list_top + 40.0);
            layout.sidebar_device_t7 =
                theme::rect(8.0, dev_list_top + 43.0, sidebar_w - 14.0, dev_list_top + 83.0);
            layout.sidebar_device_bars[0] = theme::rect(
                layout.sidebar_device_pc.left + 14.0,
                layout.sidebar_device_pc.bottom - 5.0,
                layout.sidebar_device_pc.right - 12.0,
                layout.sidebar_device_pc.bottom - 2.0,
            );
            layout.sidebar_device_bars[1] = theme::rect(
                layout.sidebar_device_t7.left + 14.0,
                layout.sidebar_device_t7.bottom - 5.0,
                layout.sidebar_device_t7.right - 12.0,
                layout.sidebar_device_t7.bottom - 2.0,
            );
            layout.sidebar_drive_card = theme::EMPTY_RECT;
            layout.sidebar_drive_bar = theme::EMPTY_RECT;
            layout.sidebar_settings =
                theme::rect(8.0, height - 52.0, sidebar_w - 8.0, height - 8.0);
            let mounts_top = dev_list_top + dev_list_h + 8.0;
            let mounts_bottom = layout.sidebar_settings.top - 8.0;
            if mounts_bottom > mounts_top + 26.0 {
                layout.sidebar_mounts_label =
                    theme::rect(20.0, mounts_top, 102.0, mounts_top + 20.0);
                layout.sidebar_add_mount =
                    theme::rect(104.0, mounts_top - 1.0, 166.0, mounts_top + 21.0);
                layout.sidebar_manage_sites =
                    theme::rect(168.0, mounts_top - 1.0, sidebar_w - 8.0, mounts_top + 21.0);
                let list_top = mounts_top + 24.0;
                layout.sidebar_devices_region =
                    theme::rect(8.0, list_top, sidebar_w - 8.0, mounts_bottom);
                let row_h = 38.0f32;
                for i in 0..layout.sidebar_mount_rows.len() {
                    let rt = list_top + (i as f32) * (row_h + 2.0);
                    let rb = rt + row_h;
                    if rb <= mounts_bottom {
                        let row_rect = theme::rect(8.0, rt, sidebar_w - 8.0, rb);
                        layout.sidebar_mount_rows[i] = row_rect;
                        layout.sidebar_mount_actions[i] = theme::rect(
                            row_rect.right - 28.0,
                            row_rect.top + 8.0,
                            row_rect.right - 6.0,
                            row_rect.bottom - 8.0,
                        );
                    }
                }
            }
        }

        // Content column.
        let footer_h = theme::K_FLUENT_FOOTER_HEIGHT;
        let footer_top = height - footer_h;
        let content_l = if sidebar_visible_eff { sidebar_w + 24.0 } else { 24.0 };
        let content_r = width - 24.0;
        let content_w = (content_r - content_l).max(1.0);
        let cs_t = console_anim.clamp(0.0, 1.0);
        let console_visible_eff = (console_open || cs_t > 0.01) && height > 320.0;
        let content_bottom = if console_visible_eff {
            let full_drawer_h = (height * 0.28)
                .clamp(150.0, 240.0)
                .min((footer_top - 160.0).max(120.0));
            let drawer_h = (full_drawer_h * cs_t).max(32.0);
            let drawer_bottom = footer_top - 4.0;
            let drawer_top = (drawer_bottom - drawer_h)
                .max(theme::K_FLUENT_TITLE_BAR_HEIGHT + 120.0);
            layout.console_drawer = theme::rect(content_l, drawer_top, content_r, drawer_bottom);
            layout.console_drawer_header =
                theme::rect(content_l, drawer_top, content_r, drawer_top + 30.0);
            layout.console_drawer_body = theme::rect(
                content_l + 8.0,
                drawer_top + 34.0,
                content_r - 8.0,
                drawer_bottom - 6.0,
            );
            layout.console_btn_close = theme::rect(
                content_r - 30.0,
                drawer_top + 4.0,
                content_r - 6.0,
                drawer_top + 26.0,
            );
            layout.console_btn_clear = theme::rect(
                layout.console_btn_close.left - 54.0,
                drawer_top + 4.0,
                layout.console_btn_close.left - 6.0,
                drawer_top + 26.0,
            );
            layout.console_btn_copy = theme::rect(
                layout.console_btn_clear.left - 54.0,
                drawer_top + 4.0,
                layout.console_btn_clear.left - 6.0,
                drawer_top + 26.0,
            );
            layout.console_btn_native = theme::rect(
                layout.console_btn_copy.left - 84.0,
                drawer_top + 4.0,
                layout.console_btn_copy.left - 6.0,
                drawer_top + 26.0,
            );
            drawer_top - 8.0
        } else {
            footer_top
        };
        layout.content_area =
            theme::rect(content_l, theme::K_FLUENT_TITLE_BAR_HEIGHT, content_r, content_bottom);
        layout.content_title = theme::rect(content_l, 54.0, content_l + 320.0, 92.0);
        layout.content_subtitle = theme::rect(content_l, 92.0, content_l + 420.0, 118.0);
        let new_btn_w = 150.0;
        layout.new_transfer_btn = theme::rect(content_r - new_btn_w, 58.0, content_r, 94.0);

        // Device / Mount File Browser page geometry (Single-Pane + Dual-Pane).
        let build_pane_geometry =
            |bounds: D2D_RECT_F,
             crumbs_override: Option<D2D_RECT_F>,
             show_filter: bool,
             is_dual: bool|
             -> PaneLayout {
                let mut pl = PaneLayout {
                    bounds,
                    ..PaneLayout::default()
                };
                let inner_l = bounds.left;
                let inner_r = bounds.right;
                let pw = (inner_r - inner_l).max(120.0);
                let mut y = bounds.top;
                if is_dual {
                    pl.mini_bar = theme::rect(inner_l, y, inner_r, y + 28.0);
                    let badge_w = 54.0f32.min(pw * 0.25);
                    pl.role_badge = theme::rect(inner_l, y + 2.0, inner_l + badge_w, y + 26.0);
                    pl.btn_refresh = theme::rect(inner_r - 28.0, y, inner_r, y + 28.0);
                    pl.btn_up = theme::rect(
                        pl.btn_refresh.left - 32.0,
                        y,
                        pl.btn_refresh.left - 4.0,
                        y + 28.0,
                    );
                    pl.drive_picker = theme::rect(
                        pl.role_badge.right + 6.0,
                        y,
                        (pl.btn_up.left - 6.0).max(pl.role_badge.right + 46.0),
                        y + 28.0,
                    );
                    y = pl.mini_bar.bottom + 4.0;
                }
                if let Some(crumbs_rc) = crumbs_override {
                    pl.crumbs = crumbs_rc;
                } else {
                    let crumb_h = if is_dual { 26.0 } else { 28.0 };
                    pl.crumbs = theme::rect(inner_l, y, inner_r, y + crumb_h);
                    y = pl.crumbs.bottom + 6.0;
                }
                if show_filter {
                    pl.filter_bar = theme::rect(inner_l, y, inner_r, y + 28.0);
                    pl.filter_clear =
                        theme::rect(inner_r - 28.0, y + 2.0, inner_r - 4.0, y + 26.0);
                    y = pl.filter_bar.bottom + 6.0;
                }
                pl.header = theme::rect(inner_l, y, inner_r, y + 28.0);
                pl.col_check = theme::rect(inner_l + 4.0, y, inner_l + 32.0, y + 28.0);
                if pw < 340.0 {
                    let size_l = (inner_r - 92.0).max(inner_l + 100.0);
                    pl.col_name = theme::rect(inner_l + 34.0, y, size_l - 4.0, y + 28.0);
                    pl.col_size = theme::rect(size_l, y, inner_r - 12.0, y + 28.0);
                    pl.col_modified = theme::EMPTY_RECT;
                } else {
                    let mod_w = if pw < 440.0 { 96.0 } else { 124.0 };
                    let size_w = if pw < 440.0 { 78.0 } else { 98.0 };
                    let size_r = inner_r - 14.0 - mod_w - 6.0;
                    let size_l = (size_r - size_w).max(inner_l + 110.0);
                    pl.col_name =
                        theme::rect(inner_l + 34.0, y, (size_l - 4.0).max(inner_l + 90.0), y + 28.0);
                    pl.col_size = theme::rect(size_l, y, size_r, y + 28.0);
                    pl.col_modified = theme::rect(size_r + 6.0, y, inner_r - 14.0, y + 28.0);
                }
                pl.status = theme::rect(
                    inner_l,
                    (bounds.bottom - 22.0).max(pl.header.bottom + 4.0),
                    inner_r,
                    bounds.bottom,
                );
                let rows_t = pl.header.bottom + 2.0;
                let rows_b = (pl.status.top - 4.0).max(rows_t);
                pl.scrollbar = theme::rect(inner_r - 8.0, rows_t, inner_r - 2.0, rows_b);
                let browser_row_h = 32.0f32;
                let fit = ((rows_b - rows_t) / browser_row_h).floor().max(0.0) as usize;
                pl.visible_rows = fit.min(pl.rows.len());
                for i in 0..pl.visible_rows {
                    let rt = rows_t + (i as f32) * browser_row_h;
                    pl.rows[i] = theme::rect(inner_l, rt, inner_r, rt + browser_row_h);
                }
                pl
            };

        if dual_pane {
            let bar_t = theme::K_FLUENT_TITLE_BAR_HEIGHT + 10.0;
            let bar_b = bar_t + 30.0;
            let dual_w = 84.0f32;
            let toggle_l = (content_r - dual_w).max(content_l);
            layout.browser_dual_toggle = theme::rect(toggle_l, bar_t, content_r, bar_b);
            let hidden_w = 96.0f32;
            let hidden_r = (toggle_l - 6.0).max(content_l);
            let hidden_l = (hidden_r - hidden_w).max(content_l);
            layout.browser_show_hidden = theme::rect(hidden_l, bar_t, hidden_r, bar_b);
            let tool_r = (hidden_l - 8.0).max(content_l);
            let gap_b = 6.0f32;
            let avail_b = (tool_r - content_l - gap_b * 2.0).max(160.0);
            let copy_w = 156.0f32.min(avail_b * 0.42);
            let move_w = 108.0f32.min(avail_b * 0.29);
            let swap_w = 116.0f32.min((avail_b - copy_w - move_w).max(60.0));
            let mut bx = content_l;
            layout.browser_dual_copy = theme::rect(bx, bar_t, bx + copy_w, bar_b);
            bx += copy_w + gap_b;
            layout.browser_dual_move = theme::rect(bx, bar_t, bx + move_w, bar_b);
            bx += move_w + gap_b;
            layout.browser_dual_swap = theme::rect(bx, bar_t, (bx + swap_w).min(tool_r), bar_b);

            let panes_t = bar_b + 8.0;
            let panes_b = (content_bottom - 4.0).max(panes_t + 96.0);
            let gap_x = 12.0f32;
            let ratio = split_ratio.clamp(0.25, 0.75);
            let min_pane = 160.0f32.min(((content_w - gap_x) * 0.45).max(80.0));
            let max_left = (content_w - gap_x - min_pane).max(min_pane);
            let left_w = ((content_w - gap_x) * ratio).clamp(min_pane, max_left);
            let left_bounds = theme::rect(content_l, panes_t, content_l + left_w, panes_b);
            layout.browser_splitter =
                theme::rect(left_bounds.right, panes_t, left_bounds.right + gap_x, panes_b);
            let right_bounds = theme::rect(
                (left_bounds.right + gap_x).min(content_r - 80.0),
                panes_t,
                content_r,
                panes_b,
            );
            layout.browser_panes[0] = build_pane_geometry(left_bounds, None, filter_open[0], true);
            layout.browser_panes[1] = build_pane_geometry(right_bounds, None, filter_open[1], true);
            layout.browser_crumbs = layout.browser_panes[0].crumbs;
        } else {
            let crumbs_t = 122.0;
            layout.browser_crumbs = theme::rect(content_l, crumbs_t, content_r, crumbs_t + 28.0);
            let bar_t = crumbs_t + 34.0;
            let bar_b = bar_t + 30.0;
            // Dynamic text-width calculation across all 6 browser toolbar buttons (never clips or overflows!)
            let tf = crate::ui::i18n::tf;
            let raw_w = [
                measure_ui_text_width(tf("browser.up"), 14.0, 56.0),
                measure_ui_text_width(tf("browser.refresh"), 14.0, 68.0),
                measure_ui_text_width(tf("browser.add_transfer"), 14.0, 96.0),
                measure_ui_text_width(tf("browser.set_dest"), 14.0, 100.0),
                measure_ui_text_width(tf("browser.show_hidden"), 12.0, 74.0),
                measure_ui_text_width(tf("browser.dual_pane"), 12.0, 82.0),
            ];
            let gap_b = 6.0f32;
            let total_avail = (content_r - content_l - gap_b * 5.0).max(200.0);
            let raw_sum: f32 = raw_w.iter().sum();
            let scale = if raw_sum > total_avail { total_avail / raw_sum } else { 1.0 };
            let w: Vec<f32> = raw_w.iter().map(|v| (v * scale).floor()).collect();
            let mut bx = content_l;
            layout.browser_up = theme::rect(bx, bar_t, bx + w[0], bar_b);
            bx += w[0] + gap_b;
            layout.browser_refresh = theme::rect(bx, bar_t, bx + w[1], bar_b);
            bx += w[1] + gap_b;
            layout.browser_add_transfer = theme::rect(bx, bar_t, bx + w[2], bar_b);
            bx += w[2] + gap_b;
            layout.browser_set_dest = theme::rect(bx, bar_t, bx + w[3], bar_b);

            let dual_l = (content_r - w[5]).max(layout.browser_set_dest.right + gap_b);
            layout.browser_dual_toggle = theme::rect(dual_l, bar_t, content_r, bar_b);
            let hidden_r = (dual_l - gap_b).max(layout.browser_set_dest.right + gap_b);
            let hidden_l = (hidden_r - w[4]).max(layout.browser_set_dest.right + gap_b);
            layout.browser_show_hidden = theme::rect(hidden_l, bar_t, hidden_r, bar_b);

            let dest_t = bar_b + 6.0;
            let dest_b = dest_t + 28.0;
            layout.browser_dest_bar = theme::rect(content_l, dest_t, content_r, dest_b);
            let clear_w = measure_ui_text_width(tf("browser.dest_clear"), 12.0, 52.0);
            let change_w = measure_ui_text_width(tf("browser.dest_change"), 12.0, 58.0);
            layout.browser_dest_clear =
                theme::rect(content_r - clear_w - 4.0, dest_t + 3.0, content_r - 4.0, dest_b - 3.0);
            layout.browser_dest_change = theme::rect(
                layout.browser_dest_clear.left - change_w - 6.0,
                dest_t + 3.0,
                layout.browser_dest_clear.left - 6.0,
                dest_b - 3.0,
            );
            let table_t = dest_b + 8.0;
            let table_b = (content_bottom - 4.0).max(table_t + 80.0);
            layout.browser_panes[0] = build_pane_geometry(
                theme::rect(content_l, table_t, content_r, table_b),
                Some(layout.browser_crumbs),
                filter_open[0],
                false,
            );
            layout.browser_panes[1] = PaneLayout::default();
        }
        let p0 = &layout.browser_panes[0];
        layout.browser_header = p0.header;
        layout.browser_col_check = p0.col_check;
        layout.browser_col_name = p0.col_name;
        layout.browser_col_size = p0.col_size;
        layout.browser_col_modified = p0.col_modified;
        layout.browser_status = p0.status;
        layout.browser_scrollbar = p0.scrollbar;
        layout.browser_visible_rows = p0.visible_rows.min(layout.browser_rows.len());
        for i in 0..layout.browser_visible_rows {
            layout.browser_rows[i] = p0.rows[i];
        }

        for pane in &mut layout.browser_panes {
            if !theme::is_empty(pane.crumbs) && theme::width(pane.crumbs) >= 64.0 {
                pane.crumbs_edit_btn = theme::rect(
                    pane.crumbs.right - 28.0,
                    pane.crumbs.top + 2.0,
                    pane.crumbs.right - 2.0,
                    pane.crumbs.bottom - 2.0,
                );
            }
        }

        // Vertical reflow: the queue keeps as many whole 56-DIP rows as the window allows while the
        // active card keeps at least `K_FLUENT_CARD_MIN_HEIGHT` (plus chart space when expanded),
        // and nothing may touch the footer.
        let card_top = 128.0;
        let gap = 20.0;
        let graph_extra = if active_graph_expanded { 96.0 } else { 0.0 };
        let card_min_h = theme::K_FLUENT_CARD_MIN_HEIGHT + graph_extra;
        let card_max_h = theme::K_FLUENT_CARD_MAX_HEIGHT + graph_extra;
        let available = (content_bottom - 12.0 - card_top).max(theme::K_FLUENT_CARD_MIN_HEIGHT);
        let queue_block = |rows: f32| theme::K_FLUENT_QUEUE_HEADER_HEIGHT + 8.0 + rows * theme::K_FLUENT_QUEUE_ROW_HEIGHT;
        let mut rows = 3.0f32;
        while rows > 0.0 && available - queue_block(rows) - gap < card_min_h {
            rows -= 1.0;
        }
        let card_h = if rows > 0.0 {
            (available - queue_block(rows) - gap).min(card_max_h)
        } else {
            available
        };
        layout.queue_rows_visible = rows as i32;

        // Active card (internal geometry scales with the card height).
        let card_bottom = card_top + card_h;
        layout.active_card = theme::rect(content_l, card_top, content_r, card_bottom);
        layout.active_card_icon = theme::rect(content_l + 20.0, card_top + 18.0, content_l + 58.0, card_top + 56.0);
        layout.active_card_title = theme::rect(content_l + 68.0, card_top + 14.0, content_r - 200.0, card_top + 40.0);
        layout.active_card_subtitle = theme::rect(content_l + 68.0, card_top + 40.0, content_r - 200.0, card_top + 62.0);
        layout.active_card_retry_failed = theme::rect(content_r - 294.0, card_top + 16.0, content_r - 146.0, card_top + 50.0);
        layout.active_card_graph_toggle =
            theme::rect(content_r - 178.0, card_top + 16.0, content_r - 144.0, card_top + 50.0);
        layout.active_card_pause = theme::rect(content_r - 138.0, card_top + 16.0, content_r - 58.0, card_top + 50.0);
        layout.active_card_cancel = theme::rect(content_r - 50.0, card_top + 16.0, content_r - 16.0, card_top + 50.0);
        layout.active_card_paths = theme::rect(content_l + 20.0, card_top + 68.0, content_r - 20.0, card_top + 92.0);
        layout.active_card_percent = theme::rect(content_l + 20.0, card_top + 96.0, content_l + 110.0, card_top + 138.0);
        layout.active_card_progress_text = theme::rect(content_l + 118.0, card_top + 106.0, (content_l + 306.0).min(content_r - 180.0), card_top + 130.0);
        layout.active_card_eta = theme::rect(content_r - 176.0, card_top + 106.0, content_r - 20.0, card_top + 130.0);
        let fly_avail_l = layout.active_card_progress_text.right + 12.0;
        let fly_avail_r = layout.active_card_eta.left - 12.0;
        let fly_avail_w = fly_avail_r - fly_avail_l;
        layout.active_card_fly_stage = if fly_avail_w >= 96.0 {
            let stage_w = fly_avail_w.min(220.0);
            let cx = (fly_avail_l + fly_avail_r) * 0.5;
            theme::rect(cx - stage_w * 0.5, card_top + 98.0, cx + stage_w * 0.5, card_top + 136.0)
        } else {
            theme::EMPTY_RECT
        };
        layout.active_card_progress_bar = theme::rect(content_l + 20.0, card_top + 142.0, content_r - 20.0, card_top + 148.0);
        let stats_bottom = card_bottom - 16.0;
        let stats_top = stats_bottom - 44.0;
        let col_w = (content_w - 40.0) / 3.0;
        layout.active_card_stats_col1 = theme::rect(content_l + 20.0, stats_top, content_l + 20.0 + col_w, stats_bottom);
        layout.active_card_stats_col2 = theme::rect(content_l + 20.0 + col_w, stats_top, content_l + 20.0 + 2.0 * col_w, stats_bottom);
        layout.active_card_stats_col3 = theme::rect(content_l + 20.0 + 2.0 * col_w, stats_top, content_r - 20.0, stats_bottom);
        let chart_top = card_top + 154.0;
        let chart_bottom = stats_top - 10.0;
        layout.active_card_chart = if chart_bottom - chart_top >= 30.0 {
            theme::rect(content_l + 20.0, chart_top, content_r - 20.0, chart_bottom)
        } else {
            theme::EMPTY_RECT
        };
        if !theme::is_empty(layout.active_card_chart) {
            let banner = layout.active_card_chart;
            layout.active_card_error_banner = banner;
            layout.active_card_error_toggle = theme::rect(
                (banner.right - 152.0).max(banner.left + 80.0),
                banner.top + 6.0,
                banner.right - 8.0,
                banner.top + 28.0,
            );
        } else {
            let strip = theme::rect(
                content_l + 20.0,
                card_top + 150.0,
                content_r - 20.0,
                stats_top - 4.0,
            );
            if theme::height(strip) >= 20.0 {
                layout.active_card_error_banner = strip;
                layout.active_card_error_toggle = theme::rect(
                    (strip.right - 152.0).max(strip.left + 80.0),
                    strip.top + 2.0,
                    strip.right - 6.0,
                    (strip.bottom - 2.0).min(strip.top + 24.0),
                );
            }
        }

        // Queue: header plus the whole rows the reflow allowed.
        let q_top = card_bottom + gap;
        layout.queue_header = theme::rect(
            content_l,
            q_top,
            content_r,
            q_top + theme::K_FLUENT_QUEUE_HEADER_HEIGHT,
        );
        let q_card_top = layout.queue_header.bottom + 8.0;
        let row_h = theme::K_FLUENT_QUEUE_ROW_HEIGHT;
        layout.queue_card = if layout.queue_rows_visible > 0 {
            theme::rect(
                content_l,
                q_card_top,
                content_r,
                q_card_top + layout.queue_rows_visible as f32 * row_h,
            )
        } else {
            theme::EMPTY_RECT
        };
        layout.queue_row_0 = theme::rect(content_l, q_card_top, content_r, q_card_top + row_h);
        layout.queue_row_1 = theme::rect(content_l, q_card_top + row_h, content_r, q_card_top + 2.0 * row_h);
        layout.queue_row_2 = theme::rect(content_l, q_card_top + 2.0 * row_h, content_r, q_card_top + 3.0 * row_h);
        layout.queue_cancel_0 = theme::rect(content_r - 44.0, q_card_top + 14.0, content_r - 14.0, q_card_top + 44.0);
        layout.queue_cancel_1 = theme::rect(content_r - 44.0, q_card_top + row_h + 14.0, content_r - 14.0, q_card_top + row_h + 44.0);
        layout.queue_cancel_2 = theme::rect(content_r - 44.0, q_card_top + 2.0 * row_h + 14.0, content_r - 14.0, q_card_top + 2.0 * row_h + 44.0);
        layout.queue_promote_btns[0] = theme::rect(content_r - 78.0, q_card_top + 14.0, content_r - 48.0, q_card_top + 44.0);
        layout.queue_promote_btns[1] = theme::rect(content_r - 78.0, q_card_top + row_h + 14.0, content_r - 48.0, q_card_top + row_h + 44.0);
        layout.queue_promote_btns[2] = theme::rect(content_r - 78.0, q_card_top + 2.0 * row_h + 14.0, content_r - 48.0, q_card_top + 2.0 * row_h + 44.0);
        layout.queue_scrollbar = if layout.queue_rows_visible > 0 {
            theme::rect(
                content_r - 8.0,
                q_card_top + 6.0,
                content_r - 2.0,
                q_card_top + layout.queue_rows_visible as f32 * row_h - 6.0,
            )
        } else {
            theme::EMPTY_RECT
        };

        // Empty state replaces the whole dashboard column.
        let ez = theme::rect(content_l, card_top, content_r, content_bottom - 12.0);
        layout.fluent_empty_zone = ez;
        // History filter chips (All / Local / Remote / LAN / Failed) docked at the top of History tab
        {
            let chip_y = layout.content_subtitle.bottom + 6.0;
            let mut cx = content_l;
            let chip_w = 78.0f32;
            for i in 0..5 {
                layout.history_filter_chips[i] =
                    theme::rect(cx, chip_y, (cx + chip_w).min(content_r), chip_y + 26.0);
                cx += chip_w + 6.0;
            }
        }
        // Browser Quick Inspector right-side overlay drawer
        {
            let insp_w = 276.0f32.min((content_r - content_l) * 0.42).max(200.0);
            let insp_l = (content_r - insp_w).max(content_l + 120.0);
            let insp_t = card_top;
            let insp_b = content_bottom - 12.0;
            layout.browser_inspector_panel = theme::rect(insp_l, insp_t, content_r, insp_b);
            layout.browser_inspector_hash_btn =
                theme::rect(insp_l + 12.0, insp_b - 42.0, insp_l + (insp_w - 30.0) * 0.5 + 12.0, insp_b - 12.0);
            layout.browser_inspector_copy_btn =
                theme::rect(layout.browser_inspector_hash_btn.right + 6.0, insp_b - 42.0, content_r - 12.0, insp_b - 12.0);
        }
        let ez_cx = (ez.left + ez.right) * 0.5;
        let ez_cy = (ez.top + ez.bottom) * 0.5;
        // Interactive seasonal centerpiece illustration rect (shared identically by renderer & hit-testing).
        let avail_top = (ez_cy - 54.0) - (ez.top + 18.0);
        if avail_top >= 64.0 {
            let sz = avail_top.min(118.0);
            let top = ez_cy - 52.0 - sz;
            layout.fluent_empty_centerpiece =
                theme::rect(ez_cx - sz * 0.5, top, ez_cx + sz * 0.5, top + sz);
        }
        let max_btn_band = ((ez.right - ez.left) - 32.0).max(180.0);
        let btn_gap = 10.0f32;
        let tf = crate::ui::i18n::tf;
        let rw1 = measure_ui_text_width(&format!("+ {}", tf("fluent.add_files")), 14.0, 108.0);
        let rw2 = measure_ui_text_width(&format!("+ {}", tf("fluent.add_folder")), 14.0, 114.0);
        let rw3 = measure_ui_text_width(tf("fluent.add_remote"), 14.0, 130.0);
        let rw4 = measure_ui_text_width(tf("fluent.enter_share_code"), 14.0, 128.0);
        let one_row_total = rw1 + rw2 + rw3 + rw4 + 3.0 * btn_gap;
        let btn_t = (ez_cy + 26.0).min((ez.bottom - 46.0).max(ez.top + 8.0));
        let btn_b = btn_t + 34.0;
        if one_row_total <= max_btn_band {
            // Everything fits on one row at its measured width: never scale the buttons below their
            // label width (that was why "Add from Remote Sites" rendered as "#ld from Remote Si").
            let mut bx = ez_cx - one_row_total * 0.5;
            layout.fluent_empty_add_files = theme::rect(bx, btn_t, bx + rw1, btn_b);
            bx += rw1 + btn_gap;
            layout.fluent_empty_add_folder = theme::rect(bx, btn_t, bx + rw2, btn_b);
            bx += rw2 + btn_gap;
            layout.fluent_empty_add_remote = theme::rect(bx, btn_t, bx + rw3, btn_b);
            bx += rw3 + btn_gap;
            layout.fluent_empty_share_code = theme::rect(bx, btn_t, bx + rw4, btn_b);
        } else {
            // Two centered rows with full label widths; the card grows to reserve both rows.
            let row1_w = rw1 + rw2 + btn_gap;
            let row2_w = rw3 + rw4 + btn_gap;
            let row_gap = 8.0;
            let row1_top = (ez_cy + 4.0).min((ez.bottom - 86.0).max(ez.top + 8.0));
            let row1_bottom = row1_top + 34.0;
            let row2_top = row1_bottom + row_gap;
            let row2_bottom = row2_top + 34.0;
            let mut bx = ez_cx - row1_w * 0.5;
            layout.fluent_empty_add_files = theme::rect(bx, row1_top, bx + rw1, row1_bottom);
            bx += rw1 + btn_gap;
            layout.fluent_empty_add_folder = theme::rect(bx, row1_top, bx + rw2, row1_bottom);
            bx = ez_cx - row2_w * 0.5;
            layout.fluent_empty_add_remote = theme::rect(bx, row2_top, bx + rw3, row2_bottom);
            bx += rw3 + btn_gap;
            layout.fluent_empty_share_code = theme::rect(bx, row2_top, bx + rw4, row2_bottom);
        }
        // Up to 3 quick recent/pinned destination chips below the empty dropzone buttons
        {
            let chip_top = (layout.fluent_empty_share_code.bottom + 18.0)
                .min((ez.bottom - 34.0).max(ez.top + 8.0));
            let chip_h = 26.0f32;
            let chip_w = ((max_btn_band - 20.0) / 3.0).clamp(110.0, 210.0);
            let total_chips_w = chip_w * 3.0 + 16.0;
            let mut cx = ez_cx - total_chips_w * 0.5;
            if chip_top + chip_h <= ez.bottom - 8.0 {
                for i in 0..3 {
                    layout.empty_recent_chips[i] =
                        theme::rect(cx, chip_top, cx + chip_w, chip_top + chip_h);
                    cx += chip_w + 8.0;
                }
            }
            // Optional Clipboard Quick-Paste pill anchored cleanly beneath the recent chips (or action row)
            let paste_w = 340.0f32.min(max_btn_band);
            let paste_top = if !theme::is_empty(layout.empty_recent_chips[0])
                && layout.empty_recent_chips[0].bottom + 10.0 + 30.0 <= ez.bottom - 6.0
            {
                layout.empty_recent_chips[0].bottom + 10.0
            } else {
                chip_top
            };
            if paste_top + 30.0 <= ez.bottom - 6.0 {
                layout.fluent_empty_paste_clipboard = theme::rect(
                    ez_cx - paste_w * 0.5,
                    paste_top,
                    ez_cx + paste_w * 0.5,
                    paste_top + 30.0,
                );
            }
        }

        // Composer page: the legacy form/list/rail are laid out for this rectangle and drawn with a
        // translation, so their geometry and hit-testing stay identical to the code they came from.
        layout.composer_sheet = theme::rect(sidebar_w + 12.0, theme::K_FLUENT_TITLE_BAR_HEIGHT + 8.0, width - 12.0, content_bottom - 8.0);
        layout.composer_close = theme::rect(
            layout.composer_sheet.right - 44.0,
            layout.composer_sheet.top + 8.0,
            layout.composer_sheet.right - 12.0,
            layout.composer_sheet.top + 40.0,
        );

        // Remote Sites workspace (`TAB_REMOTE_SITES = 4`) & LAN Transfer (`TAB_LAN_TRANSFER = 5`).
        let page_top = (layout.content_subtitle.bottom + 10.0).min(content_bottom - 120.0);
        let page_bottom = (content_bottom - 10.0).max(page_top + 120.0);
        // Home page: KPI stats strip + 2x2 choice cards + quick actions + recent transfers.
        let home_gap = 12.0f32;
        let home_w = (content_r - content_l).max(280.0);
        // Customize Theme pill on top-right of Home header
        layout.home_customize_theme_btn = theme::rect(
            (content_r - 166.0).max(content_l + 180.0),
            layout.content_title.top + 4.0,
            content_r,
            layout.content_title.top + 36.0,
        );
        // 3 live KPI stat cards
        let stat_h = 54.0f32;
        let stat_top = page_top + 2.0;
        let stat_w = ((home_w - home_gap * 2.0) / 3.0).max(90.0);
        for i in 0..3 {
            let sl = content_l + (i as f32) * (stat_w + home_gap);
            layout.home_stats_rects[i] = theme::rect(sl, stat_top, sl + stat_w, stat_top + stat_h);
        }
        let home_card_w = ((home_w - home_gap) * 0.5).max(140.0);
        let home_card_h = 84.0f32;
        let home_top = stat_top + stat_h + 12.0;
        let home_row2 = home_top + home_card_h + home_gap;
        layout.home_cards[0] =
            theme::rect(content_l, home_top, content_l + home_card_w, home_top + home_card_h);
        layout.home_cards[1] = theme::rect(
            content_l + home_card_w + home_gap,
            home_top,
            content_r,
            home_top + home_card_h,
        );
        layout.home_cards[2] =
            theme::rect(content_l, home_row2, content_l + home_card_w, home_row2 + home_card_h);
        layout.home_cards[3] = theme::rect(
            content_l + home_card_w + home_gap,
            home_row2,
            content_r,
            home_row2 + home_card_h,
        );
        let receive_top = (home_row2 + home_card_h + 12.0).min(page_bottom - 40.0);
        layout.home_receive_btn = theme::rect(
            content_l,
            receive_top,
            content_l + 220.0,
            receive_top + 34.0,
        );
        // Compact recent transfers list beneath quick actions when space permits
        let recent_top = receive_top + 46.0;
        if recent_top + 38.0 <= page_bottom {
            let r_h = 34.0f32;
            for i in 0..4 {
                let ry = recent_top + (i as f32) * (r_h + 4.0);
                if ry + r_h <= page_bottom {
                    layout.home_recent_rows[i] = theme::rect(content_l, ry, content_r, ry + r_h);
                    layout.home_recent_open[i] =
                        theme::rect(content_r - 92.0, ry + 4.0, content_r - 8.0, ry + r_h - 4.0);
                }
            }
        }
        // Jobs page: one list card over a footer action row.
        layout.jobs_list = theme::rect(
            content_l,
            page_top,
            content_r,
            (page_bottom - 52.0).max(page_top + 120.0),
        );
        layout.jobs_row_height = 44.0;
        let jobs_btn_y = page_bottom - 42.0;
        let jobs_btn_w = 124.0f32;
        layout.jobs_new_btn =
            theme::rect(content_l, jobs_btn_y, content_l + jobs_btn_w, jobs_btn_y + 34.0);
        layout.jobs_run_btn = theme::rect(
            content_l + jobs_btn_w + 8.0,
            jobs_btn_y,
            content_l + jobs_btn_w * 2.0 + 8.0,
            jobs_btn_y + 34.0,
        );
        layout.jobs_edit_btn = theme::rect(
            content_l + jobs_btn_w * 2.0 + 16.0,
            jobs_btn_y,
            content_l + jobs_btn_w * 3.0 + 16.0,
            jobs_btn_y + 34.0,
        );
        layout.jobs_delete_btn = theme::rect(
            content_l + jobs_btn_w * 3.0 + 24.0,
            jobs_btn_y,
            content_l + jobs_btn_w * 4.0 + 24.0,
            jobs_btn_y + 34.0,
        );
        let list_w = (content_w * 0.29).clamp(200.0, 260.0);
        layout.sites_list_card = theme::rect(content_l, page_top, content_l + list_w, page_bottom);
        let list_btn_y = (page_bottom - 42.0).max(page_top + 60.0);
        let half_btn_w = ((list_w - 28.0) * 0.5).max(40.0);
        layout.sites_btn_new = theme::rect(
            content_l + 10.0,
            list_btn_y,
            content_l + 10.0 + half_btn_w,
            list_btn_y + 32.0,
        );
        layout.sites_btn_delete = theme::rect(
            layout.sites_btn_new.right + 8.0,
            list_btn_y,
            content_l + list_w - 10.0,
            list_btn_y + 32.0,
        );
        let site_row_top = page_top + 38.0;
        let site_row_h = 34.0f32;
        for (idx, slot) in layout.sites_rows.iter_mut().enumerate() {
            let rt = site_row_top + idx as f32 * (site_row_h + 2.0);
            if rt + site_row_h <= list_btn_y - 8.0 {
                *slot = theme::rect(content_l + 8.0, rt, content_l + list_w - 8.0, rt + site_row_h);
            }
        }

        let detail_l = (layout.sites_list_card.right + 14.0).min(content_r - 200.0);
        layout.sites_detail_card = theme::rect(detail_l, page_top, content_r, page_bottom);
        let detail_inner_l = detail_l + 16.0;
        let detail_inner_r = (content_r - 16.0).max(detail_inner_l + 160.0);
        let detail_inner_w = detail_inner_r - detail_inner_l;

        let tab_y = page_top + 12.0;
        let tab_w = ((detail_inner_w - 16.0) / 3.0).clamp(84.0, 168.0);
        for i in 0..3 {
            let tl = detail_inner_l + i as f32 * (tab_w + 8.0);
            layout.sites_tabs[i] = theme::rect(tl, tab_y, tl + tab_w, tab_y + 30.0);
        }

        let form_top = tab_y + 58.0;
        let col_gap = 12.0f32;
        let col1_w = ((detail_inner_w - col_gap) * 0.48).max(110.0);
        let col2_l = detail_inner_l + col1_w + col_gap;
        layout.site_field_name =
            theme::rect(detail_inner_l, form_top, detail_inner_l + col1_w, form_top + 30.0);
        layout.site_proto_btn =
            theme::rect(col2_l, form_top, detail_inner_r, form_top + 30.0);

        let r2_y = form_top + 54.0;
        let port_w = 88.0f32.min(detail_inner_w * 0.28);
        let host_r = (detail_inner_r - port_w - col_gap).max(detail_inner_l + 90.0);
        layout.site_field_host = theme::rect(detail_inner_l, r2_y, host_r, r2_y + 30.0);
        layout.site_field_port =
            theme::rect(host_r + col_gap, r2_y, detail_inner_r, r2_y + 30.0);

        let r3_y = r2_y + 54.0;
        let eye_w = 32.0f32;
        layout.site_field_user =
            theme::rect(detail_inner_l, r3_y, detail_inner_l + col1_w, r3_y + 30.0);
        layout.site_field_pass = theme::rect(
            col2_l,
            r3_y,
            (detail_inner_r - eye_w - 4.0).max(col2_l + 60.0),
            r3_y + 30.0,
        );
        layout.site_pass_eye =
            theme::rect(detail_inner_r - eye_w, r3_y, detail_inner_r, r3_y + 30.0);

        let r4_y = r3_y + 54.0;
        layout.site_field_path =
            theme::rect(detail_inner_l, r4_y, detail_inner_r, r4_y + 30.0);

        // Embedded SMB Discovery list panel occupies the open area between Protocol and Remote Path
        // whenever `UNC / Network Share` is selected (host/port/user/pass are hidden for UNC).
        let smb_top = (r2_y - 18.0).max(layout.site_field_name.bottom + 10.0);
        let smb_bot = (r4_y - 24.0).max(smb_top + 68.0);
        layout.site_smb_card = theme::rect(detail_inner_l, smb_top, detail_inner_r, smb_bot);
        layout.site_smb_rescan = theme::rect(
            (detail_inner_r - 92.0).max(detail_inner_l + 120.0),
            smb_top + 6.0,
            detail_inner_r - 8.0,
            smb_top + 30.0,
        );
        layout.site_smb_rows.clear();
        let mut sry = smb_top + 34.0;
        while sry + 24.0 <= smb_bot - 4.0 && layout.site_smb_rows.len() < 6 {
            layout.site_smb_rows.push(theme::rect(
                detail_inner_l + 8.0,
                sry,
                detail_inner_r - 8.0,
                sry + 24.0,
            ));
            sry += 26.0;
        }

        let r5_y = r4_y + 40.0;
        let chk_half = ((detail_inner_w - 12.0) * 0.5).max(120.0);
        layout.site_chk_passive =
            theme::rect(detail_inner_l, r5_y, detail_inner_l + chk_half, r5_y + 24.0);
        layout.site_chk_untrusted = theme::rect(
            detail_inner_l + chk_half + 12.0,
            r5_y,
            detail_inner_r,
            r5_y + 24.0,
        );
        layout.site_chk_anon =
            theme::rect(detail_inner_l, r5_y + 28.0, detail_inner_l + chk_half, r5_y + 52.0);
        layout.site_chk_unc_auth =
            theme::rect(detail_inner_l, r5_y, detail_inner_r, r5_y + 24.0);
        let unc_auth_y = r5_y + 44.0;
        layout.site_unc_field_user =
            theme::rect(detail_inner_l, unc_auth_y, detail_inner_l + col1_w, unc_auth_y + 30.0);
        layout.site_unc_field_pass = theme::rect(
            col2_l,
            unc_auth_y,
            (detail_inner_r - eye_w - 4.0).max(col2_l + 60.0),
            unc_auth_y + 30.0,
        );
        layout.site_unc_pass_eye =
            theme::rect(detail_inner_r - eye_w, unc_auth_y, detail_inner_r, unc_auth_y + 30.0);

        // Sub-tab 1: Security & Advanced options (full column widths prevent label truncation)
        layout.site_field_timeout =
            theme::rect(detail_inner_l, form_top, detail_inner_l + col1_w, form_top + 30.0);
        layout.site_btn_ip_ver =
            theme::rect(col2_l, form_top, detail_inner_r, form_top + 30.0);
        // Give the keep-alive checkbox extra horizontal room (~60% split) so CJK labels
        // ("定期傳送保持連接指令") never truncate with an ellipsis.
        let ka_chk_w = ((detail_inner_r - detail_inner_l - 12.0) * 0.60).max(col1_w);
        let ka_secs_l = (detail_inner_l + ka_chk_w + 12.0).min(detail_inner_r - 96.0);
        layout.site_chk_keepalive =
            theme::rect(detail_inner_l, r2_y + 3.0, ka_secs_l - 8.0, r2_y + 27.0);
        layout.site_field_keepalive_secs =
            theme::rect(ka_secs_l, r2_y, detail_inner_r, r2_y + 30.0);
        layout.site_btn_min_tls =
            theme::rect(detail_inner_l, r3_y, detail_inner_l + col1_w, r3_y + 30.0);
        layout.site_btn_max_tls =
            theme::rect(col2_l, r3_y, detail_inner_r, r3_y + 30.0);
        layout.site_chk_reuse_tls =
            theme::rect(detail_inner_l, r4_y - 12.0, detail_inner_r, r4_y + 12.0);
        layout.site_btn_host_key =
            theme::rect(detail_inner_l, r4_y + 34.0, detail_inner_r, r4_y + 64.0);
        layout.site_chk_known_hosts =
            theme::rect(detail_inner_l, r4_y + 72.0, detail_inner_r, r4_y + 96.0);

        // Sub-tab 2: Charset & Buffers
        layout.site_btn_charset =
            theme::rect(detail_inner_l, form_top, detail_inner_r, form_top + 30.0);
        layout.site_chk_cache_dir =
            theme::rect(detail_inner_l, r2_y - 14.0, detail_inner_r, r2_y + 10.0);
        layout.site_btn_xfer_mode =
            theme::rect(detail_inner_l, r3_y - 10.0, detail_inner_l + col1_w, r3_y + 20.0);
        layout.site_btn_buffer =
            theme::rect(col2_l, r3_y - 10.0, detail_inner_r, r3_y + 20.0);

        // Detail action footer (clamped inside `detail_inner_l..detail_inner_r` so it never
        // overflows onto the left-hand site list's Delete button).
        let act_y = (page_bottom - 44.0).max(r4_y + 40.0);
        let gap_btn = 8.0f32;
        let avail_act = (detail_inner_r - detail_inner_l - gap_btn * 2.0).max(120.0);
        let scale_act = (avail_act / (96.0 + 112.0 + 140.0)).min(1.0);
        let save_w = (96.0 * scale_act).max(52.0);
        let test_w = (112.0 * scale_act).max(58.0);
        let mount_w = (avail_act - save_w - test_w).min(140.0).max(64.0);
        layout.site_btn_mount =
            theme::rect(detail_inner_r - mount_w, act_y, detail_inner_r, act_y + 32.0);
        layout.site_btn_test = theme::rect(
            (layout.site_btn_mount.left - gap_btn - test_w).max(detail_inner_l),
            act_y,
            (layout.site_btn_mount.left - gap_btn).max(detail_inner_l),
            act_y + 32.0,
        );
        layout.site_btn_save = theme::rect(
            (layout.site_btn_test.left - gap_btn - save_w).max(detail_inner_l),
            act_y,
            (layout.site_btn_test.left - gap_btn).max(detail_inner_l),
            act_y + 32.0,
        );
        layout.site_recover_btn = theme::rect(
            (layout.site_btn_save.left - 148.0).max(detail_inner_l),
            act_y + 2.0,
            (layout.site_btn_save.left - 8.0).max(detail_inner_l),
            act_y + 30.0,
        );
        // Live mount-path suggestions dropdown anchored beneath `site_field_path`.
        let sug_t = layout.site_field_path.bottom + 4.0;
        let sug_w = theme::width(layout.site_field_path).max(260.0);
        let sug_row_h = 28.0f32;
        layout.site_suggest_popup = theme::rect(
            layout.site_field_path.left,
            sug_t,
            layout.site_field_path.left + sug_w,
            sug_t + 8.0 + sug_row_h * 7.0,
        );
        for i in 0..8 {
            let ry = sug_t + 4.0 + (i as f32) * sug_row_h;
            layout.site_suggest_rows[i] = theme::rect(
                layout.site_field_path.left + 4.0,
                ry,
                layout.site_field_path.left + sug_w - 4.0,
                ry + sug_row_h - 2.0,
            );
        }
        layout.site_autocorrect_undo_btn = theme::rect(
            (layout.site_field_path.right - 72.0).max(layout.site_field_path.left),
            layout.site_field_path.bottom + 2.0,
            layout.site_field_path.right,
            layout.site_field_path.bottom + 22.0,
        );

        // LAN Transfer workspace (`TAB_LAN_TRANSFER = 5`).
        layout.lan_status_banner =
            theme::rect(content_l, page_top, content_r, page_top + 48.0);
        let fw_w = measure_ui_text_width(crate::ui::i18n::t("lan.fw.fix"), 14.0, 148.0)
            .min((content_w * 0.34).max(120.0));
        let ref_w = measure_ui_text_width(crate::ui::i18n::t("lan.refresh_ip"), 14.0, 118.0)
            .min((content_w * 0.28).max(100.0));
        layout.lan_btn_fix_firewall = theme::rect(
            content_r - 12.0 - fw_w,
            page_top + 9.0,
            content_r - 12.0,
            page_top + 39.0,
        );
        layout.lan_btn_refresh_network = theme::rect(
            (layout.lan_btn_fix_firewall.left - 10.0 - ref_w).max(content_l + 160.0),
            page_top + 9.0,
            (layout.lan_btn_fix_firewall.left - 10.0).max(content_l + 160.0 + ref_w),
            page_top + 39.0,
        );
        let lan_body_top = layout.lan_status_banner.bottom + 10.0;
        layout.lan_offer_banner =
            theme::rect(content_l, lan_body_top, content_r, lan_body_top + 62.0);
        let mode_tpl = crate::ui::i18n::t("lan.mode_btn");
        let mode_btn_w = measure_ui_text_width(
            &mode_tpl.replace("{}", crate::ui::i18n::t("lan.mode.auto")),
            16.0,
            180.0,
        )
        .max(measure_ui_text_width(
            &mode_tpl.replace("{}", crate::ui::i18n::t("lan.mode.udp")),
            16.0,
            180.0,
        ))
        .max(measure_ui_text_width(
            &mode_tpl.replace("{}", crate::ui::i18n::t("lan.mode.tcp")),
            16.0,
            180.0,
        ))
        .min((content_w * 0.44).max(180.0));
        layout.lan_btn_mode_toggle = theme::rect(
            (content_r - 12.0 - mode_btn_w).max(content_l + 120.0),
            lan_body_top + 14.0,
            content_r - 12.0,
            lan_body_top + 48.0,
        );
        layout.lan_btn_offer_trust = theme::rect(
            content_r - 148.0,
            lan_body_top + 15.0,
            content_r - 12.0,
            lan_body_top + 47.0,
        );
        layout.lan_btn_offer_decline = theme::rect(
            layout.lan_btn_offer_trust.left - 86.0,
            lan_body_top + 15.0,
            layout.lan_btn_offer_trust.left - 8.0,
            lan_body_top + 47.0,
        );
        layout.lan_btn_offer_accept = theme::rect(
            layout.lan_btn_offer_decline.left - 86.0,
            lan_body_top + 15.0,
            layout.lan_btn_offer_decline.left - 8.0,
            lan_body_top + 47.0,
        );

        let lan_cols_top = lan_body_top + 70.0;
        let peers_w = (content_w * 0.36).clamp(210.0, 300.0);
        layout.lan_peers_card =
            theme::rect(content_l, lan_cols_top, content_l + peers_w, page_bottom);
        layout.lan_btn_refresh_peers = theme::rect(
            layout.lan_peers_card.right - 56.0,
            layout.lan_peers_card.top + 11.0,
            layout.lan_peers_card.right - 32.0,
            layout.lan_peers_card.top + 35.0,
        );
        layout.lan_btn_direct = theme::rect(content_l + 10., page_bottom - 46.,
            layout.lan_peers_card.right - 10., page_bottom - 10.);
        layout.lan_btn_hotspot = theme::rect(content_l + 10., page_bottom - 84.,
            layout.lan_peers_card.right - 10., page_bottom - 50.);
        let mobile_row_top = page_bottom - 122.0;
        let mobile_row_bot = page_bottom - 88.0;
        let mobile_inner_w = (layout.lan_peers_card.right - 10.0) - (content_l + 10.0);
        let qs_split = content_l + 10.0 + (mobile_inner_w * 0.56).max(96.0);
        layout.lan_btn_mobile_share = theme::rect(
            content_l + 10.0,
            mobile_row_top,
            (qs_split - 4.0).max(content_l + 50.0),
            mobile_row_bot,
        );
        layout.lan_btn_quick_save = theme::rect(
            qs_split + 2.0,
            mobile_row_top,
            layout.lan_peers_card.right - 10.0,
            mobile_row_bot,
        );
        let cloud_row_top = page_bottom - 160.0;
        let cloud_row_bot = page_bottom - 126.0;
        let cloud_split = content_l + 10.0 + (mobile_inner_w * 0.50).floor();
        layout.lan_btn_google_account = theme::rect(
            content_l + 10.0,
            cloud_row_top,
            (cloud_split - 3.0).max(content_l + 50.0),
            cloud_row_bot,
        );
        layout.lan_btn_quick_share_qr = theme::rect(
            cloud_split + 3.0,
            cloud_row_top,
            layout.lan_peers_card.right - 10.0,
            cloud_row_bot,
        );
        let peer_row_top = lan_cols_top + 38.0;
        let peer_row_h = 36.0f32;
        let peer_row_bottom = layout.lan_btn_google_account.top
            - if crate::p2p::wireless_available() { 6.0 } else { 44.0 };
        for (idx, slot) in layout.lan_peer_rows.iter_mut().enumerate() {
            let rt = peer_row_top + idx as f32 * (peer_row_h + 3.0);
            if rt + peer_row_h <= peer_row_bottom {
                *slot =
                    theme::rect(content_l + 10.0, rt, content_l + peers_w - 10.0, rt + peer_row_h);
            }
        }

        let send_l = (layout.lan_peers_card.right + 14.0).min(content_r - 220.0);
        layout.lan_send_card = theme::rect(send_l, lan_cols_top, content_r, page_bottom);
        let banner_h = 40.0f32;
        let banner_r = (content_r - 12.0).max(send_l + 180.0);
        let banner_l = (send_l + 12.0).min(banner_r - 160.0);
        let banner_b = page_bottom - 10.0;
        let banner_t = banner_b - banner_h;
        layout.lan_mobile_banner = theme::rect(banner_l, banner_t, banner_r, banner_b);
        layout.lan_mobile_banner_dismiss =
            theme::rect(banner_r - 32.0, banner_t + 6.0, banner_r - 6.0, banner_b - 6.0);
        let open_w = measure_text_width_at_px(
            crate::ui::i18n::t("lan.mobile.open_folder"),
            12.0,
            18.0,
            84.0,
        )
        .min(132.0);
        layout.lan_mobile_banner_open = theme::rect(
            (layout.lan_mobile_banner_dismiss.left - 6.0 - open_w).max(banner_l + 100.0),
            banner_t + 6.0,
            layout.lan_mobile_banner_dismiss.left - 6.0,
            banner_b - 6.0,
        );
        let send_in_l = send_l + 16.0;
        let send_in_r = (content_r - 16.0).max(send_in_l + 180.0);
        let send_w = (send_in_r - send_in_l).max(180.0);
        let tf = crate::ui::i18n::tf;
        let t = crate::ui::i18n::t;
        let lgap = 8.0f32;
        let btn_h = 34.0f32;

        // 1. Top Segmented Tabs: "Send Files" | "Receive by Share Code"
        let tab_y = lan_cols_top + 14.0;
        let tab_h = 36.0f32;
        layout.lan_tab_strip = theme::rect(send_in_l, tab_y, send_in_r, tab_y + tab_h);
        let tab_inner_l = send_in_l + 3.0;
        let tab_inner_r = send_in_r - 3.0;
        let tab_inner_w = (tab_inner_r - tab_inner_l - 4.0).max(120.0);
        let w_tab_send = measure_text_width_at_px(t("lan.tab.send"), 13.0, 14.0, 84.0);
        let w_tab_recv = measure_text_width_at_px(t("lan.tab.receive"), 13.0, 14.0, 108.0);
        let send_tab_w = if tab_inner_w >= w_tab_send + w_tab_recv {
            let half = (tab_inner_w * 0.5).floor();
            half.max(w_tab_send).min(tab_inner_w - w_tab_recv)
        } else {
            (tab_inner_w * (w_tab_send / (w_tab_send + w_tab_recv))).floor()
        };
        layout.lan_tab_send = theme::rect(
            tab_inner_l,
            tab_y + 3.0,
            tab_inner_l + send_tab_w,
            tab_y + tab_h - 3.0,
        );
        layout.lan_tab_receive = theme::rect(
            layout.lan_tab_send.right + 4.0,
            tab_y + 3.0,
            tab_inner_r,
            tab_y + tab_h - 3.0,
        );

        // 2. Top Toolbar (Send tab) — true flex-wrap with 13px font + 14px horizontal padding (zero clipping).
        let toolbar_y = layout.lan_tab_strip.bottom + 12.0;
        let w_add_files = measure_text_width_at_px(tf("fluent.empty.add_files"), 13.0, 14.0, 92.0)
            .min(send_w);
        let w_add_folder =
            measure_text_width_at_px(tf("fluent.empty.add_folder"), 13.0, 14.0, 104.0).min(send_w);
        let w_clear = measure_text_width_at_px(t("ui.clear"), 13.0, 14.0, 56.0).min(send_w);

        layout.lan_btn_add_files = theme::rect(
            send_in_l,
            toolbar_y,
            send_in_l + w_add_files,
            toolbar_y + btn_h,
        );
        let (af_x, af_y) = if layout.lan_btn_add_files.right + lgap + w_add_folder <= send_in_r {
            (layout.lan_btn_add_files.right + lgap, toolbar_y)
        } else {
            (send_in_l, toolbar_y + btn_h + lgap)
        };
        layout.lan_btn_add_folder = theme::rect(af_x, af_y, af_x + w_add_folder, af_y + btn_h);
        let (cl_x, cl_y) = if layout.lan_btn_add_folder.right + lgap + w_clear <= send_in_r {
            // Right-aligned Ghost button on the same row.
            (send_in_r - w_clear, af_y)
        } else {
            (send_in_l, af_y + btn_h + lgap)
        };
        layout.lan_btn_clear_files = theme::rect(cl_x, cl_y, cl_x + w_clear, cl_y + btn_h);
        let toolbar_bottom = layout.lan_btn_clear_files.bottom;

        // 3. Compact Bottom Destination Bar (`flex: 1` path + smaller 28px Open/Browse buttons).
        let dest_h = 28.0f32;
        let dest_btn_y = (page_bottom - 12.0 - dest_h).max(toolbar_bottom + 110.0);
        let pick_w = measure_text_width_at_px(tf("fluent.browse"), 12.0, 10.0, 56.0);
        let open_w = measure_text_width_at_px(t("lan.open_folder"), 12.0, 10.0, 74.0);
        layout.lan_btn_pick_dest =
            theme::rect(send_in_r - pick_w, dest_btn_y, send_in_r, dest_btn_y + dest_h);
        layout.lan_btn_open_dest = theme::rect(
            (layout.lan_btn_pick_dest.left - 6.0 - open_w).max(send_in_l + 60.0),
            dest_btn_y,
            (layout.lan_btn_pick_dest.left - 6.0).max(send_in_l + 60.0),
            dest_btn_y + dest_h,
        );
        layout.lan_dest_path_rect = theme::rect(
            send_in_l,
            dest_btn_y,
            (layout.lan_btn_open_dest.left - 10.0).max(send_in_l + 40.0),
            dest_btn_y + dest_h,
        );

        // 4. Progress bar strip above the destination row.
        layout.lan_progress_bar = theme::rect(
            send_in_l,
            (dest_btn_y - 14.0).max(toolbar_bottom + 94.0),
            send_in_r,
            (dest_btn_y - 8.0).max(toolbar_bottom + 100.0),
        );

        // 5. Primary CTA row (Send tab): `Send via LAN` (Primary) + `Generate Share Code (WAN)` (Secondary)
        //    using true flex-wrap so neither button ever shrinks or clips text.
        let cta_h = 34.0f32;
        let w_send = measure_text_width_at_px(t("lan.send_btn"), 13.0, 14.0, 104.0).min(send_w);
        let w_share = measure_text_width_at_px(t("lan.generate_share_code"), 13.0, 14.0, 132.0)
            .max(measure_text_width_at_px(t("lan.stop_share"), 13.0, 14.0, 112.0))
            .min(send_w);
        let w_show = measure_text_width_at_px(t("lan.show_share_code"), 13.0, 14.0, 108.0)
            .min(send_w);
        let cta_wraps = w_send + lgap + w_share > send_w;
        let show_fits_same_row = !cta_wraps && (w_send + lgap + w_share + lgap + w_show <= send_w);
        let cta_block_h = if cta_wraps { cta_h * 2.0 + lgap } else { cta_h };
        let cta_top = (layout.lan_progress_bar.top - 30.0 - cta_block_h)
            .max(toolbar_bottom + 76.0);
        layout.lan_btn_send = theme::rect(send_in_l, cta_top, send_in_l + w_send, cta_top + cta_h);
        if cta_wraps {
            let y2 = cta_top + cta_h + lgap;
            layout.lan_btn_share_code = theme::rect(send_in_l, y2, send_in_l + w_share, y2 + cta_h);
            let show_x = layout.lan_btn_share_code.right + lgap;
            layout.lan_btn_show_code = theme::rect(
                show_x,
                y2,
                (show_x + w_show).min(send_in_r),
                y2 + cta_h,
            );
        } else {
            let sx = layout.lan_btn_send.right + lgap;
            layout.lan_btn_share_code = theme::rect(sx, cta_top, sx + w_share, cta_top + cta_h);
            if show_fits_same_row {
                let show_x = layout.lan_btn_share_code.right + lgap;
                layout.lan_btn_show_code =
                    theme::rect(show_x, cta_top, show_x + w_show, cta_top + cta_h);
            } else {
                // Compact right-aligned pill on the same row when tight: shrink share button slightly.
                let stop_w = measure_text_width_at_px(t("lan.stop_share"), 13.0, 12.0, 96.0);
                let show_x = (sx + stop_w + lgap).min((send_in_r - w_show).max(sx));
                layout.lan_btn_show_code =
                    theme::rect(show_x, cta_top, (show_x + w_show).min(send_in_r), cta_top + cta_h);
            }
        }

        // 6. Central Dropzone / Queue Area (between top toolbar and primary action row).
        let drop_top = toolbar_bottom + 12.0;
        let drop_bottom = (cta_top - 12.0).max(drop_top);
        layout.lan_drop_area = theme::rect(send_in_l, drop_top, send_in_r, drop_bottom);

        // Reserve a separate action strip under the receive viewport.
        let recv_top = layout.lan_tab_strip.bottom + 14.0;
        let recv_bottom = layout.lan_progress_bar.top - 30.0;
        let width_needed = measure_text_width_at_px(tf("fluent.enter_share_code"), 13.0, 18.0, 142.0)
            .max(measure_text_width_at_px(t("share.stop_receive"), 13.0, 18.0, 142.0))
            .max(measure_text_width_at_px(t("lan.recv.send_back"), 13.0, 18.0, 142.0));
        let gap = 8.0;
        let side_by_side = send_w >= (2.0 * width_needed + gap).min(230.0);
        let button_h = if send_w >= 2.0 * width_needed + gap { 36.0 } else { 40.0 };
        let bottom = recv_bottom;
        let top = bottom - button_h;
        if side_by_side {
            let middle = (send_in_l + send_in_r) * 0.5;
            layout.lan_btn_recv_send_back =
                theme::rect(send_in_l, top, middle - gap * 0.5, bottom);
            layout.lan_btn_enter_code =
                theme::rect(middle + gap * 0.5, top, send_in_r, bottom);
        } else {
            layout.lan_btn_enter_code = theme::rect(send_in_l, top, send_in_r, bottom);
            layout.lan_btn_recv_send_back =
                theme::rect(send_in_l, top - gap - button_h, send_in_r, top - gap);
        }
        layout.lan_receive_list = theme::rect(
            send_in_l, recv_top, send_in_r, layout.lan_btn_recv_send_back.top - gap,
        );

        // Footer status strip (`footer_speed_pill` unified at 34px height to match `lan_btn_mode_toggle`).
        layout.footer_status = theme::rect(content_l, footer_top, content_r, height - 4.0);
        let pill_w = 136.0f32.min((content_w * 0.34).max(96.0));
        let pill_top = footer_top + 2.0;
        let pill_bottom = (pill_top + 34.0).min(height - 4.0).max(pill_top + 22.0);
        layout.footer_speed_pill = theme::rect(
            (content_r - pill_w).max(content_l),
            pill_top,
            content_r,
            pill_bottom,
        );
        layout.footer_right = layout.footer_speed_pill;
        let mini_bar_r = (content_l + 116.0).min(layout.footer_speed_pill.left - 190.0);
        if mini_bar_r > content_l + 40.0 {
            let cy = (footer_top + height - 6.0) * 0.5;
            layout.footer_mini_bar = theme::rect(content_l, cy - 3.0, mini_bar_r, cy + 3.0);
        } else {
            layout.footer_mini_bar = theme::EMPTY_RECT;
        }
        let pause_r = (layout.footer_speed_pill.left - 10.0).min(content_l + 480.0);
        if pause_r >= content_l + 220.0 {
            let pause_w = measure_ui_text_width(crate::ui::i18n::tf("footer.pause"), 10.0, 62.0)
                .max(measure_ui_text_width(crate::ui::i18n::tf("footer.resume"), 10.0, 62.0));
            layout.footer_mini_pause = theme::rect(
                pause_r - pause_w,
                footer_top + 2.0,
                pause_r,
                (height - 8.0).max(footer_top + 22.0),
            );
        } else {
            layout.footer_mini_pause = theme::EMPTY_RECT;
        }
        layout.footer_left = theme::rect(
            content_l,
            footer_top,
            (content_l + 500.0).min(layout.footer_speed_pill.left - 10.0),
            height - 6.0,
        );
        layout.footer_center = theme::rect(
            layout.footer_left.right + 8.0,
            footer_top,
            (layout.footer_speed_pill.left - 10.0).max(layout.footer_left.right + 8.0),
            height - 6.0,
        );

        // Startup screen (design: 2480x1720 @2x ⇒ 1240x860 DIP).
        layout.startup_title = theme::rect((width - 420.0) * 0.5, height * 0.5 - 118.0, (width + 420.0) * 0.5, height * 0.5 - 46.0);
        layout.startup_subtitle = theme::rect((width - 520.0) * 0.5, height * 0.5 - 42.0, (width + 520.0) * 0.5, height * 0.5 - 14.0);
        layout.startup_spinner = theme::rect((width - 56.0) * 0.5, height * 0.5 + 18.0, (width + 56.0) * 0.5, height * 0.5 + 74.0);
        layout.startup_status = theme::rect((width - 420.0) * 0.5, height * 0.5 + 92.0, (width + 420.0) * 0.5, height * 0.5 + 118.0);

        // Virtualization: `visibleRows = floor(listBody.h / rowHeight)`, at least one.
        let visible = (theme::height(layout.list_body) / theme::K_ROW_HEIGHT).floor() as i32;
        layout.visible_rows = visible.max(1);
        layout.rail_scroll_offset = 0.0;
        layout
    }

    /// Reorders the File Explorer's Name (`0`), Size (`1`), and Modified (`2`) columns left-to-right
    /// according to `order`, preserving each column's width and keeping `col_check` pinned on the left.
    pub fn apply_browser_column_order(&mut self, order: [u8; 3]) {
        let valid = order.contains(&0) && order.contains(&1) && order.contains(&2);
        let ord = if valid { order } else { [0, 1, 2] };
        if ord == [0, 1, 2] {
            return;
        }
        for pl in &mut self.browser_panes {
            if theme::is_empty(pl.col_name) || theme::is_empty(pl.col_size) {
                continue;
            }
            let top = pl.col_name.top;
            let bottom = pl.col_name.bottom;
            let start_x = pl.col_check.right + 2.0;
            let w_name = theme::width(pl.col_name);
            let w_size = theme::width(pl.col_size);
            let has_mod = !theme::is_empty(pl.col_modified);
            let w_mod = if has_mod { theme::width(pl.col_modified) } else { 0.0 };
            let mut cursor = start_x;
            for col in ord {
                match col {
                    0 => {
                        pl.col_name = theme::rect(cursor, top, cursor + w_name, bottom);
                        cursor += w_name + 4.0;
                    }
                    1 => {
                        pl.col_size = theme::rect(cursor, top, cursor + w_size, bottom);
                        cursor += w_size + 6.0;
                    }
                    2 if has_mod => {
                        pl.col_modified = theme::rect(cursor, top, cursor + w_mod, bottom);
                        cursor += w_mod + 6.0;
                    }
                    _ => {}
                }
            }
        }
        self.browser_col_name = self.browser_panes[0].col_name;
        self.browser_col_size = self.browser_panes[0].col_size;
        self.browser_col_modified = self.browser_panes[0].col_modified;
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn lan_receive_list_and_actions_are_separate_at_compact_and_wide_sizes() {
        for (width, height, dpi) in [(800.0, 540.0, 96), (980.0, 650.0, 144), (1280.0, 760.0, 192)] {
            let layout = super::Layout::compute(width, height, dpi);
            assert!(layout.lan_receive_list.top < layout.lan_receive_list.bottom);
            let reply = layout.lan_btn_recv_send_back;
            let stop = layout.lan_btn_enter_code;
            assert!(layout.lan_receive_list.bottom <= reply.top.min(stop.top));
            assert!(reply.right <= stop.left || reply.bottom <= stop.top);
            assert!(stop.bottom < layout.lan_progress_bar.top);
        }
    }

    use super::*;

    /// Builds the `x,y,w,h` rectangle notation used by contract 4.2/4.5.
    fn xywh(x: f32, y: f32, w: f32, h: f32) -> D2D_RECT_F {
        theme::rect(x, y, x + w, y + h)
    }

    /// Builds a `left,top,right,bottom` band (used for the column table).
    fn band(left: f32, top: f32, right: f32, bottom: f32) -> D2D_RECT_F {
        theme::rect(left, top, right, bottom)
    }

    #[track_caller]
    fn check(actual: D2D_RECT_F, expected: D2D_RECT_F, label: &str) {
        let equal = (actual.left - expected.left).abs() < 0.01
            && (actual.top - expected.top).abs() < 0.01
            && (actual.right - expected.right).abs() < 0.01
            && (actual.bottom - expected.bottom).abs() < 0.01;
        assert!(
            equal,
            "{label}: got {actual:?} ({},{} {}x{}), want {expected:?} ({},{} {}x{})",
            actual.left,
            actual.top,
            theme::width(actual),
            theme::height(actual),
            expected.left,
            expected.top,
            theme::width(expected),
            theme::height(expected),
        );
    }

    #[test]
    fn regular_layout_880x620_matches_contract_4_2() {
        let layout = Layout::compute(880.0, 620.0, 96);
        assert!(!layout.compact);
        assert!(!layout.tight);
        assert_eq!(layout.dpi, 96);
        assert_eq!(layout.row_height, 32.0);

        check(layout.client, xywh(0.0, 0.0, 880.0, 620.0), "client");
        check(
            layout.command_row,
            xywh(24.0, 16.0, 832.0, 44.0),
            "commandRow",
        );
        check(
            layout.source_row,
            xywh(24.0, 68.0, 832.0, 56.0),
            "source row",
        );
        check(
            layout.destination_row,
            xywh(24.0, 128.0, 832.0, 40.0),
            "destination row",
        );
        check(
            layout.list_frame,
            xywh(24.0, 176.0, 520.0, 316.0),
            "list frame",
        );
        check(
            layout.list_header,
            xywh(24.0, 176.0, 520.0, 36.0),
            "list header",
        );
        check(
            layout.list_body,
            xywh(24.0, 212.0, 520.0, 280.0),
            "list body",
        );
        check(
            layout.options_rail,
            xywh(568.0, 176.0, 288.0, 316.0),
            "options rail",
        );
        check(
            layout.rail_transfer,
            xywh(568.0, 176.0, 288.0, 128.0),
            "Transfer group",
        );
        check(
            layout.rail_options,
            xywh(568.0, 312.0, 288.0, 104.0),
            "Copy options group",
        );
        check(
            layout.rail_performance,
            xywh(568.0, 424.0, 288.0, 68.0),
            "Performance group",
        );
        check(
            layout.action_strip,
            xywh(0.0, 500.0, 880.0, 104.0),
            "action strip",
        );
        check(layout.action_copy, xywh(604.0, 534.0, 132.0, 36.0), "Copy");
        check(layout.action_move, xywh(744.0, 534.0, 112.0, 36.0), "Move");
        check(
            layout.action_pause,
            xywh(640.0, 534.0, 112.0, 36.0),
            "Pause",
        );
        check(
            layout.action_resume,
            xywh(640.0, 534.0, 112.0, 36.0),
            "Resume",
        );
        check(
            layout.action_cancel,
            xywh(760.0, 534.0, 96.0, 36.0),
            "Cancel",
        );

        // Exact field/command rects.
        check(layout.add_files, xywh(24.0, 22.0, 128.0, 32.0), "Add Files");
        check(
            layout.add_folder,
            xywh(160.0, 22.0, 128.0, 32.0),
            "Add Folder",
        );
        check(
            layout.remove_button,
            xywh(296.0, 22.0, 96.0, 32.0),
            "Remove",
        );
        check(layout.clear_button, xywh(400.0, 22.0, 80.0, 32.0), "Clear");
        check(
            layout.source_label,
            xywh(24.0, 68.0, 96.0, 56.0),
            "Source label",
        );
        check(
            layout.source_field,
            xywh(132.0, 68.0, 620.0, 56.0),
            "Source field",
        );
        check(
            layout.swap_button,
            xywh(760.0, 68.0, 96.0, 56.0),
            "Swap button",
        );
        check(
            layout.destination_label,
            xywh(24.0, 128.0, 96.0, 40.0),
            "Destination label",
        );
        check(
            layout.destination_field,
            xywh(132.0, 128.0, 620.0, 40.0),
            "Destination field",
        );
        check(
            layout.browse_button,
            xywh(760.0, 128.0, 96.0, 40.0),
            "Browse",
        );
        check(
            layout.progress_track,
            xywh(24.0, 520.0, 452.0, 8.0),
            "progress track",
        );
        check(
            layout.progress_percent,
            xywh(488.0, 514.0, 44.0, 16.0),
            "progress percent",
        );
        check(
            layout.state_text,
            xywh(24.0, 536.0, 508.0, 24.0),
            "state text",
        );
        check(
            layout.detail_text,
            xywh(24.0, 562.0, 508.0, 18.0),
            "detail text",
        );

        // Column rects (contract 4.2 at list width 520).
        let header = (176.0, 212.0);
        check(
            layout.list_header_name,
            band(36.0, header.0, 260.0, header.1),
            "Name column",
        );
        check(
            layout.list_header_size,
            band(268.0, header.0, 340.0, header.1),
            "Size column",
        );
        check(
            layout.list_header_state,
            band(348.0, header.0, 428.0, header.1),
            "State column",
        );
        check(
            layout.list_header_progress,
            band(436.0, header.0, 532.0, header.1),
            "Progress column",
        );

        // Rail internals (contract 3.9 at rail width 288).
        check(
            layout.rail_mode,
            xywh(576.0, 204.0, 200.0, 32.0),
            "mode segmented",
        );
        check(
            layout.rail_policy,
            xywh(576.0, 264.0, 272.0, 32.0),
            "policy segmented",
        );
        check(
            layout.rail_verify,
            xywh(576.0, 340.0, 132.0, 32.0),
            "Verify checkbox",
        );
        check(
            layout.rail_timestamps,
            xywh(716.0, 340.0, 132.0, 32.0),
            "Timestamps checkbox",
        );
        check(
            layout.rail_attributes,
            xywh(576.0, 376.0, 132.0, 32.0),
            "Attributes checkbox",
        );
        check(
            layout.rail_acl,
            xywh(716.0, 376.0, 132.0, 32.0),
            "ACL checkbox",
        );
        check(
            layout.rail_workers,
            xywh(576.0, 452.0, 128.0, 32.0),
            "workers stepper",
        );
        check(
            layout.rail_workers_minus,
            xywh(576.0, 452.0, 32.0, 32.0),
            "workers minus",
        );
        check(
            layout.rail_workers_value,
            xywh(608.0, 452.0, 64.0, 32.0),
            "workers value",
        );
        check(
            layout.rail_workers_plus,
            xywh(672.0, 452.0, 32.0, 32.0),
            "workers plus",
        );

        // Empty state (contract 3.8/4.2 formula).
        check(layout.empty_state, layout.list_body, "empty state area");
        check(
            layout.empty_title,
            xywh(104.0, 272.0, 360.0, 28.0),
            "empty title",
        );
        check(
            layout.empty_body,
            xywh(104.0, 304.0, 360.0, 44.0),
            "empty body",
        );
        check(
            layout.empty_add_files,
            xywh(148.0, 356.0, 128.0, 32.0),
            "empty Add Files",
        );
        check(
            layout.empty_add_folder,
            xywh(292.0, 356.0, 128.0, 32.0),
            "empty Add Folder",
        );

        assert_eq!(layout.list_header_height, 36.0);
        assert_eq!(layout.rail_width, 288.0);
        assert_eq!(layout.status_height, 104.0);
        assert_eq!(layout.action_cluster_width, 300.0);
        assert_eq!(layout.rail_scroll_offset, 0.0);
        assert_eq!(layout.visible_rows, 8);
        // Body height is H-304 at regular sizes (contract 4.2).
        assert_eq!(theme::height(layout.list_frame), 620.0 - 304.0);
        // Legacy fields are not populated by the new layout (contract 9.2).
        assert!(rect_is_empty(&layout.toolbar));
        assert!(rect_is_empty(&layout.destination_box));
        assert!(rect_is_empty(&layout.advanced_panel));
        assert!(rect_is_empty(&layout.copy_button));
    }

    #[test]
    fn regular_layout_1120x760_matches_contract_4_2() {
        let layout = Layout::compute(1120.0, 760.0, 96);
        assert!(!layout.compact);
        assert!(!layout.tight);

        check(
            layout.command_row,
            xywh(24.0, 16.0, 1072.0, 44.0),
            "commandRow",
        );
        check(
            layout.source_row,
            xywh(24.0, 68.0, 1072.0, 56.0),
            "source row",
        );
        check(
            layout.destination_row,
            xywh(24.0, 128.0, 1072.0, 40.0),
            "destination row",
        );
        check(
            layout.list_frame,
            xywh(24.0, 176.0, 728.0, 456.0),
            "list frame",
        );
        check(
            layout.list_header,
            xywh(24.0, 176.0, 728.0, 36.0),
            "list header",
        );
        check(
            layout.list_body,
            xywh(24.0, 212.0, 728.0, 420.0),
            "list body",
        );
        check(
            layout.options_rail,
            xywh(776.0, 176.0, 320.0, 456.0),
            "options rail",
        );
        check(
            layout.rail_transfer,
            xywh(776.0, 176.0, 320.0, 128.0),
            "Transfer group",
        );
        check(
            layout.rail_options,
            xywh(776.0, 312.0, 320.0, 104.0),
            "Copy options group",
        );
        check(
            layout.rail_performance,
            xywh(776.0, 424.0, 320.0, 68.0),
            "Performance group",
        );
        check(
            layout.action_strip,
            xywh(0.0, 640.0, 1120.0, 104.0),
            "action strip",
        );
        check(layout.action_copy, xywh(844.0, 674.0, 132.0, 36.0), "Copy");
        check(layout.action_move, xywh(984.0, 674.0, 112.0, 36.0), "Move");
        check(
            layout.action_pause,
            xywh(880.0, 674.0, 112.0, 36.0),
            "Pause",
        );
        check(
            layout.action_resume,
            xywh(880.0, 674.0, 112.0, 36.0),
            "Resume",
        );
        check(
            layout.action_cancel,
            xywh(1000.0, 674.0, 96.0, 36.0),
            "Cancel",
        );

        check(layout.add_files, xywh(24.0, 22.0, 128.0, 32.0), "Add Files");
        check(
            layout.add_folder,
            xywh(160.0, 22.0, 128.0, 32.0),
            "Add Folder",
        );
        check(
            layout.remove_button,
            xywh(296.0, 22.0, 96.0, 32.0),
            "Remove",
        );
        check(layout.clear_button, xywh(400.0, 22.0, 80.0, 32.0), "Clear");
        check(
            layout.source_label,
            xywh(24.0, 68.0, 96.0, 56.0),
            "Source label",
        );
        check(
            layout.source_field,
            xywh(132.0, 68.0, 860.0, 56.0),
            "Source field",
        );
        check(
            layout.swap_button,
            xywh(1000.0, 68.0, 96.0, 56.0),
            "Swap button",
        );
        check(
            layout.destination_label,
            xywh(24.0, 128.0, 96.0, 40.0),
            "Destination label",
        );
        check(
            layout.destination_field,
            xywh(132.0, 128.0, 860.0, 40.0),
            "Destination field",
        );
        check(
            layout.browse_button,
            xywh(1000.0, 128.0, 96.0, 40.0),
            "Browse",
        );
        check(
            layout.progress_track,
            xywh(24.0, 660.0, 692.0, 8.0),
            "progress track",
        );
        check(
            layout.progress_percent,
            xywh(728.0, 654.0, 44.0, 16.0),
            "progress percent",
        );
        check(
            layout.state_text,
            xywh(24.0, 676.0, 748.0, 24.0),
            "state text",
        );
        check(
            layout.detail_text,
            xywh(24.0, 702.0, 748.0, 18.0),
            "detail text",
        );

        // Column rects (contract 4.2 at list width 728: wide column set).
        let header = (176.0, 212.0);
        check(
            layout.list_header_name,
            band(36.0, header.0, 400.0, header.1),
            "Name column",
        );
        check(
            layout.list_header_size,
            band(412.0, header.0, 500.0, header.1),
            "Size column",
        );
        check(
            layout.list_header_state,
            band(512.0, header.0, 608.0, header.1),
            "State column",
        );
        check(
            layout.list_header_progress,
            band(620.0, header.0, 740.0, header.1),
            "Progress column",
        );

        // Rail internals at rail width 320 (colW = 148).
        check(
            layout.rail_mode,
            xywh(784.0, 204.0, 200.0, 32.0),
            "mode segmented",
        );
        check(
            layout.rail_policy,
            xywh(784.0, 264.0, 304.0, 32.0),
            "policy segmented",
        );
        check(
            layout.rail_verify,
            xywh(784.0, 340.0, 148.0, 32.0),
            "Verify checkbox",
        );
        check(
            layout.rail_timestamps,
            xywh(940.0, 340.0, 148.0, 32.0),
            "Timestamps checkbox",
        );
        check(
            layout.rail_attributes,
            xywh(784.0, 376.0, 148.0, 32.0),
            "Attributes checkbox",
        );
        check(
            layout.rail_acl,
            xywh(940.0, 376.0, 148.0, 32.0),
            "ACL checkbox",
        );
        check(
            layout.rail_workers,
            xywh(784.0, 452.0, 128.0, 32.0),
            "workers stepper",
        );
        check(
            layout.rail_workers_minus,
            xywh(784.0, 452.0, 32.0, 32.0),
            "workers minus",
        );
        check(
            layout.rail_workers_value,
            xywh(816.0, 452.0, 64.0, 32.0),
            "workers value",
        );
        check(
            layout.rail_workers_plus,
            xywh(880.0, 452.0, 32.0, 32.0),
            "workers plus",
        );

        // Empty state at the 1120 center x (24 + 728/2 = 388).
        check(
            layout.empty_title,
            xywh(208.0, 342.0, 360.0, 28.0),
            "empty title",
        );
        check(
            layout.empty_body,
            xywh(208.0, 374.0, 360.0, 44.0),
            "empty body",
        );
        check(
            layout.empty_add_files,
            xywh(252.0, 426.0, 128.0, 32.0),
            "empty Add Files",
        );
        check(
            layout.empty_add_folder,
            xywh(396.0, 426.0, 128.0, 32.0),
            "empty Add Folder",
        );

        assert_eq!(layout.rail_width, 320.0);
        assert_eq!(layout.visible_rows, 13);
        assert_eq!(theme::height(layout.list_frame), 760.0 - 304.0);
    }

    #[test]
    fn compact_layout_720x450_matches_contract_4_5() {
        let layout = Layout::compute(720.0, 450.0, 96);
        assert!(layout.compact);
        assert!(!layout.tight);

        check(
            layout.command_row,
            xywh(12.0, 8.0, 696.0, 40.0),
            "commandRow",
        );
        check(layout.add_files, xywh(12.0, 12.0, 112.0, 32.0), "Add Files");
        check(
            layout.add_folder,
            xywh(132.0, 12.0, 112.0, 32.0),
            "Add Folder",
        );
        check(
            layout.remove_button,
            xywh(252.0, 12.0, 80.0, 32.0),
            "Remove",
        );
        check(layout.clear_button, xywh(340.0, 12.0, 64.0, 32.0), "Clear");
        check(
            layout.source_row,
            xywh(12.0, 56.0, 696.0, 44.0),
            "source row",
        );
        check(
            layout.source_label,
            xywh(12.0, 56.0, 96.0, 44.0),
            "source label",
        );
        check(
            layout.source_field,
            xywh(120.0, 56.0, 484.0, 44.0),
            "source field",
        );
        check(
            layout.swap_button,
            xywh(612.0, 56.0, 96.0, 44.0),
            "swap button",
        );
        check(
            layout.destination_row,
            xywh(12.0, 104.0, 696.0, 36.0),
            "destination row",
        );
        check(
            layout.destination_label,
            xywh(12.0, 104.0, 96.0, 36.0),
            "destination label",
        );
        check(
            layout.destination_field,
            xywh(120.0, 104.0, 484.0, 36.0),
            "destination field",
        );
        check(
            layout.browse_button,
            xywh(612.0, 104.0, 96.0, 36.0),
            "Browse",
        );
        check(
            layout.list_frame,
            xywh(12.0, 148.0, 448.0, 198.0),
            "list frame",
        );
        check(
            layout.list_header,
            xywh(12.0, 148.0, 448.0, 32.0),
            "list header",
        );
        check(
            layout.list_body,
            xywh(12.0, 180.0, 448.0, 166.0),
            "list body",
        );
        check(
            layout.options_rail,
            xywh(472.0, 148.0, 236.0, 198.0),
            "options rail",
        );
        check(
            layout.action_strip,
            xywh(0.0, 354.0, 720.0, 88.0),
            "action strip",
        );
        check(
            layout.progress_track,
            xywh(12.0, 368.0, 396.0, 6.0),
            "progress track",
        );
        check(
            layout.progress_percent,
            xywh(420.0, 362.0, 44.0, 16.0),
            "progress percent",
        );
        check(
            layout.state_text,
            xywh(12.0, 378.0, 452.0, 20.0),
            "state text",
        );
        check(
            layout.detail_text,
            xywh(12.0, 400.0, 452.0, 16.0),
            "detail text",
        );
        check(layout.action_copy, xywh(500.0, 382.0, 104.0, 32.0), "Copy");
        check(layout.action_move, xywh(612.0, 382.0, 96.0, 32.0), "Move");
        check(layout.action_pause, xywh(524.0, 382.0, 96.0, 32.0), "Pause");
        check(
            layout.action_resume,
            xywh(524.0, 382.0, 96.0, 32.0),
            "Resume",
        );
        check(
            layout.action_cancel,
            xywh(628.0, 382.0, 80.0, 32.0),
            "Cancel",
        );

        // Compact column set (contract 4.5): Name 124, Size 64, State 72, Progress 72, gaps 4.
        let header = (148.0, 180.0);
        check(
            layout.list_header_name,
            band(24.0, header.0, 228.0, header.1),
            "Name column",
        );
        check(
            layout.list_header_size,
            band(232.0, header.0, 296.0, header.1),
            "Size column",
        );
        check(
            layout.list_header_state,
            band(300.0, header.0, 372.0, header.1),
            "State column",
        );
        check(
            layout.list_header_progress,
            band(376.0, header.0, 448.0, header.1),
            "Progress column",
        );

        assert_eq!(layout.list_header_height, 32.0);
        assert_eq!(layout.rail_width, 236.0);
        assert_eq!(layout.status_height, 88.0);
        assert_eq!(layout.visible_rows, 5);
        // Compact body height is H-252 (contract 4.5).
        assert_eq!(theme::height(layout.list_frame), 450.0 - 252.0);
        // The command row is narrower than the 736-DIP summary minimum, so the summary is hidden.
        assert!(theme::width(layout.command_row) < theme::K_COMMAND_ROW_SUMMARY_MIN_WIDTH);
    }

    #[test]
    fn tight_layout_640x360_matches_contract_4_5() {
        let layout = Layout::compute(640.0, 360.0, 96);
        assert!(layout.compact);
        assert!(layout.tight);

        check(
            layout.command_row,
            xywh(12.0, 8.0, 616.0, 40.0),
            "commandRow",
        );
        check(
            layout.source_row,
            xywh(12.0, 56.0, 616.0, 44.0),
            "source row",
        );
        check(
            layout.destination_row,
            xywh(12.0, 104.0, 616.0, 36.0),
            "destination row",
        );
        check(
            layout.list_frame,
            xywh(12.0, 148.0, 368.0, 108.0),
            "list frame",
        );
        check(
            layout.list_header,
            xywh(12.0, 148.0, 368.0, 32.0),
            "list header",
        );
        check(
            layout.list_body,
            xywh(12.0, 180.0, 368.0, 76.0),
            "list body",
        );
        check(
            layout.options_rail,
            xywh(392.0, 148.0, 236.0, 108.0),
            "options rail",
        );
        check(
            layout.action_strip,
            xywh(0.0, 264.0, 640.0, 88.0),
            "action strip",
        );
        check(
            layout.progress_track,
            xywh(12.0, 278.0, 316.0, 6.0),
            "progress track",
        );
        check(
            layout.progress_percent,
            xywh(340.0, 272.0, 44.0, 16.0),
            "progress percent",
        );
        check(
            layout.state_text,
            xywh(12.0, 288.0, 372.0, 20.0),
            "state text",
        );
        check(
            layout.detail_text,
            xywh(12.0, 310.0, 372.0, 16.0),
            "detail text",
        );
        check(layout.action_copy, xywh(420.0, 292.0, 104.0, 32.0), "Copy");
        check(layout.action_move, xywh(532.0, 292.0, 96.0, 32.0), "Move");
        check(layout.action_pause, xywh(444.0, 292.0, 96.0, 32.0), "Pause");
        check(
            layout.action_cancel,
            xywh(548.0, 292.0, 80.0, 32.0),
            "Cancel",
        );

        let header = (148.0, 180.0);
        check(
            layout.list_header_name,
            band(24.0, header.0, 148.0, header.1),
            "Name column",
        );
        check(
            layout.list_header_size,
            band(152.0, header.0, 216.0, header.1),
            "Size column",
        );
        check(
            layout.list_header_state,
            band(220.0, header.0, 292.0, header.1),
            "State column",
        );
        check(
            layout.list_header_progress,
            band(296.0, header.0, 368.0, header.1),
            "Progress column",
        );

        assert_eq!(layout.visible_rows, 2);
        assert_eq!(theme::height(layout.list_frame), 360.0 - 252.0);
        // Primary actions and the status strip stay pinned inside the client (contract 4.5).
        assert!(layout.action_strip.bottom <= layout.client.bottom);
        assert!(layout.action_cancel.right <= layout.client.right);
        assert!(layout.action_copy.bottom <= layout.action_strip.bottom);
    }

    #[test]
    fn breakpoints_choose_regular_compact_and_tight() {
        assert!(!Layout::compute(880.0, 620.0, 96).compact);
        assert!(Layout::compute(879.0, 620.0, 96).compact);
        assert!(Layout::compute(880.0, 619.0, 96).compact);
        assert!(!Layout::compute(640.0, 400.0, 96).tight);
        assert!(Layout::compute(639.0, 400.0, 96).tight);
        assert!(Layout::compute(640.0, 399.0, 96).tight);

        // Rail width: 288 below 1040, 320 at/above it, 236 in compact (contract 4.2/4.5).
        let narrow = Layout::compute(1039.0, 620.0, 96);
        assert_eq!(narrow.rail_width, 288.0);
        assert_eq!(narrow.options_rail.left, 24.0 + (1039.0 - 48.0) - 288.0);
        let wide = Layout::compute(1040.0, 620.0, 96);
        assert_eq!(wide.rail_width, 320.0);
        assert_eq!(wide.options_rail.left, 24.0 + (1040.0 - 48.0) - 320.0);
        assert_eq!(Layout::compute(720.0, 450.0, 96).rail_width, 236.0);

        // Regular body height is H-304 at every regular size; compact is H-252.
        for (width, height) in [(880.0, 620.0), (1120.0, 760.0), (1440.0, 900.0)] {
            let layout = Layout::compute(width, height, 96);
            assert_eq!(
                theme::height(layout.list_frame),
                height - 304.0,
                "{width}x{height}"
            );
        }
        for (width, height) in [(720.0, 450.0), (640.0, 360.0), (720.0, 420.0)] {
            let layout = Layout::compute(width, height, 96);
            assert_eq!(
                theme::height(layout.list_frame),
                height - 252.0,
                "{width}x{height}"
            );
        }
    }

    #[test]
    fn work_area_clamping_matches_contract_4_4_and_4_5() {
        // Work area at least 880x620 keeps the design minimum.
        assert_eq!(minimum_client_size(1920.0, 1040.0), (880.0, 620.0));
        assert_eq!(minimum_client_size(1440.0, 900.0), (880.0, 620.0));
        assert_eq!(minimum_client_size(880.0, 620.0), (880.0, 620.0));
        // 1280x720 DIP (1440x900 at 125%) keeps the regular minimum.
        assert_eq!(minimum_client_size(1280.0, 720.0), (880.0, 620.0));
        // Work-area-aware minimum: min(work, max(tight, work - 80)).
        assert_eq!(minimum_client_size(720.0, 450.0), (640.0, 400.0));
        assert_eq!(minimum_client_size(960.0, 600.0), (880.0, 520.0));
        assert_eq!(minimum_client_size(600.0, 300.0), (600.0, 300.0));

        // Default 1120x760 opens only when the work area can host it.
        assert_eq!(initial_client_size(1920.0, 1040.0), (1120.0, 760.0));
        assert_eq!(initial_client_size(1440.0, 900.0), (1120.0, 760.0));
        assert_eq!(initial_client_size(1152.0, 720.0), (1120.0, 720.0));
        assert_eq!(initial_client_size(960.0, 600.0), (960.0, 600.0));
        assert_eq!(initial_client_size(720.0, 450.0), (720.0, 450.0));
        assert_eq!(
            clamp_client_size(1120.0, 760.0, 800.0, 700.0),
            (800.0, 700.0)
        );

        // A clamped initial size never exceeds the work area and still produces a valid layout.
        for (work_width, work_height) in [(1920.0, 1040.0), (1152.0, 720.0), (720.0, 450.0)] {
            let (width, height) = initial_client_size(work_width, work_height);
            assert!(width <= work_width && height <= work_height);
            let layout = Layout::compute(width, height, 96);
            assert!(layout.action_strip.bottom <= height);
            assert!(layout.options_rail.right <= width);
        }
    }

    #[test]
    fn row_geometry_matches_drawing_and_hit_testing() {
        let layout = Layout::compute(880.0, 620.0, 96);
        assert_eq!(*list_body_of(&layout), layout.list_body);

        // First row at 880: list body 24,212,520x280 with the shared 1-DIP inset.
        check(
            list_row_rect(&layout, 0),
            band(25.0, 213.0, 543.0, 245.0),
            "first row",
        );
        check(
            list_row_rect(&layout, 7),
            band(25.0, 437.0, 543.0, 469.0),
            "last visible row",
        );

        for row in 0..layout.visible_rows {
            let rect = list_row_rect(&layout, row);
            let center = (rect.top + rect.bottom) * 0.5;
            assert_eq!(
                list_row_from_y(&layout, center, 0),
                row,
                "row {row} round trip"
            );
            assert_eq!(
                list_row_from_y(&layout, center, 10),
                10 + row,
                "row {row} with scroll"
            );
        }
        // Outside the list content: above the top inset, below the bottom inset.
        assert_eq!(list_row_from_y(&layout, 212.5, 0), -1);
        assert_eq!(list_row_from_y(&layout, 491.0, 0), -1);
        assert_eq!(
            list_row_from_y(&layout, 213.0, 0),
            0,
            "the first DIP row is row 0"
        );

        // Legacy fallback: an empty list_body falls back to list_frame (contract 9.2).
        let legacy = Layout {
            list_frame: band(10.0, 20.0, 210.0, 220.0),
            ..Layout::default()
        };
        assert_eq!(*list_body_of(&legacy), legacy.list_frame);
        check(
            list_row_rect(&legacy, 2),
            band(
                11.0,
                20.0 + 1.0 + 2.0 * legacy.row_height,
                209.0,
                20.0 + 1.0 + 3.0 * legacy.row_height,
            ),
            "legacy row",
        );
    }

    #[test]
    fn dpi_is_stored_but_never_changes_dip_geometry() {
        let at_96 = Layout::compute(1120.0, 760.0, 96);
        for dpi in [120, 144, 192] {
            let scaled = Layout::compute(1120.0, 760.0, dpi);
            assert_eq!(scaled.dpi, dpi);
            assert_eq!(
                scaled,
                Layout {
                    dpi,
                    ..at_96.clone()
                }
            );
        }
        // A zero DPI is normalized to 96 (contract 4.4 fallback).
        assert_eq!(Layout::compute(1120.0, 760.0, 0).dpi, 96);
        // Degenerate client sizes never produce negative/empty geometry.
        let tiny = Layout::compute(1.0, 1.0, 96);
        assert!(theme::width(tiny.list_frame) >= 1.0);
        assert!(theme::height(tiny.list_frame) >= 1.0);
        assert!(tiny.compact && tiny.tight);
    }

    /// The hamburger collapses the pane; every sidebar rectangle must go empty so drawing,
    /// hit-testing and the accessibility tree skip it, while the top bar stays usable.
    #[test]
    fn a_collapsed_sidebar_leaves_no_geometry_behind() {
        for (width, height) in [(800.0, 540.0), (880.0, 620.0), (1240.0, 860.0)] {
            let expanded = Layout::compute(width, height, 96);
            let collapsed = Layout::compute_with_sidebar(width, height, 96, false);
            assert!(expanded.sidebar_visible);
            assert!(!collapsed.sidebar_visible);
            assert!((expanded.content_area.left - (expanded.sidebar.right + 24.0)).abs() < 0.01);
            assert!((collapsed.content_area.left - 24.0).abs() < 0.01);
            for rect in [
                collapsed.sidebar,
                collapsed.sidebar_workspace_label,
                collapsed.sidebar_nav_transfers,
                collapsed.sidebar_nav_history,
                collapsed.sidebar_nav_sites,
                collapsed.sidebar_nav_lan,
                collapsed.sidebar_devices_label,
                collapsed.sidebar_device_pc,
                collapsed.sidebar_device_t7,
                collapsed.sidebar_drive_card,
                collapsed.sidebar_drive_bar,
                collapsed.sidebar_settings,
            ] {
                assert!(
                    theme::is_empty(rect),
                    "a sidebar rectangle survived the collapse at {width}x{height}"
                );
            }
            // The hamburger lives in the title bar, so it stays reachable in both states.
            assert!(!theme::is_empty(collapsed.sidebar_hamburger));
            assert!(collapsed.sidebar_hamburger.right <= 56.0);
            assert!(!theme::is_empty(collapsed.app_menu_button));
        }
    }

    /// The `⋯` button owns the gap left of the caption cluster; the search box must never run
    /// under it, in either sidebar state.
    #[test]
    fn the_overflow_button_never_collides_with_the_search_box() {
        for (width, height) in [(800.0, 540.0), (880.0, 620.0), (1240.0, 860.0)] {
            for sidebar_visible in [true, false] {
                let layout = Layout::compute_with_sidebar(width, height, 96, sidebar_visible);
                assert!(
                    layout.search_box.right <= layout.app_menu_button.left + 0.01,
                    "search box runs under the overflow button at {width}x{height}"
                );
                assert!(
                    layout.app_menu_button.right <= layout.caption_minimize.left + 0.01,
                    "overflow button overlaps the caption cluster at {width}x{height}"
                );
                assert!(
                    layout.app_menu_button.bottom <= theme::K_FLUENT_TITLE_BAR_HEIGHT + 0.01,
                    "overflow button escapes the title bar at {width}x{height}"
                );
            }
        }
    }

    #[test]
    fn dual_pane_and_crumb_rects_fit_cleanly() {
        for (width, height) in [(800.0, 540.0), (880.0, 620.0), (1240.0, 860.0)] {
            let layout = Layout::compute_with_full_options(
                width,
                height,
                96,
                true,
                false,
                true,
                [true, true],
            );
            assert!(layout.browser_panes[0].bounds.right < layout.browser_panes[1].bounds.left);
            assert!(layout.browser_panes[0].visible_rows > 0);
            assert!(layout.browser_panes[1].visible_rows > 0);
            assert!(layout.browser_dual_toggle.left >= layout.browser_set_dest.right);
            assert!(layout.footer_speed_pill.right <= layout.footer_status.right + 0.01);
        }
        let crumbs = theme::rect(0.0, 0.0, 260.0, 28.0);
        let segs = vec![
            ("mango".to_string(), "/".to_string()),
            ("media".to_string(), "/media".to_string()),
            ("sub1".to_string(), "/media/sub1".to_string()),
            ("sub2".to_string(), "/media/sub1/sub2".to_string()),
            ("videos".to_string(), "/media/sub1/sub2/videos".to_string()),
        ];
        let rects = compute_crumb_rects(crumbs, &segs);
        assert_eq!(rects.len(), 5);
        assert!(!rect_is_empty(&rects[0]));
        assert!(!rect_is_empty(&rects[4]));
    }

    #[test]
    fn phase2_dual_pane_collapse_splitter_and_empty_buttons_fit() {
        let single = Layout::compute_with_split_ratio(
            1120.0, 760.0, 96, true, false, false, [false, false], 0.5,
        );
        let dual = Layout::compute_with_split_ratio(
            1120.0, 760.0, 96, true, false, true, [false, false], 0.35,
        );
        // Collapsed hero header: dual action bar starts near title bar, well above single crumbs.
        assert!(dual.browser_dual_copy.top < single.browser_crumbs.top);
        assert!(!theme::is_empty(dual.browser_dual_move));
        assert!(!theme::is_empty(dual.browser_dual_swap));
        assert!(!theme::is_empty(dual.browser_show_hidden));
        assert!(!theme::is_empty(dual.browser_splitter));
        // Splitter respects custom 0.35 ratio (left pane narrower than right pane).
        let lw = theme::width(dual.browser_panes[0].bounds);
        let rw = theme::width(dual.browser_panes[1].bounds);
        assert!(lw < rw, "expected 35% split to make left pane narrower ({lw} vs {rw})");
        // Both panes have mini-toolbar controls inside bounds.
        for pane in &dual.browser_panes {
            assert!(!theme::is_empty(pane.role_badge));
            assert!(!theme::is_empty(pane.drive_picker));
            assert!(!theme::is_empty(pane.btn_up));
            assert!(!theme::is_empty(pane.btn_refresh));
            assert!(pane.drive_picker.left >= pane.role_badge.right);
            assert!(pane.btn_up.left >= pane.drive_picker.right);
            assert!(pane.btn_refresh.right <= pane.bounds.right + 0.01);
        }
        // Clamp test: extreme ratios clamp cleanly to [0.25, 0.75].
        let min_clamp = Layout::compute_with_split_ratio(
            1120.0, 760.0, 96, true, false, true, [false, false], 0.05,
        );
        let clamped_lw = theme::width(min_clamp.browser_panes[0].bounds);
        let total_w = theme::width(min_clamp.content_area) - 12.0;
        assert!((clamped_lw / total_w - 0.25).abs() < 0.02);
        // Actionable empty buttons stay inside fluent_empty_zone without overlap.
        assert!(single.fluent_empty_add_files.left >= single.fluent_empty_zone.left);
        assert!(single.fluent_empty_add_files.right <= single.fluent_empty_add_folder.left);
        assert!(single.fluent_empty_add_folder.right <= single.fluent_empty_add_remote.left);
        assert!(single.fluent_empty_add_remote.right <= single.fluent_empty_zone.right);
        assert!(single.fluent_empty_add_remote.bottom <= single.fluent_empty_zone.bottom);
    }
}
