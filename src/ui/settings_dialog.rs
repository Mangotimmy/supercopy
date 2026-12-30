//! Native resizable settings window ??port of `src/ui/SettingsDialog.h`/`.cpp`.
//!
//! Design contract 3.11: 760x560 DIP default, 640x420 DIP minimum, scrollable page, pinned
//! 32-DIP footer with Restore defaults / Save / Cancel; no Apply button. The page and footer
//! chrome are token-painted with GDI, the controls stay native (documented hybrid) so IME,
//! accessibility and OS theming keep working.

use std::mem::size_of;

use crate::platform::settings::Settings;
use crate::platform::shell::ShellIntegration;
use crate::ui::i18n::{t, Language};
use crate::ui::theme::{self, draw_fluent_button};
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    BOOL, COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::SystemServices::{SS_CENTERIMAGE, SS_ENDELLIPSIS, SS_LEFT};
use windows::Win32::UI::Controls::{
    SetScrollInfo, ShowScrollBar, BST_CHECKED, BST_UNCHECKED, DRAWITEMSTRUCT, NMHDR, NMTTDISPINFOW,
    ODS_SELECTED, TTF_IDISHWND, TTF_SUBCLASS, TTM_ADDTOOLW, TTM_SETMAXTIPWIDTH,
    TTN_GETDISPINFOW, TTS_ALWAYSTIP, TTS_NOPREFIX, TTTOOLINFOW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetFocus, ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent, TME_LEAVE,
    TRACKMOUSEEVENT, VK_DOWN, VK_ESCAPE, VK_LEFT, VK_RETURN, VK_RIGHT, VK_UP,
};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;

/// Combines raw Win32 style bits into the `WINDOW_STYLE` newtype (`windows-rs` does not
/// implement `BitOr` across the plain `i32` control-style constants and `WINDOW_STYLE`).
fn win_style(bits: &[u32]) -> WINDOW_STYLE {
    WINDOW_STYLE(bits.iter().fold(0u32, |acc, &bit| acc | bit))
}

/// Combines raw Win32 extended style bits into the `WINDOW_EX_STYLE` newtype.
fn win_ex_style(bits: &[u32]) -> WINDOW_EX_STYLE {
    WINDOW_EX_STYLE(bits.iter().fold(0u32, |acc, &bit| acc | bit))
}

const DIALOG_CLASS: &str = "SuperCopySettingsDialogClass";
const PAGE_CLASS: &str = "SuperCopySettingsPageClass";
const K_NAV_SUBCLASS_ID: usize = 1;
const K_TOGGLE_SUBCLASS_ID: usize = 2;
const WM_MOUSELEAVE_MESSAGE: u32 = 0x02A3;
const ID_NAV: i32 = 1200;

// Native control ids must stay unique: `WM_COMMAND` routes by id, and `add_check_row` derives each
// check label's id as `id + 2000` (guarded by `tests/test_settings_dialog_control_ids.rs`).
const ID_LANGUAGE: i32 = 1000;
const ID_WORKERS: i32 = 1001;
const ID_BUFFER: i32 = 1002;
const ID_SMALL_FILE: i32 = 1003;
const ID_POLICY: i32 = 1004;
const ID_VERIFY: i32 = 1005;
const ID_TIMESTAMPS: i32 = 1006;
const ID_ATTRIBUTES: i32 = 1007;
const ID_ACL: i32 = 1008;
const ID_OWNER: i32 = 1009;
const ID_MINIMIZE: i32 = 1010;
const ID_CLOSE_TO_TRAY: i32 = 1011;
const ID_NOTIFICATIONS: i32 = 1012;
const ID_COMPLETION_SOUND: i32 = 1176;
const ID_LOG_PATH: i32 = 1013;
const ID_LOG_VERBOSITY: i32 = 1014;
const ID_RETRY: i32 = 1015;
const ID_TIMEOUT: i32 = 1016;
const ID_FEED_URL: i32 = 1017;
const ID_CHECK_UPDATES: i32 = 1018;
const ID_INSTALL_SHELL: i32 = 1019;
const ID_REMOVE_SHELL: i32 = 1020;
const ID_RESTORE: i32 = 1021;

// Stage 3 control IDs
const ID_DIRECT_IO: i32 = 1030;
const ID_DIRECT_IO_THRESH: i32 = 1031;
const ID_WRITE_THROUGH: i32 = 1032;
const ID_SPEED_LIMIT: i32 = 1033;

const ID_FILTER_INCLUDE: i32 = 1034;
const ID_FILTER_EXCLUDE: i32 = 1035;
const ID_FILTER_EXCLUDE_FOLDERS: i32 = 1036;
const ID_FILTER_MIN_SIZE: i32 = 1037;
const ID_FILTER_MAX_SIZE: i32 = 1038;

const ID_PRESERVE_ADS: i32 = 1039;
const ID_FORCE_READONLY: i32 = 1040;
const ID_SYMLINK_POLICY: i32 = 1041;

const ID_ON_COMPLETION: i32 = 1042;
const ID_CONFIRM_MOVE: i32 = 1043;
const ID_CONFIRM_SYNC_DELETE: i32 = 1044;

const ID_FILTER_FROM_DATE: i32 = 1045;
const ID_FILTER_TO_DATE: i32 = 1046;
const ID_ALWAYS_ON_TOP: i32 = 1047;
const ID_NON_STOP: i32 = 1048;
const ID_ESTIMATE_MODE: i32 = 1049;
const ID_DEFENDER_BYPASS: i32 = 1050;
const ID_HDD_MODE: i32 = 1051;
const ID_BROWSE_LOG_PATH: i32 = 1052;

// FastCopy Full Parity Control IDs
const ID_LOW_IO: i32 = 1053;
const ID_PREALLOCATE_SPACE: i32 = 1054;
const ID_AT_VERIFY_ERROR: i32 = 1055;
const ID_SKIP_EMPTY_DIRS: i32 = 1056;
const ID_WIPE_AND_DELETE: i32 = 1057;
const ID_SERIAL_MOVE: i32 = 1058;
const ID_SYNC_DELETE_FIRST: i32 = 1059;
const ID_PREVENT_SLEEP: i32 = 1060;
const ID_POST_COMMAND: i32 = 1061;
const ID_WEBHOOK_URL: i32 = 1062;
// settings_page.md parity control IDs
const ID_TIMESTAMP_TOLERANCE: i32 = 1063;
const ID_DST_GRACE: i32 = 1064;
const ID_DECIMAL_UNITS: i32 = 1065;
const ID_CONFIRM_EXECUTE: i32 = 1066;
const ID_CTRL_CONFIRM: i32 = 1067;
const ID_DEFAULT_MODE: i32 = 1068;
const ID_FILE_LOG: i32 = 1069;
const ID_HASH_ALGO: i32 = 1070;
const ID_VERIFY_PERFECT: i32 = 1071;
const ID_TIMESTAMP_1980: i32 = 1072;
const ID_RESUME_1980: i32 = 1073;
const ID_ADD_VERIFY_INFO: i32 = 1074;
const ID_LOG_SRC_HASH: i32 = 1075;
const ID_RATE_INCLUDES_VERIFY: i32 = 1076;
const ID_IO_UNIT_MB: i32 = 1077;
const ID_OVERLAP_IO_NUM: i32 = 1078;
const ID_NO_OVERLAP_REMOVABLE: i32 = 1079;
const ID_CPU_AFFINITY: i32 = 1080;
const ID_MAX_PROCS: i32 = 1081;
const ID_NO_WAIT_PROCS: i32 = 1082;
const ID_PARALLEL_DRIVES: i32 = 1083;
const ID_DRIVE_GROUPS: i32 = 1084;
const ID_UNC_POLICY: i32 = 1085;
const ID_SHARED_OPEN_DEST: i32 = 1086;
const ID_REPRODUCE_HARDLINK: i32 = 1087;
const ID_MODIFIED_NAME_SAME_DIR: i32 = 1088;
const ID_DST_MODE: i32 = 1089;
const ID_MOVE_SIZE_DATE: i32 = 1090;
const ID_MOVE_VERIFY: i32 = 1091;
const ID_DELETE_DIRS_WITH_FILTER: i32 = 1092;
const ID_NSA_WIPE: i32 = 1093;
const ID_INFO_UPDATE_SPAN: i32 = 1094;
/// Drive-letter picker: the live list of present volumes on the Advanced page.
const ID_DRIVE_LIST: i32 = 1095;
/// Adds the selected drive letters to "always run in parallel".
const ID_BTN_DRIVE_ADD_PARALLEL: i32 = 1096;
/// Adds the selected drive letters as one physical-disk group.
const ID_BTN_DRIVE_ADD_GROUP: i32 = 1097;
/// Re-enumerates the drives (plugged in a USB stick, mounted a VHD, …).
const ID_BTN_DRIVE_REFRESH: i32 = 1098;
const ID_SHELL_SUB_MENU: i32 = 1099;
const ID_SHELL_NO_TOP_WIN11: i32 = 1102;
const ID_SHELL_COPY_MODE: i32 = 1103;
const ID_SPEED_DISPLAY_MODE: i32 = 1104;
const ID_LARGE_FETCH: i32 = 1105;
const ID_OPEN_LOG_DIR: i32 = 1106;

/// Advanced-page logging controls. These used to share 1095..1098 with the drive picker, so ticking
/// an error-log checkbox also ran a drive-picker command (the `WM_COMMAND` router checks the drive
/// ids first). Ids must stay below 1200: `add_check_row` derives each check label's id as
/// `id + 2000` and label clicks are recognised in the `3000..3200` range.
const ID_HISTORY_COUNT: i32 = 1130;
const ID_ERROR_LOG: i32 = 1131;
const ID_LOG_ACL_ERRORS: i32 = 1132;
const ID_LOG_ADS_ERRORS: i32 = 1133;

/// Integration-page shell switches that used to share 1100/1101 with the removed sound switches.
const ID_SHELL_AUTO_CLOSE: i32 = 1134;
const ID_SHELL_NO_CONFIRM_DEL: i32 = 1135;

// FastCopy Shell Extension Parity IDs (Image 1)
const ID_SHELL_ENABLE: i32 = 1110;
const ID_SHELL_ELEVATE: i32 = 1111;
const ID_SHELL_RC_COPY: i32 = 1112;
const ID_SHELL_RC_DELETE: i32 = 1113;
const ID_SHELL_RC_PASTE: i32 = 1114;
const ID_SHELL_DD_COPY: i32 = 1115;
const ID_SHELL_DD_MOVE: i32 = 1116;
const ID_SHELL_DD_SUB_MENU: i32 = 1117;
const ID_SHELL_HOOK_DEFAULT_DD: i32 = 1118;
const ID_SHELL_DD_CONFIRM_EVERY_TIME: i32 = 1119;
const ID_SHELL_NO_CONFIRM_OPS: i32 = 1120;
const ID_SHELL_MOVE_NO_OVERWRITE: i32 = 1121;
const ID_SHELL_RUN_IN_TASKTRAY: i32 = 1122;

// FastCopy Misc Parity IDs & Console (Image 2 & 3)
const ID_BALLOON_NOTIFY: i32 = 1125;
const ID_SPEED_SRC: i32 = 1127;
const ID_SPEED_DEST: i32 = 1128;
const ID_SPEED_BOTH: i32 = 1129;

// Phase 3 Performance Presets & Disk-Aware Queue
const ID_PRESET_BALANCED: i32 = 1140;
const ID_PRESET_NVME: i32 = 1141;
const ID_PRESET_HDD: i32 = 1142;
const ID_PRESET_NAS: i32 = 1143;
const ID_PRESET_CUSTOM_BADGE: i32 = 1144;
const ID_DISK_AWARE_QUEUE: i32 = 1145;

// Phase 4 P2P LAN & RUDP 20 Detailed Settings (1150..=1169)
const ID_LAN_TRANSPORT_MODE: i32 = 1150;
const ID_LAN_UDP_FALLBACK_TCP: i32 = 1151;
const ID_LAN_TCP_PORT: i32 = 1152;
const ID_LAN_PARALLEL_STREAMS: i32 = 1153;
const ID_LAN_UDP_MTU_PAYLOAD: i32 = 1154;
const ID_LAN_UDP_WINDOW_SIZE: i32 = 1155;
const ID_LAN_UDP_SOCKET_BUF_MB: i32 = 1156;
const ID_LAN_UDP_SACK_TIMEOUT_MS: i32 = 1157;
const ID_LAN_UDP_MAX_RETRIES: i32 = 1158;
const ID_LAN_UDP_RATE_LIMIT_MBPS: i32 = 1159;
const ID_LAN_MULTICAST_ENABLE: i32 = 1160;
const ID_LAN_BEACON_INTERVAL_SEC: i32 = 1161;
const ID_LAN_FILTER_VIRTUAL_NIC: i32 = 1162;
const ID_LAN_REQUIRE_PIN: i32 = 1163;
const ID_LAN_RECEIVE_CONFIRM: i32 = 1177;
const ID_LAN_AUTO_ACCEPT_TRUSTED: i32 = 1164;
const ID_LAN_SHA256_VERIFY: i32 = 1165;
const ID_LAN_RESUME_SCPART: i32 = 1166;
const ID_LAN_PREALLOCATE_FILE: i32 = 1167;
const ID_LAN_PREVENT_SLEEP: i32 = 1168;
const ID_LAN_AUTO_FIREWALL: i32 = 1169;

// Fixed WAN share-code port (1175; the free range after the appearance block)
const ID_LAN_SHARE_CODE_PORT: i32 = 1175;

// Phase 4 Integrated Appearance & Typography Settings (1170..=1174)
const ID_THEME_MODE: i32 = 1170;
const ID_FONT_FAMILY: i32 = 1171;
const ID_FONT_SIZE_PT: i32 = 1172;
const ID_FONT_PREVIEW_CARD: i32 = 1173;
const ID_FONT_RESET_BTN: i32 = 1174;
const ID_WELCOME_WIZARD: i32 = 1178;
const ID_FTP_RESUME_UPLOADS: i32 = 1179;
const ID_WEBHOOK_TEST: i32 = 1180;
const ID_DEFAULT_DEST_BROWSE: i32 = 1181;
const ID_FILTER_EXCLUDE_BROWSE: i32 = 1182;
const ID_FILTER_EXCLUDE_FOLDERS_BROWSE: i32 = 1183;
const ID_LAN_CF_DOWNLOAD: i32 = 1184;
const ID_DEFAULT_DEST_DIR: i32 = 1185;
const ID_QUEUE_WHEN_BUSY: i32 = 1186;
const ID_USE_WINDOWS_FILE_ICONS: i32 = 1187;
const ID_SHOW_ARRIVAL_EFFECT: i32 = 1188;
const ID_AUTO_EXPAND_SPEED_GRAPH: i32 = 1189;
const ID_LAN_RELAY_MODE: i32 = 1190;
const ID_LAN_RELAY_SERVER: i32 = 1191;
const ID_RENDER_MODE: i32 = 1192;
const ID_SHORTCUT_NEW_TRANSFER: i32 = 1193;
const ID_SHORTCUT_OPEN_SETTINGS: i32 = 1194;
const ID_SHORTCUT_TOGGLE_CONSOLE: i32 = 1195;
const ID_SHORTCUT_TOGGLE_GRAPH: i32 = 1196;
const ID_SHORTCUT_EDIT_PATH: i32 = 1197;
const ID_SHORTCUT_RESET: i32 = 1198;
const ID_DEVELOPER_MODE: i32 = 1199;
const WM_WEBHOOK_TEST_RESULT: u32 = 0x8000 + 41;

// Phase 5 Easy Filter Format & Date Presets (1300..=1310)
const ID_FILTER_FMT_ALL: i32 = 1300;
const ID_FILTER_FMT_IMAGES: i32 = 1301;
const ID_FILTER_FMT_VIDEO: i32 = 1302;
const ID_FILTER_FMT_AUDIO: i32 = 1303;
const ID_FILTER_FMT_DOCS: i32 = 1304;
const ID_FILTER_FMT_ARCHIVE: i32 = 1305;
const ID_FILTER_DATE_TODAY: i32 = 1306;
const ID_FILTER_DATE_7D: i32 = 1307;
const ID_FILTER_DATE_30D: i32 = 1308;
const ID_FILTER_DATE_YEAR: i32 = 1309;
const ID_FILTER_DATE_CLEAR: i32 = 1310;
const ID_LAN_HOTSPOT_PASSWORD: i32 = 1311;
const ID_LAN_MOBILE_SHARE_AUTO: i32 = 1312;
const ID_LAN_MOBILE_SHARE_QUICK_SAVE: i32 = 1313;
const ID_LAN_LOCALSEND_PORT: i32 = 1314;
const ID_LAN_GOOGLE_FOLDER: i32 = 1315;
const ID_LAN_GOOGLE_SYNC_NAME: i32 = 1316;
// v1.0.39 Startup, Daily-Use Ergonomics, Global Hotkey & Settings Backup (1320..=1332)
const ID_START_WITH_WINDOWS: i32 = 1320;
const ID_START_MINIMIZED_TO_TRAY: i32 = 1321;
const ID_SINGLE_CLICK_TRAY: i32 = 1322;
const ID_CONFIRM_EXIT_TRANSFER: i32 = 1323;
const ID_OPEN_DEST_ON_COMPLETE: i32 = 1324;
const ID_AUTO_CLEAR_COMPLETED: i32 = 1325;
const ID_REMEMBER_LAST_TAB: i32 = 1326;
const ID_CLIPBOARD_QUICK_PASTE: i32 = 1327;
const ID_GLOBAL_HOTKEY_ENABLED: i32 = 1328;
const ID_GLOBAL_HOTKEY: i32 = 1329;
const ID_BTN_SETTINGS_EXPORT: i32 = 1330;
const ID_BTN_SETTINGS_IMPORT: i32 = 1331;
const ID_BTN_SETTINGS_RESET: i32 = 1332;

const EM_SETSEL_MSG: u32 = 0x00B1;
const CB_SHOWDROPDOWN_MSG: u32 = 0x014F;

const SS_NOPREFIX_STYLE: u32 = 0x0080;
const SS_NOTIFY_STYLE: u32 = 0x0100;
const K_AUTOSAVE_TIMER_ID: usize = 0x5A01;
const K_SAVED_PILL_TIMER_ID: usize = 0x5A02;
const K_SCROLL_ANIM_TIMER_ID: usize = 0x5A03;
const CBN_EDITCHANGE_CODE: u32 = 5;

// Token metrics (DIPs) from design contract 2.2/2.3/2.4/3.11.
const K_BODY_SIZE_DIP: i32 = 14;
const K_SECTION_SIZE_DIP: i32 = 16;
/// Page title size (the design's "General" heading).
const K_TITLE_SIZE_DIP: i32 = 26;const K_CAPTION_SIZE_DIP: i32 = 12;
/// Height of a full-width caption line (the drive-picker hint uses it).
const K_CAPTION_HEIGHT_DIP: i32 = 20;
const K_FOOTER_HEIGHT_DIP: i32 = 32;
const K_RESTORE_WIDTH_DIP: i32 = 128;
const K_NAV_ITEM_HEIGHT_DIP: i32 = 36;
const K_PAGE_PADDING_DIP: i32 = 16;
const K_LABEL_COLUMN_DIP: i32 = 340;
const K_LABEL_GAP_DIP: i32 = 12;
const K_ROW_HEIGHT_DIP: i32 = 52;
const K_CONTROL_HEIGHT_DIP: i32 = 32;
/// Height of the page title + subtitle block that scrolls with the page.
const K_PAGE_TITLE_BLOCK_DIP: i32 = 76;
/// Inset of the label inside a row card.
const K_ROW_CARD_PAD_DIP: i32 = 14;
/// Height of one row card.
const K_ROW_CARD_HEIGHT_DIP: i32 = 48;
/// Space between the end of the previous row card and the next section header.
const K_SECTION_TOP_GAP_DIP: i32 = 16;
/// Height of the nav column's title block ("Settings" + one-line subtitle).
const K_NAV_HEADER_HEIGHT_DIP: i32 = 62;
const K_SECTION_HEIGHT_DIP: i32 = 20;
const K_SECTION_GAP_DIP: i32 = 8;
const K_SCROLL_LINE_DIP: i32 = 40;

const PAGE_COUNT: usize = 10;
pub const PAGE_GENERAL: i32 = 0;
pub const PAGE_TRANSFER: i32 = 1;
pub const PAGE_FILTERS: i32 = 2;
pub const PAGE_FILESYSTEM: i32 = 3;
pub const PAGE_BEHAVIOR: i32 = 4;
pub const PAGE_INTEGRATION: i32 = 5;
pub const PAGE_ADVANCED: i32 = 6;
pub const PAGE_FONT_TYPOGRAPHY: i32 = 7;
pub const PAGE_LAN_P2P: i32 = 8;
pub const PAGE_REMOTE_SITES: i32 = 9;

const PAGE_TITLES: [&str; PAGE_COUNT] = [
    "General",
    "Transfer",
    "Filters",
    "Filesystem",
    "Behavior",
    "Integration",
    "Advanced",
    "Appearance & Font",
    "LAN P2P (RUDP)",
    "Remote Sites",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FieldKind {
    Section,
    Label,
    /// Muted 1-line technical explanation rendered beneath a setting label.
    RowSubtitle,
    /// Compact label for path+browse rows so the path edit box gets maximum width.
    PathLabel,
    Field,
    FullField,
    PathWithBrowseEdit,
    PathWithBrowseBtn,
    Check,
    CheckLabel,
    ButtonA,
    ButtonB,
    /// Three evenly-spaced buttons sitting inside a card's horizontal padding.
    TripleButtonA,
    TripleButtonB,
    TripleButtonC,
    /// Five evenly-spaced segmented preset pills at the top of `PAGE_TRANSFER` (`0..=4`).
    PresetSegment(u8),
    /// Evenly-spaced quick-filter chip button (`index`, `total`) inside a row card.
    QuickChip(u8, u8),
    /// Tall multi-select list box (the drive-letter picker).
    DriveList,
    /// Tall live typography preview card on `PAGE_FONT_TYPOGRAPHY`.
    FontPreviewCard,
    Caption,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FontKind {
    Body,
    Section,
    Caption,
}

struct PageControl {
    hwnd: HWND,
    page: i32,
    kind: FieldKind,
    top_dip: i32,
    height_dip: i32,
    width_dip: i32,
    font: FontKind,
}

#[derive(Debug, Clone, Copy)]
struct Metrics {
    width_dip: i32,
    height_dip: i32,
    pad: i32,
    nav_x: i32,
    nav_y: i32,
    nav_w: i32,
    nav_h: i32,
    page_x: i32,
    page_y: i32,
    page_w: i32,
    page_h: i32,
    label_w: i32,
    footer_y: i32,
    footer_h: i32,
    restore_x: i32,
    restore_w: i32,
    pill_x: i32,
    pill_w: i32,
    error_x: i32,
    error_w: i32,
}

impl Default for Metrics {
    fn default() -> Self {
        Self {
            width_dip: 760,
            height_dip: 560,
            pad: 16,
            nav_x: 16,
            nav_y: 16,
            nav_w: 224,
            nav_h: 488,
            page_x: 256,
            page_y: 16,
            page_w: 488,
            page_h: 488,
            label_w: 180,
            footer_y: 512,
            footer_h: 32,
            restore_x: 16,
            restore_w: 128,
            pill_x: 616,
            pill_w: 128,
            error_x: 156,
            error_w: 448,
        }
    }
}

/// Token colors used by the native GDI chrome.
#[derive(Debug, Clone, Copy)]
struct DialogColors {
    text_primary: COLORREF,
    text_secondary: COLORREF,
    danger: COLORREF,
    selected_text: COLORREF,
    border: COLORREF,
    /// Accent, used for the focused-field outline.
    accent: COLORREF,
}

impl Default for DialogColors {
    fn default() -> Self {
        Self {
            text_primary: COLORREF(0x001B_1B1B),
            text_secondary: COLORREF(0x005C_5C5C),
            danger: COLORREF(0x00C4_2B1C),
            selected_text: COLORREF(0x001B_1B1B),
            border: COLORREF(0x00D1_D1D1),
            accent: COLORREF(0x00B8_5F00),
        }
    }
}

/// Pre-rendered Direct2D full-page offscreen framebuffer for Settings (`context.page`).
///
/// Renders the entire scrollable Settings page's canvas, anti-aliased Direct2D rounded cards,
/// subtle 1px borders, and page heading ONCE into a persistent 32bpp top-down BGRA DIB section
/// via `ID2D1DCRenderTarget`, rebuilding only when page/size/DPI/theme/cards change.
/// On `WM_PAINT`, a single `<0.1ms` `BitBlt` slices `(0, scroll_px, w, h)` with zero allocations.
struct SettingsPageFramebuffer {
    d2d_factory: Option<windows::Win32::Graphics::Direct2D::ID2D1Factory>,
    d2d_dc_rt: Option<windows::Win32::Graphics::Direct2D::ID2D1DCRenderTarget>,
    mem_dc: HDC,
    dib_bmp: HBITMAP,
    old_bmp: HGDIOBJ,
    width: i32,
    height: i32,
    cache_key: (i32, i32, i32, u32, bool, bool, i32, usize),
    valid: bool,
}

impl Default for SettingsPageFramebuffer {
    fn default() -> Self {
        Self {
            d2d_factory: None,
            d2d_dc_rt: None,
            mem_dc: HDC::default(),
            dib_bmp: HBITMAP::default(),
            old_bmp: HGDIOBJ::default(),
            width: 0,
            height: 0,
            cache_key: (-1, 0, 0, 0, false, false, 0, 0),
            valid: false,
        }
    }
}

impl SettingsPageFramebuffer {
    fn release_dib(&mut self) {
        unsafe {
            if !self.mem_dc.is_invalid() {
                if !self.old_bmp.is_invalid() {
                    SelectObject(self.mem_dc, self.old_bmp);
                    self.old_bmp = HGDIOBJ::default();
                }
                if !self.dib_bmp.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(self.dib_bmp.0));
                    self.dib_bmp = HBITMAP::default();
                }
                let _ = DeleteDC(self.mem_dc);
                self.mem_dc = HDC::default();
            }
        }
        self.width = 0;
        self.height = 0;
        self.valid = false;
    }

    fn invalidate(&mut self) {
        self.valid = false;
    }

    fn ensure_surface(&mut self, screen_dc: HDC, w: i32, h: i32) -> bool {
        if !self.mem_dc.is_invalid()
            && !self.dib_bmp.is_invalid()
            && self.width == w
            && self.height == h
        {
            return true;
        }
        self.release_dib();
        unsafe {
            let mem_dc = CreateCompatibleDC(screen_dc);
            if mem_dc.is_invalid() {
                return false;
            }
            let bmi = windows::Win32::Graphics::Gdi::BITMAPINFO {
                bmiHeader: windows::Win32::Graphics::Gdi::BITMAPINFOHEADER {
                    biSize: size_of::<windows::Win32::Graphics::Gdi::BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h, // top-down 32bpp BGRA DIB for Direct2D ID2D1DCRenderTarget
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
            if bmp.is_invalid() {
                let _ = DeleteDC(mem_dc);
                return false;
            }
            let old = SelectObject(mem_dc, HGDIOBJ(bmp.0));
            self.mem_dc = mem_dc;
            self.dib_bmp = bmp;
            self.old_bmp = old;
            self.width = w;
            self.height = h;
        }
        true
    }

    fn ensure_d2d(&mut self) -> Option<&windows::Win32::Graphics::Direct2D::ID2D1DCRenderTarget> {
        use windows::Win32::Graphics::Direct2D::Common::{
            D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT,
        };
        use windows::Win32::Graphics::Direct2D::{
            D2D1CreateFactory, ID2D1Factory, D2D1_FACTORY_TYPE_SINGLE_THREADED,
            D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT,
        };
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;

        if self.d2d_factory.is_none() {
            self.d2d_factory = unsafe {
                D2D1CreateFactory::<ID2D1Factory>(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).ok()
            };
        }
        if self.d2d_dc_rt.is_none() {
            if let Some(factory) = self.d2d_factory.as_ref() {
                let mut props = D2D1_RENDER_TARGET_PROPERTIES::default();
                props.r#type = if crate::platform::gpu_compute::compute_mode()
                    == crate::platform::gpu_compute::ComputeMode::Cpu
                {
                    windows::Win32::Graphics::Direct2D::D2D1_RENDER_TARGET_TYPE_SOFTWARE
                } else {
                    D2D1_RENDER_TARGET_TYPE_DEFAULT
                };
                props.pixelFormat = D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                };
                props.dpiX = 96.0;
                props.dpiY = 96.0;
                self.d2d_dc_rt = unsafe { factory.CreateDCRenderTarget(&props).ok() };
            }
        }
        self.d2d_dc_rt.as_ref()
    }
}

impl Drop for SettingsPageFramebuffer {
    fn drop(&mut self) {
        self.release_dib();
        self.d2d_dc_rt = None;
        self.d2d_factory = None;
    }
}

fn colorref_to_d2d(c: COLORREF) -> windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F {
    let v = c.0;
    windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F {
        r: (v & 0xFF) as f32 / 255.0,
        g: ((v >> 8) & 0xFF) as f32 / 255.0,
        b: ((v >> 16) & 0xFF) as f32 / 255.0,
        a: 1.0,
    }
}

struct DialogContext {
    instance: HINSTANCE,
    hwnd: HWND,
    owner: HWND,
    page: HWND,
    nav: HWND,
    tooltip: HWND,
    error_label: HWND,
    shell_status: HWND,
    restore_button: HWND,

    working: Settings,
    result: Settings,
    accepted: bool,
    done: bool,
    policy_touched: bool,
    is_embedded: bool,
    suppress_autosave: bool,
    autosave_pending: bool,
    saved_pill_visible: bool,
    dpi: u32,
    layout: Metrics,
    page_index: i32,
    scroll_px: i32,
    scroll_target_px: f32,
    scroll_current_px: f32,
    scroll_anim_active: bool,
    scroll_last_tick: Option<std::time::Instant>,
    page_fb: SettingsPageFramebuffer,
    page_content_bottom: [i32; PAGE_COUNT],
    page_built: [bool; PAGE_COUNT],
    nav_hover: i32,
    nav_tracking: bool,
    back_hovered: bool,
    high_contrast: bool,
    dark: bool,
    tooltip_buffer: String,
    tooltip_wide: Vec<u16>,

    body_font: HFONT,
    strong_font: HFONT,
    section_font: HFONT,
    caption_font: HFONT,
    /// Page title ("General") in the design's larger semibold size.
    title_font: HFONT,

    canvas_brush: HBRUSH,
    surface_brush: HBRUSH,
    sunken_brush: HBRUSH,
    accent_subtle_brush: HBRUSH,
    accent_brush: HBRUSH,
    border_brush: HBRUSH,
    colors: DialogColors,

    page_controls: Vec<PageControl>,
    /// Row cards of the Fluent page layout: `(page, top DIP, height DIP)`, one per setting row.
    row_cards: Vec<(i32, i32, i32)>,

    language: HWND,
    workers: HWND,
    buffer: HWND,
    small_file: HWND,
    policy: HWND,
    verify: HWND,
    timestamps: HWND,
    attributes: HWND,
    acl: HWND,
    owner_check: HWND,
    minimize: HWND,
    close_to_tray: HWND,
    start_with_windows: HWND,
    start_minimized_to_tray: HWND,
    single_click_tray_toggle: HWND,
    confirm_exit_during_transfer: HWND,
    open_dest_on_complete: HWND,
    auto_clear_completed: HWND,
    remember_last_tab: HWND,
    clipboard_quick_paste_prompt: HWND,
    global_hotkey_enabled: HWND,
    global_hotkey: HWND,
    notifications: HWND,
    completion_sound: HWND,
    log_path: HWND,
    log_verbosity: HWND,
    retry: HWND,
    timeout: HWND,
    feed_url: HWND,
    check_updates: HWND,
    install_button: HWND,
    remove_button: HWND,

    // Stage 3 Performance
    direct_io: HWND,
    direct_io_thresh: HWND,
    write_through: HWND,
    speed_limit: HWND,

    // Stage 3 Filters
    filter_include: HWND,
    filter_exclude: HWND,
    filter_exclude_folders: HWND,
    filter_min_size: HWND,
    filter_max_size: HWND,

    // Stage 3 Filesystem
    preserve_ads: HWND,
    force_readonly: HWND,
    symlink_policy: HWND,

    // Stage 3 Automation
    on_completion: HWND,
    confirm_move: HWND,
    confirm_sync_delete: HWND,

    // Stage 4 Controls
    filter_from_date: HWND,
    filter_to_date: HWND,
    always_on_top: HWND,
    non_stop: HWND,
    estimate_mode: HWND,
    defender_bypass: HWND,
    hdd_mode: HWND,

    // FastCopy Full Parity Controls
    low_io: HWND,
    preallocate_space: HWND,
    at_verify_error: HWND,
    skip_empty_dirs: HWND,
    wipe_and_delete: HWND,
    serial_move: HWND,
    sync_delete_first: HWND,
    prevent_sleep: HWND,
    post_command: HWND,
    webhook_url: HWND,

    // settings_page.md parity controls
    timestamp_tolerance: HWND,
    dst_grace: HWND,
    decimal_units: HWND,
    confirm_execute: HWND,
    ctrl_confirm: HWND,
    default_mode: HWND,
    file_log: HWND,

    // FastCopy Full Settings Parity controls
    hash_algo: HWND,
    verify_perfect: HWND,
    timestamp_1980: HWND,
    resume_1980: HWND,
    add_verify_info: HWND,
    log_src_hash: HWND,
    rate_includes_verify: HWND,
    io_unit_mb: HWND,
    overlap_io_num: HWND,
    no_overlap_removable: HWND,
    cpu_affinity: HWND,
    max_procs: HWND,
    no_wait_procs: HWND,
    parallel_drives: HWND,
    drive_groups: HWND,
    /// Live list of present volumes used by the drive-letter picker.
    drive_list: HWND,
    /// Drives currently shown in `drive_list`, parallel to its item indexes.
    drive_entries: Vec<crate::platform::drives::DriveEntry>,
    unc_policy: HWND,
    shared_open_dest: HWND,
    reproduce_hardlink: HWND,
    modified_name_same_dir: HWND,
    dst_mode: HWND,
    move_size_date: HWND,
    move_verify: HWND,
    delete_dirs_with_filter: HWND,
    nsa_wipe: HWND,
    info_update_span: HWND,
    history_count: HWND,
    error_log: HWND,
    log_acl_errors: HWND,
    log_ads_errors: HWND,
    open_log_dir: HWND,
    shell_sub_menu: HWND,
    shell_auto_close: HWND,
    shell_no_confirm_del: HWND,
    shell_no_top_win11: HWND,
    shell_copy_mode: HWND,
    speed_display_mode: HWND,
    large_fetch: HWND,

    // Shell extension controls
    shell_enable: HWND,
    shell_elevate_button: HWND,
    shell_rc_copy: HWND,
    shell_rc_delete: HWND,
    shell_rc_paste: HWND,
    shell_dd_copy: HWND,
    shell_dd_move: HWND,
    shell_dd_sub_menu: HWND,
    shell_hook_default_dd: HWND,
    shell_dd_confirm_every_time: HWND,
    shell_no_confirm_ops: HWND,
    shell_move_no_overwrite: HWND,
    shell_run_in_tasktray: HWND,

    // Misc settings controls
    balloon_notify: HWND,
    speed_src: HWND,
    speed_dest: HWND,
    speed_both: HWND,

    // Phase 3 controls
    preset_balanced: HWND,
    preset_nvme: HWND,
    preset_hdd: HWND,
    preset_nas: HWND,
    preset_custom_badge: HWND,
    active_preset: crate::platform::settings::TransferPreset,
    disk_aware_queue: HWND,
    preset_card_top_dip: i32,

    // Phase 4 Integrated Appearance & Typography controls (PAGE_FONT_TYPOGRAPHY)
    theme_mode_combo: HWND,
    font_family_combo: HWND,
    font_size_combo: HWND,
    font_preview_card: HWND,
    font_reset_btn: HWND,
    /// Reopens the first-run Welcome Wizard.
    welcome_btn: HWND,
    ftp_resume_uploads: HWND,
    webhook_test_btn: HWND,
    font_preview_hfont: HFONT,
    installed_font_families: Vec<String>,

    // Phase 4 P2P LAN & RUDP 20 Detailed Settings controls (PAGE_LAN_P2P)
    lan_transport_mode: HWND,
    lan_udp_fallback_tcp: HWND,
    lan_tcp_port: HWND,
    lan_share_code_port: HWND,
    lan_parallel_streams: HWND,
    lan_udp_mtu_payload: HWND,
    lan_udp_window_size: HWND,
    lan_udp_socket_buf_mb: HWND,
    lan_udp_sack_timeout_ms: HWND,
    lan_udp_max_retries: HWND,
    lan_udp_rate_limit_mbps: HWND,
    lan_multicast_enable: HWND,
    lan_beacon_interval_sec: HWND,
    lan_filter_virtual_nic: HWND,
    lan_require_pin: HWND,
    lan_auto_accept_trusted: HWND,
    lan_receive_confirm: HWND,
    lan_sha256_verify: HWND,
    lan_resume_scpart: HWND,
    lan_preallocate_file: HWND,
    lan_prevent_sleep: HWND,
    lan_auto_firewall: HWND,
    default_dest_dir: HWND,
    queue_when_busy: HWND,
    use_windows_file_icons: HWND,
    show_transfer_arrival_effect: HWND,
    auto_expand_speed_graph: HWND,
    render_mode_combo: HWND,
    developer_mode: HWND,
    shortcut_new_transfer: HWND,
    shortcut_open_settings: HWND,
    shortcut_toggle_console: HWND,
    shortcut_toggle_graph: HWND,
    shortcut_edit_path: HWND,
    lan_relay_mode: HWND,
    lan_relay_server: HWND,
    lan_cf_download_btn: HWND,
    lan_hotspot_password: HWND,
    lan_mobile_share_auto: HWND,
    lan_mobile_share_quick_save: HWND,
    lan_localsend_port: HWND,
    lan_google_folder: HWND,
    lan_google_sync_name: HWND,
    hud_overlay: HWND,
}

impl DialogContext {
    fn is_active_preset_button(&self, hwnd: HWND) -> bool {
        use crate::platform::settings::TransferPreset;
        if hwnd.is_invalid() {
            return false;
        }
        match self.active_preset {
            TransferPreset::Balanced => hwnd == self.preset_balanced,
            TransferPreset::NvmeTurbo => hwnd == self.preset_nvme,
            TransferPreset::HddQuiet => hwnd == self.preset_hdd,
            TransferPreset::NasNetwork => hwnd == self.preset_nas,
            TransferPreset::Custom => hwnd == self.preset_custom_badge,
        }
    }
}

fn refresh_preset_buttons(
    context: &mut DialogContext,
    preset: crate::platform::settings::TransferPreset,
) {
    context.active_preset = preset;
    for btn in [
        context.preset_balanced,
        context.preset_nvme,
        context.preset_hdd,
        context.preset_nas,
        context.preset_custom_badge,
    ] {
        if !btn.is_invalid() {
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(btn, None, BOOL(1));
            }
        }
    }
}

impl DialogContext {
    fn new(instance: HINSTANCE, owner: HWND, settings: &Settings, dpi: u32, dark: bool) -> Self {
        Self {
            instance,
            hwnd: HWND(std::ptr::null_mut()),
            owner,
            page: HWND(std::ptr::null_mut()),
            nav: HWND(std::ptr::null_mut()),
            tooltip: HWND(std::ptr::null_mut()),
            error_label: HWND(std::ptr::null_mut()),
            shell_status: HWND(std::ptr::null_mut()),
            restore_button: HWND(std::ptr::null_mut()),
            working: settings.clone(),
            result: settings.clone(),
            accepted: false,
            done: false,
            policy_touched: false,
            is_embedded: false,
            suppress_autosave: false,
            autosave_pending: false,
            saved_pill_visible: false,
            dpi,
            layout: Metrics::default(),
            page_index: PAGE_GENERAL,
            scroll_px: 0,
            scroll_target_px: 0.0,
            scroll_current_px: 0.0,
            scroll_anim_active: false,
            scroll_last_tick: None,
            page_fb: SettingsPageFramebuffer::default(),
            page_content_bottom: [0; PAGE_COUNT],
            page_built: [false; PAGE_COUNT],
            nav_hover: -1,
            nav_tracking: false,
            back_hovered: false,
            high_contrast: false,
            dark,
            tooltip_buffer: String::new(),
            tooltip_wide: Vec::new(),
            body_font: HFONT::default(),
            strong_font: HFONT::default(),
            section_font: HFONT::default(),
            caption_font: HFONT::default(),
            title_font: HFONT::default(),
            canvas_brush: HBRUSH::default(),
            surface_brush: HBRUSH::default(),
            sunken_brush: HBRUSH::default(),
            accent_subtle_brush: HBRUSH::default(),
            accent_brush: HBRUSH::default(),
            border_brush: HBRUSH::default(),
            colors: DialogColors::default(),
            page_controls: Vec::new(),
            row_cards: Vec::new(),
            language: HWND(std::ptr::null_mut()),
            workers: HWND(std::ptr::null_mut()),
            buffer: HWND(std::ptr::null_mut()),
            small_file: HWND(std::ptr::null_mut()),
            policy: HWND(std::ptr::null_mut()),
            verify: HWND(std::ptr::null_mut()),
            timestamps: HWND(std::ptr::null_mut()),
            attributes: HWND(std::ptr::null_mut()),
            acl: HWND(std::ptr::null_mut()),
            owner_check: HWND(std::ptr::null_mut()),
            minimize: HWND(std::ptr::null_mut()),
            close_to_tray: HWND(std::ptr::null_mut()),
            start_with_windows: HWND(std::ptr::null_mut()),
            start_minimized_to_tray: HWND(std::ptr::null_mut()),
            single_click_tray_toggle: HWND(std::ptr::null_mut()),
            confirm_exit_during_transfer: HWND(std::ptr::null_mut()),
            open_dest_on_complete: HWND(std::ptr::null_mut()),
            auto_clear_completed: HWND(std::ptr::null_mut()),
            remember_last_tab: HWND(std::ptr::null_mut()),
            clipboard_quick_paste_prompt: HWND(std::ptr::null_mut()),
            global_hotkey_enabled: HWND(std::ptr::null_mut()),
            global_hotkey: HWND(std::ptr::null_mut()),
            notifications: HWND(std::ptr::null_mut()),
            completion_sound: HWND(std::ptr::null_mut()),
            log_path: HWND(std::ptr::null_mut()),
            log_verbosity: HWND(std::ptr::null_mut()),
            retry: HWND(std::ptr::null_mut()),
            timeout: HWND(std::ptr::null_mut()),
            feed_url: HWND(std::ptr::null_mut()),
            check_updates: HWND(std::ptr::null_mut()),
            install_button: HWND(std::ptr::null_mut()),
            remove_button: HWND(std::ptr::null_mut()),
            direct_io: HWND(std::ptr::null_mut()),
            direct_io_thresh: HWND(std::ptr::null_mut()),
            write_through: HWND(std::ptr::null_mut()),
            speed_limit: HWND(std::ptr::null_mut()),
            filter_include: HWND(std::ptr::null_mut()),
            filter_exclude: HWND(std::ptr::null_mut()),
            filter_exclude_folders: HWND(std::ptr::null_mut()),
            filter_min_size: HWND(std::ptr::null_mut()),
            filter_max_size: HWND(std::ptr::null_mut()),
            preserve_ads: HWND(std::ptr::null_mut()),
            force_readonly: HWND(std::ptr::null_mut()),
            symlink_policy: HWND(std::ptr::null_mut()),
            on_completion: HWND(std::ptr::null_mut()),
            confirm_move: HWND(std::ptr::null_mut()),
            confirm_sync_delete: HWND(std::ptr::null_mut()),
            filter_from_date: HWND(std::ptr::null_mut()),
            filter_to_date: HWND(std::ptr::null_mut()),
            always_on_top: HWND(std::ptr::null_mut()),
            non_stop: HWND(std::ptr::null_mut()),
            estimate_mode: HWND(std::ptr::null_mut()),
            defender_bypass: HWND(std::ptr::null_mut()),
            hdd_mode: HWND(std::ptr::null_mut()),
            low_io: HWND(std::ptr::null_mut()),
            preallocate_space: HWND(std::ptr::null_mut()),
            at_verify_error: HWND(std::ptr::null_mut()),
            skip_empty_dirs: HWND(std::ptr::null_mut()),
            wipe_and_delete: HWND(std::ptr::null_mut()),
            serial_move: HWND(std::ptr::null_mut()),
            sync_delete_first: HWND(std::ptr::null_mut()),
            prevent_sleep: HWND(std::ptr::null_mut()),
            post_command: HWND(std::ptr::null_mut()),
            webhook_url: HWND(std::ptr::null_mut()),
            timestamp_tolerance: HWND(std::ptr::null_mut()),
            dst_grace: HWND(std::ptr::null_mut()),
            decimal_units: HWND(std::ptr::null_mut()),
            confirm_execute: HWND(std::ptr::null_mut()),
            ctrl_confirm: HWND(std::ptr::null_mut()),
            default_mode: HWND(std::ptr::null_mut()),
            file_log: HWND(std::ptr::null_mut()),
            hash_algo: HWND(std::ptr::null_mut()),
            verify_perfect: HWND(std::ptr::null_mut()),
            timestamp_1980: HWND(std::ptr::null_mut()),
            resume_1980: HWND(std::ptr::null_mut()),
            add_verify_info: HWND(std::ptr::null_mut()),
            log_src_hash: HWND(std::ptr::null_mut()),
            rate_includes_verify: HWND(std::ptr::null_mut()),
            io_unit_mb: HWND(std::ptr::null_mut()),
            overlap_io_num: HWND(std::ptr::null_mut()),
            no_overlap_removable: HWND(std::ptr::null_mut()),
            cpu_affinity: HWND(std::ptr::null_mut()),
            max_procs: HWND(std::ptr::null_mut()),
            no_wait_procs: HWND(std::ptr::null_mut()),
            parallel_drives: HWND(std::ptr::null_mut()),
            drive_groups: HWND(std::ptr::null_mut()),
            drive_list: HWND(std::ptr::null_mut()),
            drive_entries: Vec::new(),
            unc_policy: HWND(std::ptr::null_mut()),
            shared_open_dest: HWND(std::ptr::null_mut()),
            reproduce_hardlink: HWND(std::ptr::null_mut()),
            modified_name_same_dir: HWND(std::ptr::null_mut()),
            dst_mode: HWND(std::ptr::null_mut()),
            move_size_date: HWND(std::ptr::null_mut()),
            move_verify: HWND(std::ptr::null_mut()),
            delete_dirs_with_filter: HWND(std::ptr::null_mut()),
            nsa_wipe: HWND(std::ptr::null_mut()),
            info_update_span: HWND(std::ptr::null_mut()),
            history_count: HWND(std::ptr::null_mut()),
            error_log: HWND(std::ptr::null_mut()),
            log_acl_errors: HWND(std::ptr::null_mut()),
            log_ads_errors: HWND(std::ptr::null_mut()),
            open_log_dir: HWND(std::ptr::null_mut()),
            shell_sub_menu: HWND(std::ptr::null_mut()),
            shell_auto_close: HWND(std::ptr::null_mut()),
            shell_no_confirm_del: HWND(std::ptr::null_mut()),
            shell_no_top_win11: HWND(std::ptr::null_mut()),
            shell_copy_mode: HWND(std::ptr::null_mut()),
            speed_display_mode: HWND(std::ptr::null_mut()),
            large_fetch: HWND(std::ptr::null_mut()),

            shell_enable: HWND(std::ptr::null_mut()),
            shell_elevate_button: HWND(std::ptr::null_mut()),
            shell_rc_copy: HWND(std::ptr::null_mut()),
            shell_rc_delete: HWND(std::ptr::null_mut()),
            shell_rc_paste: HWND(std::ptr::null_mut()),
            shell_dd_copy: HWND(std::ptr::null_mut()),
            shell_dd_move: HWND(std::ptr::null_mut()),
            shell_dd_sub_menu: HWND(std::ptr::null_mut()),
            shell_hook_default_dd: HWND(std::ptr::null_mut()),
            shell_dd_confirm_every_time: HWND(std::ptr::null_mut()),
            shell_no_confirm_ops: HWND(std::ptr::null_mut()),
            shell_move_no_overwrite: HWND(std::ptr::null_mut()),
            shell_run_in_tasktray: HWND(std::ptr::null_mut()),

            balloon_notify: HWND(std::ptr::null_mut()),
            speed_src: HWND(std::ptr::null_mut()),
            speed_dest: HWND(std::ptr::null_mut()),
            speed_both: HWND(std::ptr::null_mut()),
            preset_balanced: HWND(std::ptr::null_mut()),
            preset_nvme: HWND(std::ptr::null_mut()),
            preset_hdd: HWND(std::ptr::null_mut()),
            preset_nas: HWND(std::ptr::null_mut()),
            preset_custom_badge: HWND(std::ptr::null_mut()),
            active_preset: crate::platform::settings::TransferPreset::Balanced,
            disk_aware_queue: HWND(std::ptr::null_mut()),
            preset_card_top_dip: 116,
            theme_mode_combo: HWND(std::ptr::null_mut()),
            font_family_combo: HWND(std::ptr::null_mut()),
            font_size_combo: HWND(std::ptr::null_mut()),
            font_preview_card: HWND(std::ptr::null_mut()),
            font_reset_btn: HWND(std::ptr::null_mut()),
    welcome_btn: HWND(std::ptr::null_mut()),
    ftp_resume_uploads: HWND(std::ptr::null_mut()),
    webhook_test_btn: HWND(std::ptr::null_mut()),
            font_preview_hfont: HFONT::default(),
            installed_font_families: Vec::new(),
            lan_transport_mode: HWND(std::ptr::null_mut()),
            lan_udp_fallback_tcp: HWND(std::ptr::null_mut()),
            lan_tcp_port: HWND(std::ptr::null_mut()),
            lan_share_code_port: HWND(std::ptr::null_mut()),
            lan_parallel_streams: HWND(std::ptr::null_mut()),
            lan_udp_mtu_payload: HWND(std::ptr::null_mut()),
            lan_udp_window_size: HWND(std::ptr::null_mut()),
            lan_udp_socket_buf_mb: HWND(std::ptr::null_mut()),
            lan_udp_sack_timeout_ms: HWND(std::ptr::null_mut()),
            lan_udp_max_retries: HWND(std::ptr::null_mut()),
            lan_udp_rate_limit_mbps: HWND(std::ptr::null_mut()),
            lan_multicast_enable: HWND(std::ptr::null_mut()),
            lan_beacon_interval_sec: HWND(std::ptr::null_mut()),
            lan_filter_virtual_nic: HWND(std::ptr::null_mut()),
            lan_require_pin: HWND(std::ptr::null_mut()),
            lan_auto_accept_trusted: HWND(std::ptr::null_mut()),
            lan_receive_confirm: HWND(std::ptr::null_mut()),
            lan_sha256_verify: HWND(std::ptr::null_mut()),
            lan_resume_scpart: HWND(std::ptr::null_mut()),
            lan_preallocate_file: HWND(std::ptr::null_mut()),
            lan_prevent_sleep: HWND(std::ptr::null_mut()),
            lan_auto_firewall: HWND(std::ptr::null_mut()),
            default_dest_dir: HWND(std::ptr::null_mut()),
            queue_when_busy: HWND(std::ptr::null_mut()),
            use_windows_file_icons: HWND(std::ptr::null_mut()),
            show_transfer_arrival_effect: HWND(std::ptr::null_mut()),
            auto_expand_speed_graph: HWND(std::ptr::null_mut()),
            render_mode_combo: HWND(std::ptr::null_mut()),
            developer_mode: HWND(std::ptr::null_mut()),
            shortcut_new_transfer: HWND(std::ptr::null_mut()),
            shortcut_open_settings: HWND(std::ptr::null_mut()),
            shortcut_toggle_console: HWND(std::ptr::null_mut()),
            shortcut_toggle_graph: HWND(std::ptr::null_mut()),
            shortcut_edit_path: HWND(std::ptr::null_mut()),
            lan_relay_mode: HWND(std::ptr::null_mut()),
            lan_relay_server: HWND(std::ptr::null_mut()),
            lan_cf_download_btn: HWND(std::ptr::null_mut()),
            lan_hotspot_password: HWND(std::ptr::null_mut()),
            lan_mobile_share_auto: HWND(std::ptr::null_mut()),
            lan_mobile_share_quick_save: HWND(std::ptr::null_mut()),
            lan_localsend_port: HWND(std::ptr::null_mut()),
        lan_google_folder: HWND(std::ptr::null_mut()),
        lan_google_sync_name: HWND(std::ptr::null_mut()),
            hud_overlay: HWND(std::ptr::null_mut()),
        }
    }
}

impl Drop for DialogContext {
    fn drop(&mut self) {
        if !self.font_preview_hfont.is_invalid() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.font_preview_hfont.0));
            }
            self.font_preview_hfont = HFONT::default();
        }
        delete_fonts(self);
        delete_brushes(self);
    }
}

// ---------------------------------------------------------------------------------------------
// Scale / color / font helpers
// ---------------------------------------------------------------------------------------------

fn px(context: &DialogContext, dip: i32) -> i32 {
    let d = context.dpi.max(96) as i32;
    (dip * d + 48) / 96
}

fn dip(context: &DialogContext, value: i32) -> i32 {
    let d = context.dpi.max(96) as i32;
    (value * 96 + d / 2) / d
}

fn to_color_ref(color: theme::Color) -> COLORREF {
    COLORREF(
        (((color.rgb >> 16) & 0xFF) as u32)
            | (((color.rgb >> 8) & 0xFF) as u32) << 8
            | ((color.rgb & 0xFF) as u32) << 16,
    )
}

/// Mirror of `HIGHCONTRASTW` (0x01 = HIGHCONTRASTON). Declared locally because the Windows crate
/// build used here does not enable `Win32_UI_Accessibility`.
#[repr(C)]
struct HighContrastInfo {
    cb_size: u32,
    dw_flags: u32,
    lpsz_default_scheme: PWSTR,
}

impl Default for HighContrastInfo {
    fn default() -> Self {
        Self {
            cb_size: 0,
            dw_flags: 0,
            lpsz_default_scheme: PWSTR::null(),
        }
    }
}

fn query_high_contrast_enabled() -> bool {
    let mut info = HighContrastInfo::default();
    info.cb_size = size_of::<HighContrastInfo>() as u32;
    // SAFETY: the structure is initialized with its size and lives for the call.
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            size_of::<HighContrastInfo>() as u32,
            Some(&mut info as *mut _ as *mut core::ffi::c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    ok.is_ok() && (info.dw_flags & 0x1) != 0
}

fn create_ui_font(family: &str, dpi: u32, size_dip: i32, weight: i32) -> HFONT {
    let wide: Vec<u16> = family.encode_utf16().chain(std::iter::once(0)).collect();
    let height = -(size_dip * dpi as i32 / 96);
    // SAFETY: the face-name string outlives the call; the GDI font object is owned by the caller.
    unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            weight as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            OUT_DEFAULT_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32,
            CLEARTYPE_QUALITY.0 as u32,
            DEFAULT_PITCH.0 as u32 | FF_SWISS.0 as u32,
            PCWSTR::from_raw(wide.as_ptr()),
        )
    }
}

fn delete_fonts(context: &mut DialogContext) {
    for font in [
        &mut context.body_font,
        &mut context.strong_font,
        &mut context.section_font,
        &mut context.caption_font,
        &mut context.title_font,
    ] {
        if !font.is_invalid() {
            // SAFETY: the font was created by CreateFontW and is deleted once.
            unsafe {
                let _ = DeleteObject(HGDIOBJ(font.0));
            }
            *font = HFONT::default();
        }
    }
}

fn create_fonts(context: &mut DialogContext) {
    delete_fonts(context);
    let family = theme::resolve_dwrite_font_family(
        &context.working.custom_font_name, crate::ui::i18n::current_language(),
    );
    let base = match context.working.custom_font_size {
        0 => K_BODY_SIZE_DIP,
        size => size.clamp(11, 24) as i32,
    };
    let make = |size, weight| create_ui_font(&family, context.dpi, base + size - K_BODY_SIZE_DIP, weight);
    context.body_font = make(K_BODY_SIZE_DIP, FW_NORMAL.0 as i32);
    context.strong_font = make(K_BODY_SIZE_DIP, FW_SEMIBOLD.0 as i32);
    context.section_font = make(K_SECTION_SIZE_DIP, FW_SEMIBOLD.0 as i32);
    context.caption_font = make(K_CAPTION_SIZE_DIP, FW_NORMAL.0 as i32);
    context.title_font = make(K_TITLE_SIZE_DIP, FW_SEMIBOLD.0 as i32);
}

fn delete_brushes(context: &mut DialogContext) {
    for brush in [
        &mut context.canvas_brush,
        &mut context.surface_brush,
        &mut context.sunken_brush,
        &mut context.accent_subtle_brush,
        &mut context.accent_brush,
        &mut context.border_brush,
    ] {
        if !brush.is_invalid() {
            // SAFETY: the brush was created by CreateSolidBrush and is deleted once.
            unsafe {
                let _ = DeleteObject(HGDIOBJ(brush.0));
            }
            *brush = HBRUSH::default();
        }
    }
}

fn rebuild_brushes(context: &mut DialogContext) {
    delete_brushes(context);
    context.high_contrast = query_high_contrast_enabled();
    let hc = context.high_contrast;
    let dark = context.dark;
    // SAFETY: GetSysColor has no preconditions.
    let system = |index| unsafe { COLORREF(GetSysColor(index)) };
    let canvas = if hc {
        system(COLOR_WINDOW)
    } else if dark {
        to_color_ref(theme::dark::K_CANVAS)
    } else {
        to_color_ref(theme::K_CANVAS)
    };
    let surface = if hc {
        system(COLOR_WINDOW)
    } else if dark {
        to_color_ref(theme::dark::K_SURFACE)
    } else {
        to_color_ref(theme::K_SURFACE)
    };
    let sunken = if hc {
        system(COLOR_WINDOW)
    } else if dark {
        to_color_ref(theme::dark::K_SURFACE_SUNKEN)
    } else {
        to_color_ref(theme::K_SURFACE_SUNKEN)
    };
    let accent_subtle = if hc {
        system(COLOR_HIGHLIGHT)
    } else if dark {
        to_color_ref(theme::dark::K_ACCENT_SUBTLE)
    } else {
        to_color_ref(theme::K_ACCENT_SUBTLE)
    };
    let accent = if hc {
        system(COLOR_HIGHLIGHT)
    } else if dark {
        to_color_ref(theme::dark::K_ACCENT)
    } else {
        to_color_ref(theme::K_ACCENT)
    };
    let border = if hc {
        system(COLOR_WINDOWFRAME)
    } else if dark {
        to_color_ref(theme::dark::K_BORDER_SUBTLE)
    } else {
        to_color_ref(theme::K_BORDER_SUBTLE)
    };
    // SAFETY: CreateSolidBrush allocates a GDI object owned by the context.
    unsafe {
        context.canvas_brush = CreateSolidBrush(canvas);
        context.surface_brush = CreateSolidBrush(surface);
        context.sunken_brush = CreateSolidBrush(sunken);
        context.accent_subtle_brush = CreateSolidBrush(accent_subtle);
        context.accent_brush = CreateSolidBrush(accent);
        context.border_brush = CreateSolidBrush(border);
    }
    context.colors = DialogColors {
        text_primary: if hc {
            system(COLOR_WINDOWTEXT)
        } else if dark {
            to_color_ref(theme::dark::K_TEXT_PRIMARY)
        } else {
            to_color_ref(theme::K_TEXT_PRIMARY)
        },
        text_secondary: if hc {
            system(COLOR_WINDOWTEXT)
        } else if dark {
            to_color_ref(theme::dark::K_TEXT_SECONDARY)
        } else {
            to_color_ref(theme::K_TEXT_SECONDARY)
        },
        danger: if hc {
            system(COLOR_WINDOWTEXT)
        } else if dark {
            to_color_ref(theme::dark::K_DANGER)
        } else {
            to_color_ref(theme::K_DANGER)
        },
        selected_text: if hc {
            system(COLOR_HIGHLIGHTTEXT)
        } else if dark {
            to_color_ref(theme::dark::K_TEXT_PRIMARY)
        } else {
            to_color_ref(theme::K_TEXT_PRIMARY)
        },
        border,
        accent,
    };
}

/// Parent-drawn page/footer chrome: a rounded surface card with the token radius.lg and a 1-DIP
/// borderSubtle stroke. Native controls stay on top; this only paints the background.
fn paint_rounded_card(
    dc: HDC,
    rect: &RECT,
    radius_px: i32,
    stroke_px: i32,
    fill: HBRUSH,
    border: COLORREF,
) {
    if dc.is_invalid() || fill.is_invalid() || rect.right <= rect.left || rect.bottom <= rect.top {
        return;
    }
    let inset = (stroke_px / 2).max(0);
    // SAFETY: the DC and brushes are live; the pen is deleted before returning.
    unsafe {
        let pen = CreatePen(PS_SOLID, stroke_px.max(1), border);
        let old_pen = SelectObject(
            dc,
            if pen.is_invalid() {
                GetStockObject(BLACK_PEN)
            } else {
                HGDIOBJ(pen.0)
            },
        );
        let old_brush = SelectObject(dc, HGDIOBJ(fill.0));
        let diameter = radius_px.max(0) * 2;
        let _ = RoundRect(
            dc,
            rect.left + inset,
            rect.top + inset,
            rect.right - inset,
            rect.bottom - inset,
            diameter,
            diameter,
        );
        SelectObject(dc, old_brush);
        SelectObject(dc, old_pen);
        if !pen.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(pen.0));
        }
    }
}

/// Selected text of a combo box, for the fields the shell paints itself.
fn combo_selected_text(combo: HWND) -> String {
    // SAFETY: the combo is live; the length query and the read use the same index.
    unsafe {
        let index = SendMessageW(combo, CB_GETCURSEL, WPARAM(0), LPARAM(0)).0 as i32;
        if index < 0 {
            return String::new();
        }
        let length = SendMessageW(
            combo,
            CB_GETLBTEXTLEN,
            WPARAM(index as usize),
            LPARAM(0),
        )
        .0;
        if length <= 0 {
            return String::new();
        }
        let mut buffer = vec![0u16; length as usize + 1];
        SendMessageW(
            combo,
            CB_GETLBTEXT,
            WPARAM(index as usize),
            LPARAM(buffer.as_mut_ptr() as isize),
        );
        String::from_utf16_lossy(&buffer[..length as usize])
    }
}

/// Fluent field chrome for a combo box's closed state.
///
/// Owner-drawing a combo only covers its **items**; the system still paints the classic white
/// frame and the square arrow button around them, which is what made the settings page look like
/// the old UI. Painting the closed field here gives it the same surface, 1-DIP border (accent when
/// focused) and chevron the rest of the shell uses.
fn paint_combo_field(context: &DialogContext, hwnd: HWND, dc: HDC) {
    if dc.is_invalid() || context.high_contrast {
        return;
    }
    let mut client = RECT::default();
    // SAFETY: the combo and DC are live; RECT is an out-parameter.
    unsafe {
        let _ = GetClientRect(hwnd, &mut client);
    }
    if client.right <= client.left || client.bottom <= client.top {
        return;
    }
    let focused = unsafe { GetFocus() } == hwnd;
    // SAFETY: the combo is live; GWL_STYLE only reads.
    let style = unsafe { GetWindowLongW(hwnd, GWL_STYLE) } as u32;
    let is_list = style & 0x0003 == 0x0003;
    // A drop-down list has no child window, so the whole field is ours. An editable combo owns an
    // EDIT child: exclude only the child's rect and fill the entire surrounding frame (top, left,
    // bottom margins AND the right arrow strip) so no stale pixels ever show along the edges.
    // SAFETY: the DC, hwnd, and brushes are live for the duration of the paint.
    unsafe {
        if is_list {
            let _ = FillRect(dc, &client, context.surface_brush);
        } else {
            let saved = SaveDC(dc);
            if let Ok(edit_child) = GetWindow(hwnd, GW_CHILD) {
                if !edit_child.is_invalid() {
                    let mut edit_rc = RECT::default();
                    if GetWindowRect(edit_child, &mut edit_rc).is_ok() {
                        let mut tl = POINT {
                            x: edit_rc.left,
                            y: edit_rc.top,
                        };
                        let mut br = POINT {
                            x: edit_rc.right,
                            y: edit_rc.bottom,
                        };
                        let _ = ScreenToClient(hwnd, &mut tl);
                        let _ = ScreenToClient(hwnd, &mut br);
                        let _ = ExcludeClipRect(dc, tl.x, tl.y, br.x, br.y);
                    }
                }
            }
            let _ = FillRect(dc, &client, context.surface_brush);
            if saved != 0 {
                let _ = RestoreDC(dc, saved);
            }
        }
    }
    paint_rounded_border(
        dc,
        &client,
        px(context, 4),
        px(context, 1),
        if focused {
            context.colors.accent
        } else {
            context.colors.border
        },
    );
    // SAFETY: the DC, font and brushes are live for the duration of the paint.
    unsafe {
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, context.colors.text_primary);
        if is_list {
            let text = combo_selected_text(hwnd);
            if !text.is_empty() {
                let mut wide = to_wide(&text);
                let mut text_rect = RECT {
                    left: client.left + px(context, 10),
                    right: client.right - px(context, 30),
                    top: client.top,
                    bottom: client.bottom,
                };
                let previous = SelectObject(dc, HGDIOBJ(context.body_font.0));
                draw_text_w(
                    dc,
                    &mut wide,
                    &mut text_rect,
                    DRAW_TEXT_FORMAT(DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0),
                );
                SelectObject(dc, previous);
            }
        }
        // Chevron: two strokes, matching the shell's caption glyphs.
        let centre_x = client.right - px(context, 15);
        let centre_y = (client.top + client.bottom) / 2;
        let half = px(context, 4).max(2);
        let drop = px(context, 2).max(1);
        let pen = CreatePen(
            PS_SOLID,
            px(context, 1).max(1),
            context.colors.text_secondary,
        );
        let previous_pen = SelectObject(
            dc,
            if pen.is_invalid() {
                GetStockObject(BLACK_PEN)
            } else {
                HGDIOBJ(pen.0)
            },
        );
        let points = [
            POINT {
                x: centre_x - half,
                y: centre_y - drop,
            },
            POINT {
                x: centre_x,
                y: centre_y + drop,
            },
            POINT {
                x: centre_x + half,
                y: centre_y - drop,
            },
        ];
        let _ = Polyline(dc, &points);
        SelectObject(dc, previous_pen);
        if !pen.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(pen.0));
        }
    }
}

/// Page heading of the Fluent settings page: `(title, subtitle)`.
fn page_heading(page: i32) -> (&'static str, &'static str) {
    let (title, subtitle) = match page {
        PAGE_TRANSFER => ("settings.tab.transfer", "settings.page.transfer.desc"),
        PAGE_FILTERS => ("settings.tab.filters", "settings.page.filters.desc"),
        PAGE_FILESYSTEM => ("settings.tab.filesystem", "settings.page.filesystem.desc"),
        PAGE_BEHAVIOR => ("settings.tab.behavior", "settings.page.behavior.desc"),
        PAGE_INTEGRATION => ("settings.tab.integration", "settings.page.integration.desc"),
        PAGE_ADVANCED => ("settings.tab.advanced", "settings.page.advanced.desc"),
        PAGE_FONT_TYPOGRAPHY => ("settings.page.font", "settings.page.font.subtitle"),
        PAGE_LAN_P2P => ("settings.page.lan_p2p", "settings.page.lan_p2p.subtitle"),
        PAGE_REMOTE_SITES => ("settings.nav.remote_sites", "settings.sub.remote_sites"),
        _ => ("settings.tab.general", "settings.page.general.desc"),
    };
    (t(title), crate::ui::i18n::tf(subtitle))
}

/// Draws the page title and subtitle at the top of the scrolling page content.
fn paint_page_heading(context: &DialogContext, dc: HDC) {
    if dc.is_invalid() {
        return;
    }
    let (title, subtitle) = page_heading(context.page_index);
    let mut client = RECT::default();
    // SAFETY: the page window is live; RECT is an out-parameter.
    unsafe {
        let _ = GetClientRect(context.page, &mut client);
    }
    let left = px(context, K_PAGE_PADDING_DIP);
    let right = (client.right - px(context, K_PAGE_PADDING_DIP)).max(left + 1);
    let top = px(context, K_PAGE_PADDING_DIP) - context.scroll_px;
    if top + px(context, K_PAGE_TITLE_BLOCK_DIP) < 0 {
        return;
    }
    // SAFETY: the DC and fonts are live for the message; the font is restored afterwards.
    unsafe {
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, context.colors.text_primary);
        let mut wide = to_wide(title);
        let mut rect = RECT {
            left,
            top,
            right,
            bottom: top + px(context, 34),
        };
        let previous = SelectObject(dc, HGDIOBJ(context.title_font.0));
        draw_text_w(
            dc,
            &mut wide,
            &mut rect,
            DRAW_TEXT_FORMAT(DT_LEFT.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0 | DT_END_ELLIPSIS.0),
        );
        SelectObject(dc, previous);
        SetTextColor(dc, context.colors.text_secondary);
        let mut wide = to_wide(subtitle);
        let mut rect = RECT {
            left,
            top: rect.bottom + px(context, 2),
            right,
            bottom: rect.bottom + px(context, 4) + px(context, K_CAPTION_HEIGHT_DIP),
        };
        let previous = SelectObject(dc, HGDIOBJ(context.body_font.0));
        draw_text_w(
            dc,
            &mut wide,
            &mut rect,
            DRAW_TEXT_FORMAT(DT_LEFT.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0 | DT_END_ELLIPSIS.0),
        );
        SelectObject(dc, previous);
    }
}

/// True when `child` is one of the page's section headers or captions (they sit on the canvas, not on a card).
fn is_section_control(context: &DialogContext, child: HWND) -> bool {
    context
        .page_controls
        .iter()
        .any(|record| {
            record.hwnd == child
                && (record.kind == FieldKind::Section || record.kind == FieldKind::Caption)
        })
}

/// True when `child` is a muted subtitle line inside a row card.
fn is_subtitle_control(context: &DialogContext, child: HWND) -> bool {
    context
        .page_controls
        .iter()
        .any(|record| record.hwnd == child && record.kind == FieldKind::RowSubtitle)
}

/// Hollow rounded outline: the stroke only, so a field's interior (and any child window inside it)
/// keeps its own pixels.
fn paint_rounded_border(dc: HDC, rect: &RECT, radius_px: i32, stroke_px: i32, color: COLORREF) {
    if dc.is_invalid() || rect.right <= rect.left || rect.bottom <= rect.top {
        return;
    }
    let inset = (stroke_px / 2).max(0);
    // SAFETY: the DC lives for the message; the pen and stock brush are restored afterwards.
    unsafe {
        let pen = CreatePen(PS_SOLID, stroke_px.max(1), color);
        let old_pen = SelectObject(
            dc,
            if pen.is_invalid() {
                GetStockObject(BLACK_PEN)
            } else {
                HGDIOBJ(pen.0)
            },
        );
        let old_brush = SelectObject(dc, GetStockObject(NULL_BRUSH));
        let diameter = radius_px.max(0) * 2;
        let _ = RoundRect(
            dc,
            rect.left + inset,
            rect.top + inset,
            rect.right - inset,
            rect.bottom - inset,
            diameter,
            diameter,
        );
        SelectObject(dc, old_brush);
        SelectObject(dc, old_pen);
        if !pen.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(pen.0));
        }
    }
}


/// Queries the effective DPI for a window, falling back to the screen DPI like the C++ helper.
fn query_dialog_dpi(window: HWND) -> u32 {
    type GetDpiForWindowFn = unsafe extern "system" fn(HWND) -> u32;
    // SAFETY: user32 is always loaded; the procedure is only called when present (Win10 1607+).
    unsafe {
        if let Ok(user32) = GetModuleHandleW(w!("user32.dll")) {
            if let Some(proc) = GetProcAddress(user32, windows::core::s!("GetDpiForWindow")) {
                let get_dpi: GetDpiForWindowFn = std::mem::transmute(proc);
                let dpi = get_dpi(window);
                if dpi != 0 {
                    return dpi;
                }
            }
        }
    }
    // SAFETY: GetDC/ReleaseDC are balanced; GetDeviceCaps reads the vertical DPI.
    unsafe {
        let dc = GetDC(window);
        if dc.is_invalid() {
            return 96;
        }
        let dpi = GetDeviceCaps(dc, LOGPIXELSY);
        ReleaseDC(window, dc);
        if dpi <= 0 {
            96
        } else {
            dpi as u32
        }
    }
}

fn get_work_area_px(owner: HWND) -> RECT {
    // SAFETY: GetSystemMetrics and the monitor query have no preconditions.
    unsafe {
        let mut work = RECT {
            left: 0,
            top: 0,
            right: GetSystemMetrics(SM_CXSCREEN),
            bottom: GetSystemMetrics(SM_CYSCREEN),
        };
        let reference = if owner.is_invalid() {
            windows::Win32::UI::WindowsAndMessaging::GetDesktopWindow()
        } else {
            owner
        };
        let mut monitor = MONITORINFO::default();
        monitor.cbSize = size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(
            MonitorFromWindow(reference, MONITOR_DEFAULTTONEAREST),
            &mut monitor,
        )
        .as_bool()
        {
            work = monitor.rcWork;
        }
        work
    }
}

/// Contract 3.11 work-area clamp: default 780x560 DIP, minimum 600x420 DIP.
fn compute_initial_client_dip(work_width_dip: i32, work_height_dip: i32) -> (i32, i32) {
    let mut width = 780.0f32;
    let mut height = 560.0f32;
    if work_width_dip < 780 {
        width = (work_width_dip as f32)
            .min((600.0f32).max((780.0f32).min(work_width_dip as f32 - 40.0)));
    }
    if work_height_dip < 560 {
        height = (work_height_dip as f32)
            .min((420.0f32).max((560.0f32).min(work_height_dip as f32 - 40.0)));
    }
    (
        (width.round() as i32).max(1),
        (height.round() as i32).max(1),
    )
}

fn compute_metrics(
    context: &DialogContext,
    client_width_px: i32,
    client_height_px: i32,
) -> Metrics {
    let mut metrics = Metrics::default();
    metrics.width_dip = dip(context, client_width_px);
    metrics.height_dip = dip(context, client_height_px);
    let compact = metrics.width_dip < 760 || metrics.height_dip < 560;
    metrics.pad = if context.is_embedded {
        24
    } else if compact {
        12
    } else {
        16
    };
    let pad_top = if context.is_embedded { 8 } else { metrics.pad };
    let pad_bottom = if context.is_embedded { 16 } else { metrics.pad };
    let back_strip = if context.is_embedded { 24 } else { 0 };
    metrics.nav_w = if compact { 196 } else { 224 };
    metrics.footer_h = K_FOOTER_HEIGHT_DIP;
    metrics.footer_y = metrics.height_dip - pad_bottom - metrics.footer_h;
    let gap = if compact { 24 } else { 8 };
    metrics.nav_x = metrics.pad;
    metrics.nav_y = pad_top;
    metrics.nav_h = (metrics.footer_y - gap - metrics.nav_y).max(0);
    metrics.page_x = metrics.pad + metrics.nav_w + 16;
    metrics.page_y = pad_top + back_strip;
    metrics.page_w = (metrics.width_dip - metrics.pad - metrics.page_x).max(0);
    metrics.page_h = (metrics.footer_y - gap - metrics.page_y).max(0);
    metrics.label_w =
        K_LABEL_COLUMN_DIP.min((140).max(metrics.page_w - (K_PAGE_PADDING_DIP * 2) - 180));
    metrics.restore_x = metrics.pad;
    metrics.restore_w = K_RESTORE_WIDTH_DIP;
    metrics.pill_w = 128;
    metrics.pill_x = metrics.width_dip - metrics.pad - metrics.pill_w;
    metrics.error_x = metrics.restore_x + metrics.restore_w + 12;
    let raw_error_w = (metrics.pill_x - 12 - metrics.error_x).max(0);
    metrics.error_w = if raw_error_w < 60 { 0 } else { raw_error_w };
    metrics
}

fn embedded_back_rect_px(context: &DialogContext) -> RECT {
    if !context.is_embedded {
        return RECT::default();
    }
    RECT {
        left: px(context, context.layout.nav_x),
        top: px(context, context.layout.nav_y),
        right: px(context, context.layout.nav_x + 108),
        bottom: px(context, context.layout.nav_y + 28),
    }
}

/// Writes an optional `YYYY-MM-DD` string into a Fluent owner-drawn date button.
fn set_date_picker_str(hwnd: HWND, date_str: &str) {
    if hwnd.is_invalid() {
        return;
    }
    let trimmed = date_str.trim();
    let label = if trimmed.is_empty() {
        crate::ui::i18n::tf("settings.filter.date_unset").to_string()
    } else {
        trimmed.to_string()
    };
    set_window_text(hwnd, &label);
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(hwnd, None, BOOL(1));
    }
}

/// Reads an optional `YYYY-MM-DD` string from a Fluent owner-drawn date button.
fn get_date_picker_str(hwnd: HWND) -> String {
    if hwnd.is_invalid() {
        return String::new();
    }
    let txt = get_window_text(hwnd);
    let trimmed = txt.trim();
    let parts: Vec<&str> = trimmed.split('-').collect();
    if parts.len() == 3
        && parts[0].len() == 4
        && parts[1].len() == 2
        && parts[2].len() == 2
        && parts.iter().all(|p| p.chars().all(|c| c.is_ascii_digit()))
    {
        trimmed.to_string()
    } else {
        String::new()
    }
}

/// Computes `YYYY-MM-DD` for `days_ago` days before today (local time).
fn local_date_days_ago(days_ago: i64) -> String {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::System::SystemInformation::GetLocalTime;
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToFileTime};
    unsafe {
        let now = GetLocalTime();
        let mut ft = FILETIME::default();
        if SystemTimeToFileTime(&now, &mut ft).is_ok() {
            let ticks = ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64);
            let delta = (days_ago.max(0) as u64) * 86_400 * 10_000_000;
            let target = ticks.saturating_sub(delta);
            let ft2 = FILETIME {
                dwLowDateTime: target as u32,
                dwHighDateTime: (target >> 32) as u32,
            };
            let mut st2 = SYSTEMTIME::default();
            if FileTimeToSystemTime(&ft2, &mut st2).is_ok() {
                return format!("{:04}-{:02}-{:02}", st2.wYear, st2.wMonth, st2.wDay);
            }
        }
        format!("{:04}-{:02}-{:02}", now.wYear, now.wMonth, now.wDay)
    }
}

/// Closes any open ComboBox dropdown on the current settings page so popups never float during scroll.
fn close_open_combos(context: &DialogContext) {
    for record in &context.page_controls {
        if record.page == context.page_index && !record.hwnd.is_invalid() {
            let mut cls = [0u16; 32];
            let len = unsafe { GetClassNameW(record.hwnd, &mut cls) };
            if len > 0 {
                let name = String::from_utf16_lossy(&cls[..len as usize]);
                if name.eq_ignore_ascii_case("ComboBox") {
                    unsafe {
                        let _ = SendMessageW(record.hwnd, CB_SHOWDROPDOWN_MSG, WPARAM(0), LPARAM(0));
                    }
                }
            }
        }
    }
}

fn scrollbar_width_dip(context: &DialogContext) -> i32 {
    // SAFETY: GetSystemMetrics has no preconditions.
    dip(context, unsafe { GetSystemMetrics(SM_CXVSCROLL) })
}

// ---------------------------------------------------------------------------------------------
// Settings <-> controls (same fields, same validation, same semantics as before)
// ---------------------------------------------------------------------------------------------

fn fill_policy_combo(combo: HWND, policy: crate::core::types::ConflictPolicy) {
    use crate::core::types::ConflictPolicy;
    let labels = [
        to_wide(t("policy.overwrite")),
        to_wide(t("policy.older_or_diff")),
        to_wide(t("policy.skip")),
        to_wide(t("policy.rename")),
        to_wide(t("policy.ask")),
    ];
    // SAFETY: the combo is a live child window.
    unsafe {
        SendMessageW(combo, CB_RESETCONTENT, WPARAM(0), LPARAM(0));
        for label in &labels {
            SendMessageW(combo, CB_ADDSTRING, WPARAM(0), LPARAM(label.as_ptr() as isize));
        }
    }
    let index = match policy {
        ConflictPolicy::Overwrite => 0,
        ConflictPolicy::OverwriteIfOlderOrDiff => 1,
        ConflictPolicy::Skip => 2,
        ConflictPolicy::Rename => 3,
        ConflictPolicy::Ask => 4,
    };
    // SAFETY: the combo is a live child window.
    unsafe {
        SendMessageW(combo, CB_SETCURSEL, WPARAM(index), LPARAM(0));
    }
}

fn fill_symlink_combo(combo: HWND, policy: crate::core::types::SymlinkPolicy) {
    use crate::core::types::SymlinkPolicy;
    let labels = [
        to_wide(t("settings.fs.symlink_skip")),
        to_wide(t("settings.fs.symlink_link")),
        to_wide(t("settings.fs.symlink_follow")),
    ];
    // SAFETY: the combo is a live child window.
    unsafe {
        SendMessageW(combo, CB_RESETCONTENT, WPARAM(0), LPARAM(0));
        for label in &labels {
            SendMessageW(combo, CB_ADDSTRING, WPARAM(0), LPARAM(label.as_ptr() as isize));
        }
        let index = match policy {
            SymlinkPolicy::CopyAsLink => 1,
            SymlinkPolicy::Follow => 2,
            _ => 0,
        };
        SendMessageW(combo, CB_SETCURSEL, WPARAM(index), LPARAM(0));
    }
}

fn fill_completion_combo(combo: HWND, action: crate::core::types::CompletionAction) {
    use crate::core::types::CompletionAction;
    let labels = [
        to_wide(t("settings.auto.action_none")),
        to_wide(t("settings.auto.action_notify")),
        to_wide(t("settings.auto.action_run_command")),
        to_wide(t("settings.auto.action_sleep")),
        to_wide(t("settings.auto.action_shutdown")),
    ];
    // SAFETY: the combo is a live child window.
    unsafe {
        SendMessageW(combo, CB_RESETCONTENT, WPARAM(0), LPARAM(0));
        for label in &labels {
            SendMessageW(combo, CB_ADDSTRING, WPARAM(0), LPARAM(label.as_ptr() as isize));
        }
        let index = match action {
            CompletionAction::None => 0,
            CompletionAction::Notify => 1,
            CompletionAction::RunCommand => 2,
            CompletionAction::Sleep => 3,
            CompletionAction::Shutdown => 4,
        };
        SendMessageW(combo, CB_SETCURSEL, WPARAM(index), LPARAM(0));
    }
}

fn fill_hdd_combo(combo: HWND, mode: &str) {
    let labels = [
        to_wide(t("settings.drive.hdd_auto")),
        to_wide(t("settings.drive.hdd_same")),
        to_wide(t("settings.drive.hdd_diff")),
    ];
    // SAFETY: the combo is a live child window.
    unsafe {
        SendMessageW(combo, CB_RESETCONTENT, WPARAM(0), LPARAM(0));
        for label in &labels {
            SendMessageW(combo, CB_ADDSTRING, WPARAM(0), LPARAM(label.as_ptr() as isize));
        }
        let index = match mode.to_ascii_lowercase().as_str() {
            "same_hdd" => 1,
            "diff_hdd" => 2,
            _ => 0,
        };
        SendMessageW(combo, CB_SETCURSEL, WPARAM(index), LPARAM(0));
    }
}

fn fill_default_mode_combo(combo: HWND, current_label: &str) {
    // SAFETY: the combo is a live child window; the wide buffers outlive each synchronous call.
    unsafe {
        SendMessageW(combo, CB_RESETCONTENT, WPARAM(0), LPARAM(0));
        let mut selected = 1usize;
        for (index, mode) in crate::core::types::TransferMode::ALL.iter().enumerate() {
            let label = to_wide(&crate::ui::main_window::MainWindow::transfer_mode_display_name(*mode));
            SendMessageW(combo, CB_ADDSTRING, WPARAM(0), LPARAM(label.as_ptr() as isize));
            if mode.label() == current_label {
                selected = index;
            }
        }
        SendMessageW(combo, CB_SETCURSEL, WPARAM(selected), LPARAM(0));
    }
}

fn fill_at_verify_error_combo(combo: HWND, mode: &str) {
    let labels = [
        to_wide(t("settings.verify.action_rename")),
        to_wide(t("settings.verify.action_delete")),
        to_wide(t("settings.verify.action_timestamp1980")),
        to_wide(t("settings.verify.action_none")),
    ];
    // SAFETY: the combo is a live child window.
    unsafe {
        SendMessageW(combo, CB_RESETCONTENT, WPARAM(0), LPARAM(0));
        for label in &labels {
            SendMessageW(combo, CB_ADDSTRING, WPARAM(0), LPARAM(label.as_ptr() as isize));
        }
        let index = match mode.to_ascii_lowercase().as_str() {
            "delete" => 1,
            "timestamp1980" => 2,
            "none" | "noaction" => 3,
            _ => 0,
        };
        SendMessageW(combo, CB_SETCURSEL, WPARAM(index), LPARAM(0));
    }
}

fn fill_verbosity_combo(combo: HWND, verbosity: i32) {
    // SAFETY: the combo is a live child window.
    unsafe {
        SendMessageW(combo, CB_RESETCONTENT, WPARAM(0), LPARAM(0));
        for level in 0..=3 {
            let text = format!("{level}");
            let wide = to_wide(&text);
            SendMessageW(
                combo,
                CB_ADDSTRING,
                WPARAM(0),
                LPARAM(wide.as_ptr() as isize),
            );
        }
        SendMessageW(
            combo,
            CB_SETCURSEL,
            WPARAM(verbosity.clamp(0, 3) as usize),
            LPARAM(0),
        );
    }
}

fn fill_hash_algo_combo(combo: HWND, current: &str) {
    if combo.is_invalid() {
        return;
    }
    use crate::core::hash::HashAlgo;
    unsafe {
        let _ = SendMessageW(combo, CB_RESETCONTENT, WPARAM(0), LPARAM(0));
        let mut selected = 0usize;
        for (index, algo) in HashAlgo::ALL.iter().enumerate() {
            let label = to_wide(algo.label());
            let _ = SendMessageW(combo, CB_ADDSTRING, WPARAM(0), LPARAM(label.as_ptr() as isize));
            if algo.key().eq_ignore_ascii_case(current) || algo.label().eq_ignore_ascii_case(current) {
                selected = index;
            }
        }
        let _ = SendMessageW(combo, CB_SETCURSEL, WPARAM(selected), LPARAM(0));
    }
}

fn fill_verify_perfect_combo(combo: HWND, perfect: bool) {
    if combo.is_invalid() {
        return;
    }
    let labels = [
        to_wide(t("settings.verify.mode_conventional")),
        to_wide(t("settings.verify.mode_perfect")),
    ];
    unsafe {
        let _ = SendMessageW(combo, CB_RESETCONTENT, WPARAM(0), LPARAM(0));
        for label in &labels {
            let _ = SendMessageW(combo, CB_ADDSTRING, WPARAM(0), LPARAM(label.as_ptr() as isize));
        }
        let _ = SendMessageW(combo, CB_SETCURSEL, WPARAM(if perfect { 1 } else { 0 }), LPARAM(0));
    }
}

fn fill_cpu_affinity_combo(combo: HWND, current: &str) {
    if combo.is_invalid() {
        return;
    }
    let labels = [
        to_wide(t("settings.cpu.affinity_none")),
        to_wide(t("settings.cpu.affinity_one")),
        to_wide(t("settings.cpu.affinity_separate")),
    ];
    unsafe {
        let _ = SendMessageW(combo, CB_RESETCONTENT, WPARAM(0), LPARAM(0));
        for label in &labels {
            let _ = SendMessageW(combo, CB_ADDSTRING, WPARAM(0), LPARAM(label.as_ptr() as isize));
        }
        let index = match current.to_ascii_lowercase().as_str() {
            "one" => 1,
            "separate" => 2,
            _ => 0,
        };
        let _ = SendMessageW(combo, CB_SETCURSEL, WPARAM(index), LPARAM(0));
    }
}

fn fill_dst_mode_combo(combo: HWND, current: u32) {
    if combo.is_invalid() {
        return;
    }
    let labels = [
        to_wide(t("settings.copy.dst_disallow")),
        to_wide(t("settings.copy.dst_fat")),
        to_wide(t("settings.copy.dst_always")),
    ];
    unsafe {
        let _ = SendMessageW(combo, CB_RESETCONTENT, WPARAM(0), LPARAM(0));
        for label in &labels {
            let _ = SendMessageW(combo, CB_ADDSTRING, WPARAM(0), LPARAM(label.as_ptr() as isize));
        }
        let _ = SendMessageW(combo, CB_SETCURSEL, WPARAM(current.min(2) as usize), LPARAM(0));
    }
}

fn fill_unc_policy_combo(combo: HWND, current: u32) {
    if combo.is_invalid() {
        return;
    }
    let labels = [
        to_wide(t("settings.drive.unc_share")),
        to_wide(t("settings.drive.unc_server")),
        to_wide(t("settings.drive.unc_all")),
    ];
    unsafe {
        let _ = SendMessageW(combo, CB_RESETCONTENT, WPARAM(0), LPARAM(0));
        for label in &labels {
            let _ = SendMessageW(combo, CB_ADDSTRING, WPARAM(0), LPARAM(label.as_ptr() as isize));
        }
        let _ = SendMessageW(combo, CB_SETCURSEL, WPARAM(current.min(2) as usize), LPARAM(0));
    }
}

fn fill_info_update_span_combo(combo: HWND, current_ms: u32) {
    if combo.is_invalid() {
        return;
    }
    let options = [("250 ms", 250), ("500 ms", 500), ("1000 ms", 1000)];
    unsafe {
        let _ = SendMessageW(combo, CB_RESETCONTENT, WPARAM(0), LPARAM(0));
        let mut selected = 1usize;
        for (index, (label, ms)) in options.iter().enumerate() {
            let wide = to_wide(label);
            let _ = SendMessageW(combo, CB_ADDSTRING, WPARAM(0), LPARAM(wide.as_ptr() as isize));
            if *ms == current_ms {
                selected = index;
            }
        }
        let _ = SendMessageW(combo, CB_SETCURSEL, WPARAM(selected), LPARAM(0));
    }
}

fn fill_speed_display_mode_combo(combo: HWND, current: u32) {
    if combo.is_invalid() {
        return;
    }
    let labels = [
        to_wide(t("settings.misc.speed_total")),
        to_wide(t("settings.misc.speed_src")),
        to_wide(t("settings.misc.speed_dest")),
        to_wide(t("settings.misc.speed_both")),
    ];
    unsafe {
        let _ = SendMessageW(combo, CB_RESETCONTENT, WPARAM(0), LPARAM(0));
        for label in &labels {
            let _ = SendMessageW(combo, CB_ADDSTRING, WPARAM(0), LPARAM(label.as_ptr() as isize));
        }
        let _ = SendMessageW(combo, CB_SETCURSEL, WPARAM(current.min(3) as usize), LPARAM(0));
    }
}

fn fill_shell_copy_mode_combo(combo: HWND, current_label: &str) {
    if combo.is_invalid() {
        return;
    }
    unsafe {
        let _ = SendMessageW(combo, CB_RESETCONTENT, WPARAM(0), LPARAM(0));
        let mut selected = 1usize;
        for (index, mode) in crate::core::types::TransferMode::ALL.iter().enumerate() {
            let label = to_wide(&crate::ui::main_window::MainWindow::transfer_mode_display_name(*mode));
            let _ = SendMessageW(combo, CB_ADDSTRING, WPARAM(0), LPARAM(label.as_ptr() as isize));
            if mode.label() == current_label {
                selected = index;
            }
        }
        let _ = SendMessageW(combo, CB_SETCURSEL, WPARAM(selected), LPARAM(0));
    }
}

fn set_checked(control: HWND, checked: bool) {
    if control.is_invalid() {
        return;
    }
    // SAFETY: the button is a live child window.
    unsafe {
        SendMessageW(
            control,
            BM_SETCHECK,
            WPARAM(if checked {
                BST_CHECKED.0 as usize
            } else {
                BST_UNCHECKED.0 as usize
            }),
            LPARAM(0),
        );
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(control, None, true);
    }
}

fn is_checked(control: HWND) -> bool {
    if control.is_invalid() {
        return false;
    }
    // SAFETY: the button is a live child window.
    unsafe { SendMessageW(control, BM_GETCHECK, WPARAM(0), LPARAM(0)).0 as u32 == BST_CHECKED.0 }
}

fn update_shell_status(context: &mut DialogContext) {
    let installed = ShellIntegration::is_installed();
    set_checked(context.shell_enable, installed);
    if context.shell_status.is_invalid() {
        return;
    }
    let text = if installed {
        t("settings.integration.status_installed")
    } else {
        t("settings.integration.status_not_installed")
    };
    let wide = to_wide(text);
    // SAFETY: the static control is live; the string outlives the call.
    unsafe {
        let _ = SetWindowTextW(context.shell_status, PCWSTR::from_raw(wide.as_ptr()));
    }
}

fn set_window_text(control: HWND, text: &str) {
    let wide = to_wide(text);
    // SAFETY: the control is live and the string outlives the call.
    unsafe {
        let _ = SetWindowTextW(control, PCWSTR::from_raw(wide.as_ptr()));
        let _ = SendMessageW(control, CB_SETEDITSEL, WPARAM(0), LPARAM(0xFFFF_0000_u32 as isize));
        let _ = SendMessageW(control, EM_SETSEL, WPARAM(usize::MAX), LPARAM(-1));
    }
}

fn get_window_text(control: HWND) -> String {
    if control.is_invalid() {
        return String::new();
    }
    let length = unsafe { GetWindowTextLengthW(control) }.max(0) as usize;
    if length == 0 {
        return String::new();
    }
    let mut buffer = vec![0u16; length + 1];
    // SAFETY: the control is live; the buffer is large enough for the text + NUL.
    let written = unsafe { GetWindowTextW(control, &mut buffer) }.max(0) as usize;
    String::from_utf16_lossy(&buffer[..written.min(length)])
}

fn fill_language_combo(control: HWND, current_code: &str) {
    if control.is_invalid() {
        return;
    }
    unsafe {
        let _ = SendMessageW(control, CB_RESETCONTENT, WPARAM(0), LPARAM(0));
        let mut selected_idx = 0;
        for (idx, lang) in Language::ALL.iter().enumerate() {
            let wide = to_wide(lang.display_name());
            let _ = SendMessageW(control, CB_ADDSTRING, WPARAM(0), LPARAM(wide.as_ptr() as isize));
            if lang.code().eq_ignore_ascii_case(current_code) {
                selected_idx = idx;
            }
        }
        let _ = SendMessageW(control, CB_SETCURSEL, WPARAM(selected_idx), LPARAM(0));
    }
}

fn populate_presets(combo: HWND, presets: &[&str]) {
    if combo.is_invalid() {
        return;
    }
    unsafe {
        let _ = SendMessageW(combo, CB_RESETCONTENT, WPARAM(0), LPARAM(0));
        for p in presets {
            let wide = to_wide(p);
            let _ = SendMessageW(combo, CB_ADDSTRING, WPARAM(0), LPARAM(wide.as_ptr() as isize));
        }
    }
}

fn apply_to_controls(context: &mut DialogContext, settings: &Settings) {
    context.suppress_autosave = true;
    context.policy_touched = false;
    fill_language_combo(context.language, &settings.language);
    let workers_str = if settings.workers == 0 {
        "0 (Auto)".to_string()
    } else {
        format!("{}", settings.workers)
    };
    set_window_text(context.workers, &workers_str);
    let buffer_str = format!("{}", settings.buffer_bytes / (1024 * 1024));
    set_window_text(context.buffer, &buffer_str);
    let small_file_str = if settings.small_file_bytes == 0 {
        "0 (Disabled)".to_string()
    } else {
        format!("{}", settings.small_file_bytes / 1024)
    };
    set_window_text(context.small_file, &small_file_str);
    fill_policy_combo(context.policy, settings.default_conflict_policy);
    set_checked(context.verify, settings.verify_by_default);
    set_checked(context.timestamps, settings.preserve_timestamps);
    set_checked(context.attributes, settings.preserve_attributes);
    set_checked(context.acl, settings.preserve_acl);
    set_checked(context.owner_check, settings.preserve_owner);
    set_checked(context.minimize, settings.minimize_to_tray);
    set_checked(context.close_to_tray, settings.close_to_tray);
    set_checked(context.start_with_windows, settings.start_with_windows);
    set_checked(context.start_minimized_to_tray, settings.start_minimized_to_tray);
    set_checked(context.single_click_tray_toggle, settings.single_click_tray_toggle);
    set_checked(context.confirm_exit_during_transfer, settings.confirm_exit_during_transfer);
    set_checked(context.open_dest_on_complete, settings.open_dest_on_complete);
    set_checked(context.auto_clear_completed, settings.auto_clear_completed);
    set_checked(context.remember_last_tab, settings.remember_last_tab);
    set_checked(context.clipboard_quick_paste_prompt, settings.clipboard_quick_paste_prompt);
    set_checked(context.global_hotkey_enabled, settings.global_hotkey_enabled);
    set_window_text(context.global_hotkey, &settings.global_hotkey);
    set_checked(context.notifications, settings.show_notifications);
    set_checked(context.completion_sound, settings.play_sounds);
    set_checked(context.check_updates, settings.check_for_updates);
    let log_path_display = if settings.log_path.trim().is_empty() {
        Settings::default_log_path()
    } else {
        settings.log_path.clone()
    };
    set_window_text(context.log_path, &log_path_display);
    fill_verbosity_combo(context.log_verbosity, settings.log_verbosity);
    set_window_text(context.retry, &format!("{}", settings.retry_count));
    set_window_text(
        context.timeout,
        &format!("{}", settings.network_timeout_ms / 1000),
    );
    set_window_text(context.feed_url, &settings.update_feed_url);
    update_shell_status(context);

    // Stage 3 Performance
    set_checked(context.disk_aware_queue, settings.disk_aware_queue);
    refresh_preset_buttons(
        context,
        crate::platform::settings::TransferPreset::detect(settings),
    );
    set_checked(context.direct_io, settings.direct_io_enabled);
    set_window_text(
        context.direct_io_thresh,
        &format!("{}", settings.direct_io_threshold_bytes / (1024 * 1024)),
    );
    set_checked(context.write_through, settings.write_through);
    let speed_str = if settings.speed_limit_bytes_per_sec == 0 {
        "0 (Unlimited)".to_string()
    } else {
        format!("{}", settings.speed_limit_bytes_per_sec / (1024 * 1024))
    };
    set_window_text(context.speed_limit, &speed_str);

    // Stage 3 Filters
    set_window_text(context.filter_include, &settings.filter_include_files);
    set_window_text(context.filter_exclude, &settings.filter_exclude_files);
    set_window_text(context.filter_exclude_folders, &settings.filter_exclude_folders);
    unsafe {
        for edit in [
            context.filter_include,
            context.filter_exclude,
            context.filter_exclude_folders,
        ] {
            if !edit.is_invalid() {
                let _ = SendMessageW(edit, EM_SETSEL_MSG, WPARAM(0), LPARAM(0));
            }
        }
    }
    let min_kib_str = format!("{}", settings.filter_min_size_bytes / 1024);
    set_window_text(context.filter_min_size, &min_kib_str);
    let max_mib_str = format!("{}", settings.filter_max_size_bytes / (1024 * 1024));
    set_window_text(context.filter_max_size, &max_mib_str);

    // Stage 3 Filesystem
    set_checked(context.preserve_ads, settings.preserve_ads);
    set_checked(context.force_readonly, settings.force_overwrite_readonly);
    fill_symlink_combo(context.symlink_policy, settings.symlink_policy);

    // Stage 3 Automation
    fill_completion_combo(context.on_completion, settings.on_completion);
    set_checked(context.confirm_move, settings.confirm_on_move);
    set_checked(context.confirm_sync_delete, settings.confirm_on_sync_delete);

    // Stage 4 Filters & Advanced
    set_date_picker_str(context.filter_from_date, &settings.filter_from_date);
    set_date_picker_str(context.filter_to_date, &settings.filter_to_date);
    set_checked(context.always_on_top, settings.always_on_top);
    set_checked(context.non_stop, settings.non_stop);
    set_checked(context.estimate_mode, settings.estimate_mode);
    set_checked(context.defender_bypass, settings.defender_bypass);
    fill_hdd_combo(context.hdd_mode, &settings.hdd_mode);

    // FastCopy Full Parity
    set_checked(context.low_io, settings.low_io);
    set_checked(context.preallocate_space, settings.preallocate_space);
    fill_at_verify_error_combo(context.at_verify_error, &settings.at_verify_error);
    set_checked(context.skip_empty_dirs, settings.skip_empty_dirs);
    set_checked(context.wipe_and_delete, settings.wipe_and_delete);
    set_checked(context.serial_move, settings.serial_move);
    set_checked(context.sync_delete_first, settings.sync_delete_first);
    set_checked(context.prevent_sleep, settings.prevent_sleep);
    set_window_text(context.post_command, &settings.post_command);
    set_window_text(context.webhook_url, &settings.webhook_url);

    // settings_page.md parity
    set_window_text(
        context.timestamp_tolerance,
        &format!("{}", settings.timestamp_tolerance_ms),
    );
    set_checked(context.dst_grace, settings.dst_grace && settings.dst_mode > 0);
    set_checked(context.ftp_resume_uploads, settings.ftp_resume_uploads);
    fill_dst_mode_combo(context.dst_mode, settings.dst_mode);
    set_checked(context.decimal_units, settings.decimal_speed_units);
    set_checked(context.confirm_execute, settings.confirm_before_execute);
    set_checked(context.ctrl_confirm, settings.ctrl_execute_confirm);
    fill_default_mode_combo(context.default_mode, &settings.default_mode);
    set_checked(context.file_log, settings.file_log_enabled);

    // FastCopy Full Settings Parity
    fill_hash_algo_combo(context.hash_algo, &settings.hash_algo);
    fill_verify_perfect_combo(context.verify_perfect, settings.verify_perfect);
    set_checked(context.timestamp_1980, settings.timestamp_1980_until_verified);
    set_checked(context.resume_1980, settings.resume_1980);
    set_checked(context.add_verify_info, settings.add_verify_info);
    set_checked(context.log_src_hash, settings.log_src_hash);
    set_checked(context.rate_includes_verify, settings.rate_includes_verify);

    set_window_text(context.io_unit_mb, &format!("{}", settings.io_unit_mb));
    set_window_text(context.overlap_io_num, &format!("{}", settings.overlap_io_num));
    set_checked(context.no_overlap_removable, settings.no_overlap_removable);
    fill_cpu_affinity_combo(context.cpu_affinity, &settings.cpu_affinity);

    set_window_text(context.max_procs, &format!("{}", settings.max_procs));
    set_checked(context.no_wait_procs, settings.no_wait_procs);

    set_window_text(context.parallel_drives, &settings.parallel_drives);
    set_window_text(context.drive_groups, &settings.drive_groups);
    fill_unc_policy_combo(context.unc_policy, settings.unc_policy);

    set_checked(context.shared_open_dest, settings.shared_open_dest);
    set_checked(context.reproduce_hardlink, settings.reproduce_hardlink);
    set_checked(context.modified_name_same_dir, settings.modified_name_same_dir);
    set_checked(context.move_size_date, settings.move_size_date);
    set_checked(context.move_verify, settings.move_verify);

    set_checked(context.delete_dirs_with_filter, settings.delete_dirs_with_filter);
    set_checked(context.nsa_wipe, settings.nsa_wipe);    fill_info_update_span_combo(context.info_update_span, settings.info_update_span_ms);
    fill_speed_display_mode_combo(context.speed_display_mode, settings.speed_display_mode);
    set_window_text(context.history_count, &format!("{}", settings.history_count));

    set_checked(context.error_log, settings.error_log_enabled);
    set_checked(context.log_acl_errors, settings.log_acl_errors);
    set_checked(context.log_ads_errors, settings.log_ads_errors);

    set_checked(context.shell_enable, settings.shell_enabled);
    set_checked(context.shell_rc_copy, settings.shell_right_click_copy);
    set_checked(context.shell_rc_delete, settings.shell_right_click_delete);
    set_checked(context.shell_rc_paste, settings.shell_right_click_paste);
    set_checked(context.shell_sub_menu, settings.shell_sub_menu);
    set_checked(context.shell_dd_copy, settings.shell_dd_copy);
    set_checked(context.shell_dd_move, settings.shell_dd_move);
    set_checked(context.shell_dd_sub_menu, settings.shell_dd_sub_menu);
    set_checked(context.shell_hook_default_dd, settings.shell_hook_default_dd);
    if !context.shell_hook_default_dd.is_invalid() {
        let can_hook = settings.shell_enabled && crate::platform::shell::right_drag_installed();
        unsafe {
            let _ = EnableWindow(context.shell_hook_default_dd, can_hook);
        }
    }
    set_checked(context.shell_dd_confirm_every_time, settings.shell_dd_confirm_every_time);
    set_checked(context.shell_auto_close, settings.shell_auto_close);
    set_checked(context.shell_no_confirm_del, settings.shell_no_confirm_del);
    set_checked(context.shell_no_confirm_ops, settings.shell_no_confirm_ops);
    set_checked(context.shell_no_top_win11, settings.shell_no_top_win11);
    set_checked(context.shell_move_no_overwrite, settings.shell_move_no_overwrite);
    set_checked(context.shell_run_in_tasktray, settings.shell_run_in_tasktray);
    fill_shell_copy_mode_combo(context.shell_copy_mode, &settings.shell_copy_mode);

    set_checked(context.balloon_notify, settings.balloon_notify_finish_minimized);
    set_checked(context.speed_src, settings.speed_src_enabled);
    set_checked(context.speed_dest, settings.speed_dest_enabled);
    set_checked(context.speed_both, settings.speed_both_enabled);

    set_checked(context.large_fetch, settings.large_fetch);

    // Phase 4: Appearance & Font Typography (PAGE_FONT_TYPOGRAPHY)
    fill_theme_mode_combo(context.theme_mode_combo, &settings.theme_mode);
    fill_font_family_combo(context, &settings.custom_font_name);
    fill_font_size_combo(context.font_size_combo, settings.custom_font_size);
    refresh_font_preview_card(context, &settings.custom_font_name, settings.custom_font_size);

    // Phase 4: P2P LAN & RUDP 20 Detailed Settings (PAGE_LAN_P2P)
    fill_lan_transport_mode_combo(context.lan_transport_mode, &settings.lan_transport_mode);
    set_checked(context.lan_udp_fallback_tcp, settings.lan_udp_fallback_tcp);
    set_window_text(context.lan_tcp_port, &format!("{}", settings.lan_tcp_port));
    set_window_text(
        context.lan_share_code_port,
        &format!("{}", settings.lan_share_code_port),
    );
    set_window_text(context.lan_parallel_streams, &format!("{}", settings.lan_parallel_streams));
    set_window_text(context.lan_udp_mtu_payload, &format!("{}", settings.lan_udp_mtu_payload));
    set_window_text(context.lan_udp_window_size, &format!("{}", settings.lan_udp_window_size));
    set_window_text(context.lan_udp_socket_buf_mb, &format!("{}", settings.lan_udp_socket_buf_mb));
    set_window_text(context.lan_udp_sack_timeout_ms, &format!("{}", settings.lan_udp_sack_timeout_ms));
    set_window_text(context.lan_udp_max_retries, &format!("{}", settings.lan_udp_max_retries));
    let lan_rate_str = if settings.lan_udp_rate_limit_mbps == 0 {
        "0 (Unlimited)".to_string()
    } else {
        format!("{}", settings.lan_udp_rate_limit_mbps)
    };
    set_window_text(context.lan_udp_rate_limit_mbps, &lan_rate_str);
    set_checked(context.lan_multicast_enable, settings.lan_multicast_enable);
    set_window_text(context.lan_beacon_interval_sec, &format!("{}", settings.lan_beacon_interval_sec));
    set_checked(context.lan_filter_virtual_nic, settings.lan_filter_virtual_nic);
    set_checked(context.lan_require_pin, settings.lan_require_pin);
    set_checked(context.lan_auto_accept_trusted, settings.lan_auto_accept_trusted);
    fill_lan_receive_confirm_combo(context.lan_receive_confirm, &settings.lan_receive_confirm);
    set_checked(context.lan_sha256_verify, settings.lan_sha256_verify);
    set_checked(context.lan_resume_scpart, settings.lan_resume_scpart);
    set_checked(context.lan_preallocate_file, settings.lan_preallocate_file);
    set_checked(context.lan_prevent_sleep, settings.lan_prevent_sleep);
    set_checked(context.lan_auto_firewall, settings.lan_auto_firewall);
    set_window_text(context.default_dest_dir, &settings.default_destination_dir);
    set_checked(context.queue_when_busy, settings.queue_when_busy);
    set_checked(context.use_windows_file_icons, settings.use_windows_file_icons);
    set_checked(
        context.show_transfer_arrival_effect,
        settings.show_transfer_arrival_effect,
    );
    set_checked(
        context.auto_expand_speed_graph,
        settings.auto_expand_speed_graph,
    );
    fill_render_mode_combo(context.render_mode_combo, &settings.render_mode);
    set_checked(context.developer_mode, settings.developer_mode);
    set_window_text(context.shortcut_new_transfer, &settings.shortcut_new_transfer);
    set_window_text(context.shortcut_open_settings, &settings.shortcut_open_settings);
    set_window_text(context.shortcut_toggle_console, &settings.shortcut_toggle_console);
    set_window_text(context.shortcut_toggle_graph, &settings.shortcut_toggle_graph);
    set_window_text(context.shortcut_edit_path, &settings.shortcut_edit_path);
    let relay_idx = if settings.lan_relay_mode.eq_ignore_ascii_case("cloudflare") {
        1usize
    } else {
        0usize
    };
    if !context.lan_relay_mode.is_invalid() {
        unsafe {
            let _ = SendMessageW(context.lan_relay_mode, CB_SETCURSEL, WPARAM(relay_idx), LPARAM(0));
        }
    }
    set_window_text(context.lan_relay_server, &settings.lan_relay_server);
    set_window_text(context.lan_hotspot_password, &settings.hotspot_custom_password);
    set_checked(context.lan_mobile_share_auto, settings.mobile_share_auto_start);
    set_checked(context.lan_mobile_share_quick_save, settings.mobile_share_quick_save);
    set_window_text(context.lan_localsend_port, &format!("{}", settings.localsend_port));
    set_window_text(context.lan_google_folder, &settings.google_drive_folder_name);
    set_checked(context.lan_google_sync_name, settings.google_account_sync_name);

    context.suppress_autosave = false;
}

const FONT_SIZE_PRESETS: &[u32] = &[9, 10, 11, 12, 13, 14, 15, 16, 18, 20, 22, 24];

fn fill_render_mode_combo(combo: HWND, current_mode: &str) {
    if combo.is_invalid() {
        return;
    }
    let items = [
        t("settings.render_mode_gpu"),
        t("settings.render_mode_hybrid"),
        t("settings.render_mode_cpu"),
    ];
    unsafe {
        SendMessageW(combo, CB_RESETCONTENT, WPARAM(0), LPARAM(0));
        for item in &items {
            let wide = to_wide(item);
            SendMessageW(combo, CB_ADDSTRING, WPARAM(0), LPARAM(wide.as_ptr() as isize));
        }
        let idx = match current_mode {
            "hybrid" => 1,
            "cpu" => 2,
            _ => 0,
        };
        SendMessageW(combo, CB_SETCURSEL, WPARAM(idx), LPARAM(0));
    }
}

fn fill_theme_mode_combo(combo: HWND, current_mode: &str) {
    if combo.is_invalid() {
        return;
    }
    let items = [
        t("settings.font.theme_system"),
        t("settings.font.theme_dark"),
        t("settings.font.theme_light"),
    ];
    unsafe {
        SendMessageW(combo, CB_RESETCONTENT, WPARAM(0), LPARAM(0));
        for item in &items {
            let wide = to_wide(item);
            SendMessageW(combo, CB_ADDSTRING, WPARAM(0), LPARAM(wide.as_ptr() as isize));
        }
        let idx = match current_mode {
            "dark" => 1,
            "light" => 2,
            _ => 0,
        };
        SendMessageW(combo, CB_SETCURSEL, WPARAM(idx), LPARAM(0));
    }
}

fn fill_font_family_combo(context: &mut DialogContext, current_family: &str) {
    let combo = context.font_family_combo;
    if combo.is_invalid() {
        return;
    }
    if context.installed_font_families.is_empty() {
        context.installed_font_families = crate::ui::font_dialog::get_installed_fonts();
    }
    unsafe {
        SendMessageW(combo, CB_RESETCONTENT, WPARAM(0), LPARAM(0));
        let def_label = to_wide(t("settings.font.default_family"));
        SendMessageW(combo, CB_ADDSTRING, WPARAM(0), LPARAM(def_label.as_ptr() as isize));
        let mut selected_idx: usize = 0;
        for (i, fam) in context.installed_font_families.iter().enumerate() {
            let wide = to_wide(fam);
            SendMessageW(combo, CB_ADDSTRING, WPARAM(0), LPARAM(wide.as_ptr() as isize));
            if !current_family.trim().is_empty() && fam.eq_ignore_ascii_case(current_family.trim()) {
                selected_idx = i + 1;
            }
        }
        SendMessageW(combo, CB_SETCURSEL, WPARAM(selected_idx), LPARAM(0));
    }
}

fn fill_font_size_combo(combo: HWND, current_size: u32) {
    if combo.is_invalid() {
        return;
    }
    let eff_size = if current_size == 0 { 14 } else { current_size.clamp(9, 24) };
    unsafe {
        SendMessageW(combo, CB_RESETCONTENT, WPARAM(0), LPARAM(0));
        let mut sel_idx = 5usize; // 14 pt default
        for (i, &pt) in FONT_SIZE_PRESETS.iter().enumerate() {
            let label = format!("{} pt", pt);
            let wide = to_wide(&label);
            SendMessageW(combo, CB_ADDSTRING, WPARAM(0), LPARAM(wide.as_ptr() as isize));
            if pt == eff_size {
                sel_idx = i;
            }
        }
        SendMessageW(combo, CB_SETCURSEL, WPARAM(sel_idx), LPARAM(0));
    }
}

fn refresh_font_preview_card(context: &mut DialogContext, family: &str, size_pt: u32) {
    if context.font_preview_card.is_invalid() {
        return;
    }
    let eff_family = if family.trim().is_empty() {
        "Segoe UI"
    } else {
        family.trim()
    };
    let eff_size = if size_pt == 0 { 14 } else { size_pt.clamp(9, 24) };
    let height_px = -((eff_size as i32 * context.dpi as i32) / 72);
    let fam_wide = to_wide(eff_family);
    let new_font = unsafe {
        CreateFontW(
            height_px,
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            OUT_DEFAULT_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32,
            CLEARTYPE_QUALITY.0 as u32,
            DEFAULT_PITCH.0 as u32 | FF_SWISS.0 as u32,
            PCWSTR::from_raw(fam_wide.as_ptr()),
        )
    };
    if !new_font.is_invalid() {
        let old_font = context.font_preview_hfont;
        context.font_preview_hfont = new_font;
        unsafe {
            SendMessageW(
                context.font_preview_card,
                WM_SETFONT,
                WPARAM(new_font.0 as usize),
                LPARAM(1),
            );
            let _ = InvalidateRect(context.font_preview_card, None, BOOL(1));
            if !old_font.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(old_font.0));
            }
        }
    }
}

fn fill_lan_receive_confirm_combo(combo: HWND, current: &str) {
    if combo.is_invalid() {
        return;
    }
    let items = [
        t("settings.lan.receive_ask"),
        t("settings.lan.receive_trusted"),
        t("settings.lan.receive_auto"),
    ];
    unsafe {
        SendMessageW(combo, CB_RESETCONTENT, WPARAM(0), LPARAM(0));
        for item in &items {
            let wide = to_wide(item);
            SendMessageW(combo, CB_ADDSTRING, WPARAM(0), LPARAM(wide.as_ptr() as isize));
        }
        let idx = match current {
            "trusted" => 1,
            "auto" => 2,
            _ => 0,
        };
        SendMessageW(combo, CB_SETCURSEL, WPARAM(idx), LPARAM(0));
    }
}

fn fill_lan_transport_mode_combo(combo: HWND, current_mode: &str) {
    if combo.is_invalid() {
        return;
    }
    let items = [
        t("settings.lan.mode_duplex"),
        t("settings.lan.mode_hybrid"),
        t("settings.lan.mode_auto"),
        t("settings.lan.mode_udp"),
        t("settings.lan.mode_tcp"),
    ];
    unsafe {
        SendMessageW(combo, CB_RESETCONTENT, WPARAM(0), LPARAM(0));
        for item in &items {
            let wide = to_wide(item);
            SendMessageW(combo, CB_ADDSTRING, WPARAM(0), LPARAM(wide.as_ptr() as isize));
        }
        let idx = match current_mode {
            "hybrid" => 1,
            "auto" => 2,
            "udp" => 3,
            "tcp" => 4,
            _ => 0,
        };
        SendMessageW(combo, CB_SETCURSEL, WPARAM(idx), LPARAM(0));
    }
}

const K_NUMERIC_EDIT_SUBCLASS_ID: usize = 0x5350_4544; // "SPED"
const K_PRESS_TIMER_ID: usize = 0x9001;
const EM_SETSEL: u32 = 0x00B1;

struct NumericSubclassData {
    min_val: i32,
    max_val: i32,
    is_dragging: bool,
    dragged: bool,
    start_x: i32,
    start_y: i32,
    start_val: i32,
}

fn format_display_val(val: i32, max_val: i32) -> String {
    if max_val == 32 && val == 0 {
        "0 (Auto)".to_string()
    } else if max_val == 16384 && val == 0 {
        "0 (Disabled)".to_string()
    } else {
        val.to_string()
    }
}

unsafe extern "system" fn numeric_edit_subclass_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _uid: usize,
    ref_data: usize,
) -> LRESULT {
    if ref_data == 0 {
        return DefSubclassProc(hwnd, message, wparam, lparam);
    }
    let data = unsafe { &mut *(ref_data as *mut NumericSubclassData) };

    match message {
        EM_SETSEL => {
            let focused = unsafe { GetFocus() } == hwnd;
            if !focused {
                return DefSubclassProc(hwnd, message, WPARAM(usize::MAX), LPARAM(-1));
            }
        }
        WM_SETCURSOR => {
            let cursor = unsafe { LoadCursorW(None, IDC_SIZEWE) };
            if let Ok(c) = cursor {
                unsafe { SetCursor(c) };
                return LRESULT(1);
            }
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 as i16) as i32;
            let y = ((lparam.0 >> 16) as i16) as i32;
            data.is_dragging = true;
            data.dragged = false;
            data.start_x = x;
            data.start_y = y;
            let current_text = get_window_text(hwnd);
            let digits: String = current_text.trim().chars().take_while(|c| c.is_ascii_digit()).collect();
            data.start_val = digits.parse::<i32>().unwrap_or(data.min_val).clamp(data.min_val, data.max_val);
            unsafe {
                SetCapture(hwnd);
                let _ = SetTimer(hwnd, K_PRESS_TIMER_ID, 300, None);
            }
            return DefSubclassProc(hwnd, message, wparam, lparam);
        }
        WM_MOUSEMOVE => {
            if data.is_dragging {
                let x = (lparam.0 as i16) as i32;
                let dx = x - data.start_x;
                if dx.abs() >= 2 {
                    data.dragged = true;
                    unsafe { let _ = KillTimer(hwnd, K_PRESS_TIMER_ID); }
                    let px_per_step = if data.max_val > 1000 { 3 } else { 5 };
                    let step_size = if data.max_val > 1000 { 64 } else if data.max_val > 100 { 5 } else { 1 };
                    let steps = dx / px_per_step;
                    let delta = steps * step_size;
                    let new_val = ((data.start_val as i64) + delta as i64).clamp(data.min_val as i64, data.max_val as i64) as i32;
                    let display = format_display_val(new_val, data.max_val);
                    set_window_text(hwnd, &display);
                    unsafe {
                        let _ = SendMessageW(hwnd, EM_SETSEL, WPARAM(usize::MAX), LPARAM(-1));
                    }
                    return LRESULT(0);
                }
            }
        }
        WM_TIMER => {
            if wparam.0 == K_PRESS_TIMER_ID && data.is_dragging && !data.dragged {
                let mut rect = RECT::default();
                let _ = unsafe { GetClientRect(hwnd, &mut rect) };
                let width = rect.right - rect.left;
                let current_text = get_window_text(hwnd);
                let digits: String = current_text.trim().chars().take_while(|c| c.is_ascii_digit()).collect();
                let current = digits.parse::<i32>().unwrap_or(data.min_val);
                let step = if data.max_val > 1000 { 64 } else if data.max_val > 100 { 5 } else { 1 };
                let next = if data.start_x >= width / 2 {
                    (current + step).min(data.max_val)
                } else {
                    (current - step).max(data.min_val)
                };
                let display = format_display_val(next, data.max_val);
                set_window_text(hwnd, &display);
                unsafe {
                    let _ = SendMessageW(hwnd, EM_SETSEL, WPARAM(usize::MAX), LPARAM(-1));
                    let _ = SetTimer(hwnd, K_PRESS_TIMER_ID, 80, None);
                }
                return LRESULT(0);
            }
        }
        WM_LBUTTONUP => {
            if data.is_dragging {
                data.is_dragging = false;
                unsafe {
                    let _ = KillTimer(hwnd, K_PRESS_TIMER_ID);
                    let _ = ReleaseCapture();
                }
                if !data.dragged {
                    let res = DefSubclassProc(hwnd, message, wparam, lparam);
                    unsafe {
                        let _ = SendMessageW(hwnd, EM_SETSEL, WPARAM(usize::MAX), LPARAM(-1));
                    }
                    return res;
                }
                return LRESULT(0);
            }
        }
        WM_CAPTURECHANGED => {
            data.is_dragging = false;
            unsafe { let _ = KillTimer(hwnd, K_PRESS_TIMER_ID); }
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            if vk == VK_UP.0 || vk == VK_RIGHT.0 {
                let current_text = get_window_text(hwnd);
                let digits: String = current_text.trim().chars().take_while(|c| c.is_ascii_digit()).collect();
                let current = digits.parse::<i32>().unwrap_or(data.min_val);
                let step = if data.max_val > 1000 { 64 } else if data.max_val > 100 { 5 } else { 1 };
                let next = (current + step).min(data.max_val);
                let display = format_display_val(next, data.max_val);
                set_window_text(hwnd, &display);
                unsafe { let _ = SendMessageW(hwnd, EM_SETSEL, WPARAM(usize::MAX), LPARAM(-1)); }
                return LRESULT(0);
            } else if vk == VK_DOWN.0 || vk == VK_LEFT.0 {
                let current_text = get_window_text(hwnd);
                let digits: String = current_text.trim().chars().take_while(|c| c.is_ascii_digit()).collect();
                let current = digits.parse::<i32>().unwrap_or(data.min_val);
                let step = if data.max_val > 1000 { 64 } else if data.max_val > 100 { 5 } else { 1 };
                let next = (current - step).max(data.min_val);
                let display = format_display_val(next, data.max_val);
                set_window_text(hwnd, &display);
                unsafe { let _ = SendMessageW(hwnd, EM_SETSEL, WPARAM(usize::MAX), LPARAM(-1)); }
                return LRESULT(0);
            }
        }
        WM_MOUSEWHEEL => {
            let delta = hiword_signed(wparam.0 as isize);
            let current_text = get_window_text(hwnd);
            let digits: String = current_text.trim().chars().take_while(|c| c.is_ascii_digit()).collect();
            let current = digits.parse::<i32>().unwrap_or(data.min_val);
            let step = if data.max_val > 1000 { 64 } else if data.max_val > 100 { 5 } else { 1 };
            let next = if delta > 0 {
                (current + step).min(data.max_val)
            } else {
                (current - step).max(data.min_val)
            };
            let display = format_display_val(next, data.max_val);
            set_window_text(hwnd, &display);
            unsafe { let _ = SendMessageW(hwnd, EM_SETSEL, WPARAM(usize::MAX), LPARAM(-1)); }
            return LRESULT(0);
        }
        WM_SETFOCUS => {
            let result = DefSubclassProc(hwnd, message, wparam, lparam);
            unsafe { let _ = SendMessageW(hwnd, EM_SETSEL, WPARAM(usize::MAX), LPARAM(-1)); }
            return result;
        }
        WM_KILLFOCUS => {
            let current_text = get_window_text(hwnd);
            let digits: String = current_text.trim().chars().take_while(|c| c.is_ascii_digit()).collect();
            match digits.parse::<i64>() {
                Ok(v) if v >= data.min_val as i64 && v <= data.max_val as i64 => {}
                _ => {
                    let max_str = data.max_val.to_string();
                    set_window_text(hwnd, &max_str);
                }
            }
        }
        WM_NCDESTROY => {
            unsafe {
                let _ = KillTimer(hwnd, K_PRESS_TIMER_ID);
                let _ = Box::from_raw(ref_data as *mut NumericSubclassData);
                let _ = RemoveWindowSubclass(hwnd, Some(numeric_edit_subclass_proc), K_NUMERIC_EDIT_SUBCLASS_ID);
            }
        }
        _ => {}
    }
    DefSubclassProc(hwnd, message, wparam, lparam)
}

fn attach_numeric_subclass(control: HWND, min_val: i32, max_val: i32) {
    if control.is_invalid() {
        return;
    }
    let target = unsafe {
        match GetWindow(control, GW_CHILD) {
            Ok(child) if !child.is_invalid() => child,
            _ => control,
        }
    };
    let data = Box::new(NumericSubclassData {
        min_val,
        max_val,
        is_dragging: false,
        dragged: false,
        start_x: 0,
        start_y: 0,
        start_val: min_val,
    });
    let ref_data = Box::into_raw(data) as usize;
    unsafe {
        if !SetWindowSubclass(
            target,
            Some(numeric_edit_subclass_proc),
            K_NUMERIC_EDIT_SUBCLASS_ID,
            ref_data,
        )
        .as_bool()
        {
            drop(Box::from_raw(ref_data as *mut NumericSubclassData));
            return;
        }
        let _ = SendMessageW(
            target,
            windows::Win32::UI::Controls::EM_SETMARGINS,
            WPARAM(EC_LEFTMARGIN as usize),
            LPARAM(6),
        );
        let _ = SendMessageW(target, EM_SETSEL, WPARAM(usize::MAX), LPARAM(-1));
    }
}

fn parse_int_text(
    control: HWND,
    _label: &str,
    min_value: i32,
    max_value: i32,
) -> Result<i32, String> {
    let text = get_window_text(control);
    let trimmed = text.trim();
    let digits: String = trimmed.chars().take_while(|c| c.is_ascii_digit()).collect();
    let val = match digits.parse::<i64>() {
        Ok(parsed) if parsed >= min_value as i64 && parsed <= max_value as i64 => parsed as i32,
        _ => {
            // Auto-clamp to max_value and update text (Requirement 5)
            let max_str = max_value.to_string();
            set_window_text(control, &max_str);
            max_value
        }
    };
    Ok(val)
}

fn is_live_hwnd(ctrl: HWND) -> bool {
    !ctrl.is_invalid() && unsafe { IsWindow(ctrl).as_bool() }
}

fn read_check(ctrl: HWND, fallback: bool) -> bool {
    if !is_live_hwnd(ctrl) {
        fallback
    } else {
        is_checked(ctrl)
    }
}

fn read_text(ctrl: HWND, fallback: String) -> String {
    if !is_live_hwnd(ctrl) {
        fallback
    } else {
        get_window_text(ctrl)
    }
}

fn read_int(
    ctrl: HWND,
    label: &str,
    min_value: i32,
    max_value: i32,
    fallback: i32,
) -> Result<i32, String> {
    if !is_live_hwnd(ctrl) || get_window_text(ctrl).trim().is_empty() {
        Ok(fallback)
    } else {
        parse_int_text(ctrl, label, min_value, max_value)
    }
}

fn read_combo(ctrl: HWND) -> Option<isize> {
    if !is_live_hwnd(ctrl) {
        None
    } else {
        Some(unsafe { SendMessageW(ctrl, CB_GETCURSEL, WPARAM(0), LPARAM(0)).0 })
    }
}

fn read_controls(context: &mut DialogContext) -> Result<Settings, String> {
    let mut result = context.working.clone();
    if let Some(lang_idx) = read_combo(context.language) {
        if (0..Language::ALL.len() as isize).contains(&lang_idx) {
            result.language = Language::ALL[lang_idx as usize].code().to_string();
        }
    }
    let workers = read_int(context.workers, "Workers", 0, 32, result.workers)?;
    let buffer_mib = read_int(
        context.buffer,
        "Buffer size (MiB)",
        1,
        4096,
        (result.buffer_bytes / (1024 * 1024)) as i32,
    )?;
    let small_kib = read_int(
        context.small_file,
        "Small-file threshold (KiB)",
        0,
        16384,
        (result.small_file_bytes / 1024) as i32,
    )?;
    let retry_count = read_int(context.retry, "Retry count", 0, 100, result.retry_count)?;
    let timeout_seconds = read_int(
        context.timeout,
        "Network timeout (seconds)",
        1,
        3600,
        (result.network_timeout_ms / 1000).max(1) as i32,
    )?;

    if let Some(verbosity_index) = read_combo(context.log_verbosity) {
        result.log_verbosity = if (0..=3).contains(&verbosity_index) {
            verbosity_index as i32
        } else {
            0
        };
    }

    result.workers = workers;
    result.buffer_bytes = buffer_mib as u64 * 1024 * 1024;
    result.small_file_bytes = small_kib as u64 * 1024;
    // A persisted "ask" policy is preserved unless the user actually changes the combo (PH2-12).
    if context.policy_touched {
        if let Some(policy_index) = read_combo(context.policy) {
            result.default_conflict_policy = match policy_index {
                1 => crate::core::types::ConflictPolicy::OverwriteIfOlderOrDiff,
                2 => crate::core::types::ConflictPolicy::Skip,
                3 => crate::core::types::ConflictPolicy::Rename,
                4 => crate::core::types::ConflictPolicy::Ask,
                _ => crate::core::types::ConflictPolicy::Overwrite,
            };
        }
    }
    result.verify_by_default = read_check(context.verify, result.verify_by_default);
    result.preserve_timestamps = read_check(context.timestamps, result.preserve_timestamps);
    result.preserve_attributes = read_check(context.attributes, result.preserve_attributes);
    result.preserve_acl = read_check(context.acl, result.preserve_acl);
    result.preserve_owner = read_check(context.owner_check, result.preserve_owner);
    result.minimize_to_tray = read_check(context.minimize, result.minimize_to_tray);
    result.close_to_tray = read_check(context.close_to_tray, result.close_to_tray);
    result.start_with_windows = read_check(context.start_with_windows, result.start_with_windows);
    result.start_minimized_to_tray =
        read_check(context.start_minimized_to_tray, result.start_minimized_to_tray);
    result.single_click_tray_toggle =
        read_check(context.single_click_tray_toggle, result.single_click_tray_toggle);
    result.confirm_exit_during_transfer =
        read_check(context.confirm_exit_during_transfer, result.confirm_exit_during_transfer);
    result.open_dest_on_complete =
        read_check(context.open_dest_on_complete, result.open_dest_on_complete);
    result.auto_clear_completed =
        read_check(context.auto_clear_completed, result.auto_clear_completed);
    result.remember_last_tab = read_check(context.remember_last_tab, result.remember_last_tab);
    result.clipboard_quick_paste_prompt =
        read_check(context.clipboard_quick_paste_prompt, result.clipboard_quick_paste_prompt);
    result.global_hotkey_enabled =
        read_check(context.global_hotkey_enabled, result.global_hotkey_enabled);
    let hk_raw = read_text(context.global_hotkey, result.global_hotkey.clone());
    if let Ok(chord) = crate::platform::hotkey::parse_hotkey_chord(&hk_raw) {
        result.global_hotkey = crate::platform::hotkey::format_hotkey_chord(chord);
    }
    result.show_notifications = read_check(context.notifications, result.show_notifications);
    if is_live_hwnd(context.completion_sound) {
        result.play_sounds = is_checked(context.completion_sound);
    }
    result.check_for_updates = read_check(context.check_updates, result.check_for_updates);
    result.retry_count = retry_count;
    result.network_timeout_ms = timeout_seconds as u32 * 1000;

    result.log_path = read_text(context.log_path, result.log_path);
    result.update_feed_url = read_text(context.feed_url, result.update_feed_url);

    // Stage 3 Performance
    result.disk_aware_queue = read_check(context.disk_aware_queue, result.disk_aware_queue);
    result.direct_io_enabled = read_check(context.direct_io, result.direct_io_enabled);
    let direct_io_mb = read_int(
        context.direct_io_thresh,
        "Direct I/O threshold",
        1,
        1024,
        (result.direct_io_threshold_bytes / (1024 * 1024)) as i32,
    )
    .unwrap_or(16);
    result.direct_io_threshold_bytes = direct_io_mb as u64 * 1024 * 1024;
    result.write_through = read_check(context.write_through, result.write_through);
    let speed_mb = read_int(
        context.speed_limit,
        "Speed limit",
        0,
        10000,
        (result.speed_limit_bytes_per_sec / (1024 * 1024)) as i32,
    )
    .unwrap_or(0);
    result.speed_limit_bytes_per_sec = speed_mb as u64 * 1024 * 1024;

    // Stage 3 Filters
    if !context.filter_include.is_invalid() {
        let include_text = get_window_text(context.filter_include);
        result.filter_include_files = if include_text.trim().is_empty() {
            "*".to_owned()
        } else {
            include_text
        };
    }
    result.filter_exclude_files = read_text(context.filter_exclude, result.filter_exclude_files);
    result.filter_exclude_folders =
        read_text(context.filter_exclude_folders, result.filter_exclude_folders);
    let min_kb = read_int(
        context.filter_min_size,
        "Min size",
        0,
        100_000_000,
        (result.filter_min_size_bytes / 1024) as i32,
    )
    .unwrap_or(0);
    result.filter_min_size_bytes = min_kb as u64 * 1024;
    let max_mb = read_int(
        context.filter_max_size,
        "Max size",
        0,
        100_000_000,
        (result.filter_max_size_bytes / (1024 * 1024)) as i32,
    )
    .unwrap_or(0);
    result.filter_max_size_bytes = max_mb as u64 * 1024 * 1024;

    // Stage 3 Filesystem
    result.preserve_ads = read_check(context.preserve_ads, result.preserve_ads);
    result.force_overwrite_readonly =
        read_check(context.force_readonly, result.force_overwrite_readonly);
    if let Some(symlink_idx) = read_combo(context.symlink_policy) {
        result.symlink_policy = match symlink_idx {
            1 => crate::core::types::SymlinkPolicy::CopyAsLink,
            2 => crate::core::types::SymlinkPolicy::Follow,
            _ => crate::core::types::SymlinkPolicy::Skip,
        };
    }

    // Stage 3 Automation
    if let Some(complete_idx) = read_combo(context.on_completion) {
        result.on_completion = match complete_idx {
            1 => crate::core::types::CompletionAction::Notify,
            2 => crate::core::types::CompletionAction::RunCommand,
            3 => crate::core::types::CompletionAction::Sleep,
            4 => crate::core::types::CompletionAction::Shutdown,
            _ => crate::core::types::CompletionAction::None,
        };
    }
    result.confirm_on_move = read_check(context.confirm_move, result.confirm_on_move);
    result.confirm_on_sync_delete =
        read_check(context.confirm_sync_delete, result.confirm_on_sync_delete);

    // Stage 4 Filters & Advanced
    if !context.filter_from_date.is_invalid() {
        result.filter_from_date = get_date_picker_str(context.filter_from_date);
    }
    if !context.filter_to_date.is_invalid() {
        result.filter_to_date = get_date_picker_str(context.filter_to_date);
    }
    result.always_on_top = read_check(context.always_on_top, result.always_on_top);
    result.non_stop = read_check(context.non_stop, result.non_stop);
    result.estimate_mode = read_check(context.estimate_mode, result.estimate_mode);
    result.defender_bypass = read_check(context.defender_bypass, result.defender_bypass);
    if let Some(hdd_idx) = read_combo(context.hdd_mode) {
        result.hdd_mode = match hdd_idx {
            1 => "same_hdd".to_owned(),
            2 => "diff_hdd".to_owned(),
            _ => "auto".to_owned(),
        };
    }

    // FastCopy Full Parity
    result.low_io = read_check(context.low_io, result.low_io);
    result.preallocate_space = read_check(context.preallocate_space, result.preallocate_space);
    if let Some(verify_err_idx) = read_combo(context.at_verify_error) {
        result.at_verify_error = match verify_err_idx {
            1 => "delete".to_owned(),
            2 => "timestamp1980".to_owned(),
            3 => "none".to_owned(),
            _ => "rename".to_owned(),
        };
    }
    result.skip_empty_dirs = read_check(context.skip_empty_dirs, result.skip_empty_dirs);
    result.wipe_and_delete = read_check(context.wipe_and_delete, result.wipe_and_delete);
    result.serial_move = read_check(context.serial_move, result.serial_move);
    result.sync_delete_first = read_check(context.sync_delete_first, result.sync_delete_first);
    result.prevent_sleep = read_check(context.prevent_sleep, result.prevent_sleep);
    result.post_command = read_text(context.post_command, result.post_command);
    result.webhook_url = read_text(context.webhook_url, result.webhook_url);

    // settings_page.md parity
    let tolerance_ms = read_int(
        context.timestamp_tolerance,
        "Timestamp tolerance (ms)",
        0,
        3_600_000,
        result.timestamp_tolerance_ms as i32,
    )?;
    result.timestamp_tolerance_ms = tolerance_ms as u32;
    result.dst_grace = read_check(context.dst_grace, result.dst_grace);
    result.ftp_resume_uploads = read_check(context.ftp_resume_uploads, result.ftp_resume_uploads);
    result.decimal_speed_units = read_check(context.decimal_units, result.decimal_speed_units);
    result.confirm_before_execute =
        read_check(context.confirm_execute, result.confirm_before_execute);
    result.ctrl_execute_confirm = read_check(context.ctrl_confirm, result.ctrl_execute_confirm);
    if let Some(mode_index) = read_combo(context.default_mode) {
        if let Some(mode) = usize::try_from(mode_index)
            .ok()
            .and_then(|index| crate::core::types::TransferMode::ALL.get(index))
        {
            result.default_mode = mode.label().to_owned();
        }
    }
    result.file_log_enabled = read_check(context.file_log, result.file_log_enabled);

    // FastCopy Full Settings Parity
    if let Some(hash_idx) = read_combo(context.hash_algo) {
        if let Some(algo) = usize::try_from(hash_idx)
            .ok()
            .and_then(|i| crate::core::hash::HashAlgo::ALL.get(i))
        {
            result.hash_algo = algo.key().to_owned();
        }
    }
    if let Some(perfect_idx) = read_combo(context.verify_perfect) {
        result.verify_perfect = perfect_idx == 1;
    }

    result.timestamp_1980_until_verified =
        read_check(context.timestamp_1980, result.timestamp_1980_until_verified);
    result.resume_1980 = read_check(context.resume_1980, result.resume_1980);
    result.add_verify_info = read_check(context.add_verify_info, result.add_verify_info);
    result.log_src_hash = read_check(context.log_src_hash, result.log_src_hash);
    result.rate_includes_verify =
        read_check(context.rate_includes_verify, result.rate_includes_verify);

    let io_unit = read_int(context.io_unit_mb, "I/O unit (MB)", 1, 64, result.io_unit_mb as i32)
        .unwrap_or(2);
    result.io_unit_mb = io_unit as u32;

    let overlap_io = read_int(
        context.overlap_io_num,
        "OverLap I/O Num",
        1,
        32,
        result.overlap_io_num as i32,
    )
    .unwrap_or(8);
    result.overlap_io_num = overlap_io as u32;

    result.no_overlap_removable =
        read_check(context.no_overlap_removable, result.no_overlap_removable);

    if let Some(cpu_idx) = read_combo(context.cpu_affinity) {
        result.cpu_affinity = match cpu_idx {
            1 => "one".to_owned(),
            2 => "separate".to_owned(),
            _ => "none".to_owned(),
        };
    }

    let max_procs = read_int(
        context.max_procs,
        "Max number of procs",
        1,
        32,
        result.max_procs as i32,
    )
    .unwrap_or(5);
    result.max_procs = max_procs as u32;

    result.no_wait_procs = read_check(context.no_wait_procs, result.no_wait_procs);

    result.parallel_drives = read_text(context.parallel_drives, result.parallel_drives);
    result.drive_groups = read_text(context.drive_groups, result.drive_groups);

    if let Some(unc_idx) = read_combo(context.unc_policy) {
        result.unc_policy = if (0..=2).contains(&unc_idx) {
            unc_idx as u32
        } else {
            0
        };
    }

    result.shared_open_dest = read_check(context.shared_open_dest, result.shared_open_dest);
    result.reproduce_hardlink = read_check(context.reproduce_hardlink, result.reproduce_hardlink);
    result.modified_name_same_dir =
        read_check(context.modified_name_same_dir, result.modified_name_same_dir);

    if !context.dst_mode.is_invalid() || !context.dst_grace.is_invalid() {
        let mut dst_mode = read_combo(context.dst_mode)
            .map(|idx| if (0..=2).contains(&idx) { idx as u32 } else { 1 })
            .unwrap_or(result.dst_mode);
        let dst_grace = read_check(context.dst_grace, result.dst_grace);
        if !dst_grace {
            dst_mode = 0;
        } else if dst_mode == 0 {
            dst_mode = 1;
        }
        result.dst_mode = dst_mode;
        result.dst_grace = dst_mode > 0;
    }

    result.move_size_date = read_check(context.move_size_date, result.move_size_date);
    result.move_verify = read_check(context.move_verify, result.move_verify);

    result.delete_dirs_with_filter =
        read_check(context.delete_dirs_with_filter, result.delete_dirs_with_filter);
    result.nsa_wipe = read_check(context.nsa_wipe, result.nsa_wipe);

    if let Some(span_idx) = read_combo(context.info_update_span) {
        result.info_update_span_ms = match span_idx {
            0 => 250,
            2 => 1000,
            _ => 500,
        };
    }

    if let Some(speed_disp_idx) = read_combo(context.speed_display_mode) {
        result.speed_display_mode = if (0..=3).contains(&speed_disp_idx) {
            speed_disp_idx as u32
        } else {
            0
        };
    }

    let hist_count = read_int(
        context.history_count,
        "History items",
        0,
        100,
        result.history_count as i32,
    )
    .unwrap_or(10);
    result.history_count = hist_count as u32;

    result.error_log_enabled = read_check(context.error_log, result.error_log_enabled);
    result.log_acl_errors = read_check(context.log_acl_errors, result.log_acl_errors);
    result.log_ads_errors = read_check(context.log_ads_errors, result.log_ads_errors);

    result.shell_enabled = read_check(context.shell_enable, result.shell_enabled);
    result.shell_right_click_copy = read_check(context.shell_rc_copy, result.shell_right_click_copy);
    result.shell_right_click_delete =
        read_check(context.shell_rc_delete, result.shell_right_click_delete);
    result.shell_right_click_paste =
        read_check(context.shell_rc_paste, result.shell_right_click_paste);
    result.shell_sub_menu = read_check(context.shell_sub_menu, result.shell_sub_menu);
    result.shell_dd_copy = read_check(context.shell_dd_copy, result.shell_dd_copy);
    result.shell_dd_move = read_check(context.shell_dd_move, result.shell_dd_move);
    result.shell_dd_sub_menu = read_check(context.shell_dd_sub_menu, result.shell_dd_sub_menu);
    result.shell_hook_default_dd =
        read_check(context.shell_hook_default_dd, result.shell_hook_default_dd);
    result.shell_dd_confirm_every_time = read_check(
        context.shell_dd_confirm_every_time,
        result.shell_dd_confirm_every_time,
    );
    result.shell_auto_close = read_check(context.shell_auto_close, result.shell_auto_close);
    result.shell_no_confirm_del =
        read_check(context.shell_no_confirm_del, result.shell_no_confirm_del);
    result.shell_no_confirm_ops =
        read_check(context.shell_no_confirm_ops, result.shell_no_confirm_ops);
    result.shell_no_top_win11 = read_check(context.shell_no_top_win11, result.shell_no_top_win11);
    result.shell_move_no_overwrite =
        read_check(context.shell_move_no_overwrite, result.shell_move_no_overwrite);
    result.shell_run_in_tasktray =
        read_check(context.shell_run_in_tasktray, result.shell_run_in_tasktray);

    result.balloon_notify_finish_minimized =
        read_check(context.balloon_notify, result.balloon_notify_finish_minimized);
    result.speed_src_enabled = read_check(context.speed_src, result.speed_src_enabled);
    result.speed_dest_enabled = read_check(context.speed_dest, result.speed_dest_enabled);
    result.speed_both_enabled = read_check(context.speed_both, result.speed_both_enabled);

    if let Some(shell_copy_idx) = read_combo(context.shell_copy_mode) {
        if let Some(mode) = usize::try_from(shell_copy_idx)
            .ok()
            .and_then(|i| crate::core::types::TransferMode::ALL.get(i))
        {
            result.shell_copy_mode = mode.label().to_owned();
        }
    }

    result.large_fetch = read_check(context.large_fetch, result.large_fetch);

    // Phase 4: Appearance & Font Typography (PAGE_FONT_TYPOGRAPHY)
    if let Some(theme_idx) = read_combo(context.theme_mode_combo) {
        result.theme_mode = match theme_idx {
            1 => "dark".to_owned(),
            2 => "light".to_owned(),
            _ => "system".to_owned(),
        };
    }
    if let Some(fam_idx) = read_combo(context.font_family_combo) {
        if fam_idx <= 0 {
            result.custom_font_name = String::new();
        } else if let Some(fam) = context.installed_font_families.get((fam_idx - 1) as usize) {
            result.custom_font_name = fam.clone();
        }
    }
    if let Some(sz_idx) = read_combo(context.font_size_combo) {
        if let Some(&pt) = FONT_SIZE_PRESETS.get(sz_idx as usize) {
            result.custom_font_size = pt;
        }
    }
    if is_live_hwnd(context.font_preview_card) {
        refresh_font_preview_card(context, &result.custom_font_name, result.custom_font_size);
    }

    // Phase 4: P2P LAN & RUDP 20 Detailed Settings (PAGE_LAN_P2P)
    if let Some(m_idx) = read_combo(context.lan_transport_mode) {
        result.lan_transport_mode = match m_idx {
            1 => "hybrid".to_owned(),
            2 => "auto".to_owned(),
            3 => "udp".to_owned(),
            4 => "tcp".to_owned(),
            _ => "duplex".to_owned(),
        };
    }
    if is_live_hwnd(context.lan_udp_fallback_tcp) {
        result.lan_udp_fallback_tcp = is_checked(context.lan_udp_fallback_tcp);
        result.lan_tcp_port = read_int(
            context.lan_tcp_port,
            "LAN Port",
            1024,
            65000,
            result.lan_tcp_port as i32,
        )
        .unwrap_or(result.lan_tcp_port as i32) as u16;
        result.lan_share_code_port = read_int(
            context.lan_share_code_port,
            "Share Code Port",
            1024,
            65000,
            result.lan_share_code_port as i32,
        )
        .unwrap_or(result.lan_share_code_port as i32) as u16;
        if result.lan_share_code_port == result.lan_tcp_port {
            // The two listeners can never share a port; repair deterministically and say so.
            let repaired = if result.lan_share_code_port < 65000 {
                result.lan_share_code_port + 1
            } else {
                1024
            };
            let message = crate::ui::i18n::t("settings.lan.share_code_port_conflict")
                .replace("{}", &repaired.to_string());
            let _ = crate::ui::fluent_dialog::show_message_themed(
                context.hwnd,
                crate::ui::i18n::t("settings.title"),
                &message,
                context.dark,
            );
            result.lan_share_code_port = repaired;
        }
        result.lan_parallel_streams = read_int(
            context.lan_parallel_streams,
            "LAN Streams",
            1,
            128,
            result.lan_parallel_streams as i32,
        )
        .unwrap_or(result.lan_parallel_streams as i32) as u32;
        result.lan_udp_mtu_payload = read_int(
            context.lan_udp_mtu_payload,
            "RUDP MTU",
            512,
            8192,
            result.lan_udp_mtu_payload as i32,
        )
        .unwrap_or(result.lan_udp_mtu_payload as i32) as u32;
        result.lan_udp_window_size = read_int(
            context.lan_udp_window_size,
            "RUDP Window",
            8,
            128,
            result.lan_udp_window_size as i32,
        )
        .unwrap_or(result.lan_udp_window_size as i32) as u32;
        result.lan_udp_socket_buf_mb = read_int(
            context.lan_udp_socket_buf_mb,
            "RUDP Socket Buf",
            1,
            64,
            result.lan_udp_socket_buf_mb as i32,
        )
        .unwrap_or(result.lan_udp_socket_buf_mb as i32) as u32;
        result.lan_udp_sack_timeout_ms = read_int(
            context.lan_udp_sack_timeout_ms,
            "RUDP RTO",
            5,
            500,
            result.lan_udp_sack_timeout_ms as i32,
        )
        .unwrap_or(result.lan_udp_sack_timeout_ms as i32) as u32;
        result.lan_udp_max_retries = read_int(
            context.lan_udp_max_retries,
            "RUDP Max Retries",
            1,
            100,
            result.lan_udp_max_retries as i32,
        )
        .unwrap_or(result.lan_udp_max_retries as i32) as u32;
        result.lan_udp_rate_limit_mbps = read_int(
            context.lan_udp_rate_limit_mbps,
            "RUDP Rate Limit",
            0,
            100000,
            result.lan_udp_rate_limit_mbps as i32,
        )
        .unwrap_or(result.lan_udp_rate_limit_mbps as i32) as u32;
        result.lan_multicast_enable =
            read_check(context.lan_multicast_enable, result.lan_multicast_enable);
        result.lan_beacon_interval_sec = read_int(
            context.lan_beacon_interval_sec,
            "LAN Beacon",
            1,
            60,
            result.lan_beacon_interval_sec as i32,
        )
        .unwrap_or(result.lan_beacon_interval_sec as i32) as u32;
        result.lan_filter_virtual_nic =
            read_check(context.lan_filter_virtual_nic, result.lan_filter_virtual_nic);
        result.lan_require_pin = read_check(context.lan_require_pin, result.lan_require_pin);
        result.lan_auto_accept_trusted =
            read_check(context.lan_auto_accept_trusted, result.lan_auto_accept_trusted);
        if let Some(receive_idx) = read_combo(context.lan_receive_confirm) {
            result.lan_receive_confirm = match receive_idx {
                1 => "trusted".to_string(),
                2 => "auto".to_string(),
                _ => "ask".to_string(),
            };
        }
        result.lan_sha256_verify = read_check(context.lan_sha256_verify, result.lan_sha256_verify);
        result.lan_resume_scpart = read_check(context.lan_resume_scpart, result.lan_resume_scpart);
        result.lan_preallocate_file =
            read_check(context.lan_preallocate_file, result.lan_preallocate_file);
        result.lan_prevent_sleep = read_check(context.lan_prevent_sleep, result.lan_prevent_sleep);
        result.lan_auto_firewall = read_check(context.lan_auto_firewall, result.lan_auto_firewall);
        if let Some(m_idx) = read_combo(context.lan_relay_mode) {
            result.lan_relay_mode = match m_idx {
                1 => "cloudflare".to_owned(),
                _ => "bore".to_owned(),
            };
        }
        result.lan_relay_server = read_text(context.lan_relay_server, result.lan_relay_server);
        result.hotspot_custom_password = read_text(
            context.lan_hotspot_password,
            result.hotspot_custom_password,
        );
        result.mobile_share_auto_start = is_checked(context.lan_mobile_share_auto);
        result.mobile_share_quick_save = is_checked(context.lan_mobile_share_quick_save);
        result.localsend_port = read_int(
            context.lan_localsend_port,
            "LocalSend Port",
            1024,
            65535,
            result.localsend_port as i32,
        )
        .unwrap_or(result.localsend_port as i32) as u16;
        result.google_drive_folder_name = read_text(
            context.lan_google_folder,
            result.google_drive_folder_name,
        );
        result.google_account_sync_name = is_checked(context.lan_google_sync_name);
    }

    // General page (Page 0) controls — must always be read even when lazy LAN P2P page hasn't been visited.
    result.default_destination_dir =
        read_text(context.default_dest_dir, result.default_destination_dir);
    result.queue_when_busy = read_check(context.queue_when_busy, result.queue_when_busy);
    result.use_windows_file_icons =
        read_check(context.use_windows_file_icons, result.use_windows_file_icons);
    result.show_transfer_arrival_effect = read_check(
        context.show_transfer_arrival_effect,
        result.show_transfer_arrival_effect,
    );
    result.auto_expand_speed_graph = read_check(
        context.auto_expand_speed_graph,
        result.auto_expand_speed_graph,
    );
    if let Some(rm_idx) = read_combo(context.render_mode_combo) {
        result.render_mode = match rm_idx {
            1 => "hybrid".to_owned(),
            2 => "cpu".to_owned(),
            _ => "gpu".to_owned(),
        };
    }
    result.developer_mode = read_check(context.developer_mode, result.developer_mode);
    if is_live_hwnd(context.shortcut_new_transfer) {
        result.shortcut_new_transfer = get_window_text(context.shortcut_new_transfer).trim().to_owned();
        result.shortcut_open_settings = get_window_text(context.shortcut_open_settings).trim().to_owned();
        result.shortcut_toggle_console = get_window_text(context.shortcut_toggle_console).trim().to_owned();
        result.shortcut_toggle_graph = get_window_text(context.shortcut_toggle_graph).trim().to_owned();
        result.shortcut_edit_path = get_window_text(context.shortcut_edit_path).trim().to_owned();
    }

    result.transfer_preset = crate::platform::settings::TransferPreset::detect(&result)
        .key()
        .to_owned();

    result.clamp();
    Ok(result)
}

// ---------------------------------------------------------------------------------------------
// Child creation / layout
// ---------------------------------------------------------------------------------------------

fn to_wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

const K_COMBO_SUBCLASS_ID: usize = 0xCB01;

unsafe extern "system" fn combo_subclass_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _uid: usize,
    ref_data: usize,
) -> LRESULT {
    let context_ptr = ref_data as *const DialogContext;
    if !context_ptr.is_null() {
        let context = unsafe { &*context_ptr };
        if message == WM_PAINT && !context.high_contrast {
            // The shell paints the closed field (frame, selected text, chevron); the system's
            // classic frame and arrow never run, which is what the Fluent look needs.
            // SAFETY: BeginPaint/EndPaint are balanced; the DC is only used inside.
            unsafe {
                let mut paint = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut paint);
                paint_combo_field(context, hwnd, dc);
                let _ = EndPaint(hwnd, &paint);
            }
            return LRESULT(0);
        }
        if message == WM_ERASEBKGND && !context.high_contrast {
            // The paint above covers the whole field; erasing first would flash the class brush.
            return LRESULT(1);
        }
        if (message == WM_SETFOCUS || message == WM_KILLFOCUS || message == WM_ENABLE)
            && !context.high_contrast
        {
            // SAFETY: the combo is live; the outline depends on focus/enabled state.
            unsafe {
                let _ = InvalidateRect(hwnd, None, BOOL(0));
            }
        }
        if message == WM_CTLCOLOREDIT || message == WM_CTLCOLORSTATIC {
            let dc = HDC(wparam.0 as *mut core::ffi::c_void);
            unsafe {
                SetBkColor(
                    dc,
                    if context.high_contrast {
                        COLORREF(windows::Win32::Graphics::Gdi::GetSysColor(windows::Win32::Graphics::Gdi::COLOR_WINDOW))
                    } else if context.dark {
                        to_color_ref(theme::dark::K_SURFACE)
                    } else {
                        to_color_ref(theme::K_SURFACE)
                    },
                );
                SetTextColor(dc, context.colors.text_primary);
            }
            return LRESULT(context.surface_brush.0 as isize);
        } else if message == WM_NCDESTROY {
            let _ = RemoveWindowSubclass(hwnd, Some(combo_subclass_proc), K_COMBO_SUBCLASS_ID);
        }
    }
    DefSubclassProc(hwnd, message, wparam, lparam)
}

/// Applies the Windows dark "Combobox/CFD" visual style so drop-down lists and edit-style
/// controls match the dark surface instead of painting a white box. No-op when `dark` is false.
pub fn apply_dark_combo_theme(hwnd: HWND, dark: bool) {
    if hwnd.is_invalid() || !dark {
        return;
    }
    // Cached inside dark_controls: calling LoadLibraryW + GetProcAddress per control was measurable
    // latency on every page switch.
    crate::ui::dark_controls::set_window_theme(hwnd, Some("DarkMode_CFD"));
}

fn apply_dark_theme_to_control(hwnd: HWND, dark: bool) {
    // The function pointer is resolved once inside dark_controls rather than on every control.
    crate::ui::dark_controls::set_window_theme(
        hwnd,
        Some(if dark { "DarkMode_Explorer" } else { "Explorer" }),
    );
}

fn create_child(
    context: &mut DialogContext,
    parent: HWND,
    class_name: &str,
    text: &str,
    style: WINDOW_STYLE,
    x_dip: i32,
    y_dip: i32,
    width_dip: i32,
    height_dip: i32,
    id: i32,
    font: HFONT,
) -> HWND {
    let class_wide = to_wide(class_name);
    let text_wide = to_wide(text);
    // SAFETY: the class/text strings outlive the call; the control is owned by `parent`.
    let control = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR::from_raw(class_wide.as_ptr()),
            PCWSTR::from_raw(text_wide.as_ptr()),
            style,
            px(context, x_dip),
            px(context, y_dip),
            px(context, width_dip),
            px(context, height_dip),
            Some(&parent),
            Some(&HMENU(id as isize as *mut core::ffi::c_void)),
            context.instance,
            None,
        )
    };
    if let Ok(control) = control {
        if !font.is_invalid() {
            // SAFETY: the control and font are live.
            unsafe {
                SendMessageW(control, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
            }
        }
        if context.dark {
            if class_name.eq_ignore_ascii_case("EDIT") {
                // Themed edits paint the classic white face regardless of WM_CTLCOLOREDIT.
                crate::ui::dark_controls::disable_theming(control);
            } else {
                apply_dark_theme_to_control(control, true);
            }
        }
        if class_name.eq_ignore_ascii_case("COMBOBOX") {
            // Themed combos ignore WM_CTLCOLOR*; drop the theme so the palette brushes win.
            crate::ui::dark_controls::disable_theming(control);
            crate::ui::dark_controls::set_combo_item_height(control, px(context, 28));
            unsafe {
                let _ = SetWindowSubclass(
                    control,
                    Some(combo_subclass_proc),
                    K_COMBO_SUBCLASS_ID,
                    context as *const DialogContext as usize,
                );
            }
        }
        return control;
    }
    HWND(std::ptr::null_mut())
}

/// Marks a control that exists in the persisted settings but is **not enforced** by this build.
///
/// Being honest in the UI is better than a control that silently does nothing: the control is
/// disabled (so it cannot be mistaken for a working setting), its tooltip and its MSAA description
/// carry the translated reason plus a localized "not applied" suffix, and a check row's label no
/// longer toggles it. [`docs/settings-inert-inventory.md`](../../docs/settings-inert-inventory.md)
/// tracks the same list.
fn mark_not_applied(context: &DialogContext, control: HWND, reason: &str) {
    if control.is_invalid() {
        return;
    }
    // SAFETY: the control is live; disabling it only affects this dialog.
    unsafe {
        let _ = windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow(control, false);
    }
    let text = format!("{reason}\n{}", t("settings.inert.not_applied"));
    crate::ui::accessibility::set_description(control, &text);
    let wide = to_wide(&text);
    let mut tool = TTTOOLINFOW::default();
    tool.cbSize = size_of::<TTTOOLINFOW>() as u32;
    tool.uFlags = TTF_IDISHWND | TTF_SUBCLASS;
    tool.hwnd = context.hwnd;
    tool.uId = control.0 as usize;
    tool.lpszText = PWSTR(wide.as_ptr() as *mut u16);
    // SAFETY: the tooltip and record are live; the text is copied by the control.
    unsafe {
        let _ = SendMessageW(
            context.tooltip,
            TTM_ADDTOOLW,
            WPARAM(0),
            LPARAM(&mut tool as *mut TTTOOLINFOW as isize),
        );
    }
}

/// Applies [`mark_not_applied`] to the controls whose settings the engine ignores today.
///
/// Called once after the page controls are built. Removing an entry here is part of "wiring" it:
/// when the engine starts honouring a setting, stop disabling its control (and delete the now
/// unused `settings.inert.*` reason from all six language tables). The guard test
/// `tests/test_settings_dialog_control_ids.rs::inert_marks_match_the_unwired_settings` pins this
/// list so a stale mark cannot survive a wiring change.
fn mark_inert_controls(context: &DialogContext) {
    let inert = [
        // No consumer anywhere: the remote protocols use the site's own timeout.
        (context.timeout, t("settings.inert.network_timeout")),
        // The tray balloon path ignores the finish-minimized condition.
    // Balloon notify is now wired in `MainWindow::notify_transfer_complete`.
        // Forwarded to CopyOptions but never read by the engine.
        (
            context.delete_dirs_with_filter,
            t("settings.inert.delete_dirs_filter"),
        ),
    ];
    for (control, reason) in inert {
        mark_not_applied(context, control, reason);
    }
}

fn add_tooltip(context: &DialogContext, control: HWND) {
    if context.tooltip.is_invalid() || control.is_invalid() {
        return;
    }
    let mut tool = TTTOOLINFOW::default();
    tool.cbSize = size_of::<TTTOOLINFOW>() as u32;
    tool.uFlags = TTF_IDISHWND | TTF_SUBCLASS;
    tool.hwnd = context.hwnd;
    tool.uId = control.0 as usize;
    tool.lpszText = PWSTR(-1isize as *mut u16);
    // SAFETY: the tooltip and the tool record are live for the call.
    unsafe {
        SendMessageW(
            context.tooltip,
            TTM_ADDTOOLW,
            WPARAM(0),
            LPARAM(&mut tool as *mut TTTOOLINFOW as isize),
        );
    }
}

fn create_page_control(
    context: &mut DialogContext,
    page: i32,
    kind: FieldKind,
    font_kind: FontKind,
    class_name: &str,
    text: &str,
    style: u32,
    top_dip: i32,
    height_dip: i32,
    width_dip: i32,
    id: i32,
) -> HWND {
    let font = match font_kind {
        FontKind::Section => context.section_font,
        FontKind::Caption => context.caption_font,
        _ => context.body_font,
    };
    let page_window = context.page;
    let control = create_child(
        context,
        page_window,
        class_name,
        text,
        // Create lazy page controls hidden so they never paint at default coordinates before
        // `layout_page_controls` positions and shows the active page atomically.
        win_style(&[WS_CHILD.0, style]),
        K_PAGE_PADDING_DIP,
        top_dip,
        if width_dip > 0 { width_dip } else { 200 },
        height_dip,
        id,
        font,
    );
    if !control.is_invalid() {
        context.page_controls.push(PageControl {
            hwnd: control,
            page,
            kind,
            top_dip,
            height_dip,
            width_dip,
            font: font_kind,
        });
        if matches!(
            kind,
            FieldKind::Section
                | FieldKind::Label
                | FieldKind::PathLabel
                | FieldKind::RowSubtitle
                | FieldKind::Caption
        ) {
            add_tooltip(context, control);
        }
    }
    control
}

/// Builds the drive-letter picker: a live list of present volumes plus the three action buttons,
/// all housed inside one clean full-width card so descriptions are never clipped and buttons never
/// overflow the card border.
///
/// The free-text boxes for `parallel_drives` / `drive_groups` remain the source of truth (so power
/// users can still type `CE` or `CD,EF`), but nobody has to guess which letters exist any more.
fn add_drive_picker(context: &mut DialogContext, page: i32, y: &mut i32) -> HWND {
    // Full-width caption above the card on the canvas.
    let _ = create_page_control(
        context,
        page,
        FieldKind::Caption,
        FontKind::Caption,
        "STATIC",
        t("settings.drive.pick_hint"),
        SS_LEFT.0 | SS_CENTERIMAGE.0,
        *y,
        K_CAPTION_HEIGHT_DIP,
        0,
        0,
    );
    *y += K_CAPTION_HEIGHT_DIP + 4;

    let card_top = *y;
    let list_h = 156;
    let inner_pad_top = 12;
    let gap = 10;
    let btn_h = K_CONTROL_HEIGHT_DIP;
    let inner_pad_bottom = 12;
    let card_h = inner_pad_top + list_h + gap + btn_h + inner_pad_bottom;

    let list = create_page_control(
        context,
        page,
        FieldKind::DriveList,
        FontKind::Body,
        "LISTBOX",
        "",
        // Owner-drawn Windows 11 Fluent card list (no harsh outer border, multi-select).
        WS_VSCROLL.0
            | WS_TABSTOP.0
            | (LBS_OWNERDRAWFIXED as u32)
            | (LBS_HASSTRINGS as u32)
            | (LBS_MULTIPLESEL as u32)
            | (LBS_NOTIFY as u32)
            | (LBS_NOINTEGRALHEIGHT as u32),
        card_top + inner_pad_top,
        list_h,
        0,
        ID_DRIVE_LIST,
    );
    if !list.is_invalid() {
        unsafe {
            let _ = SendMessageW(
                list,
                LB_SETITEMHEIGHT,
                WPARAM(0),
                LPARAM(px(context, 48) as isize),
            );
        }
    }

    let btn_y = card_top + inner_pad_top + list_h + gap;
    let _ = create_page_control(
        context,
        page,
        FieldKind::TripleButtonA,
        FontKind::Body,
        "BUTTON",
        t("settings.drive.add_parallel"),
        BS_OWNERDRAW as u32 | WS_TABSTOP.0,
        btn_y,
        btn_h,
        0,
        ID_BTN_DRIVE_ADD_PARALLEL,
    );
    let _ = create_page_control(
        context,
        page,
        FieldKind::TripleButtonB,
        FontKind::Body,
        "BUTTON",
        t("settings.drive.add_group"),
        BS_OWNERDRAW as u32 | WS_TABSTOP.0,
        btn_y,
        btn_h,
        0,
        ID_BTN_DRIVE_ADD_GROUP,
    );
    let _ = create_page_control(
        context,
        page,
        FieldKind::TripleButtonC,
        FontKind::Body,
        "BUTTON",
        t("settings.drive.refresh"),
        BS_OWNERDRAW as u32 | WS_TABSTOP.0,
        btn_y,
        btn_h,
        0,
        ID_BTN_DRIVE_REFRESH,
    );
    context.row_cards.push((page, card_top, card_h));
    *y = card_top + card_h + 8;

    list
}

/// Re-enumerates the drives into the picker list, preserving the current selection.
fn refresh_drive_picker(context: &mut DialogContext) {
    if context.drive_list.is_invalid() {
        return;
    }
    let selected: Vec<char> = selected_drive_letters(context);
    let entries = crate::platform::drives::enumerate_drives();

    // SAFETY: the list box is live; every call is balanced with the buffer we allocate below.
    unsafe {
        let _ = SendMessageW(context.drive_list, LB_RESETCONTENT, WPARAM(0), LPARAM(0));
        for entry in &entries {
            let wide = to_wide(&entry.describe());
            let _ = SendMessageW(
                context.drive_list,
                LB_ADDSTRING,
                WPARAM(0),
                LPARAM(wide.as_ptr() as isize),
            );
        }
        // Restore the previous selection so a refresh does not lose the user's work.
        for (index, entry) in entries.iter().enumerate() {
            if selected.contains(&entry.letter) {
                SendMessageW(
                    context.drive_list,
                    LB_SETSEL,
                    WPARAM(1),
                    LPARAM(index as isize),
                );
            }
        }
    }
    context.drive_entries = entries;
}

/// Letters currently selected in the drive picker.
fn selected_drive_letters(context: &DialogContext) -> Vec<char> {
    let mut letters = Vec::new();
    if context.drive_list.is_invalid() {
        return letters;
    }
    let count = context.drive_entries.len();
    for index in 0..count {
        // SAFETY: the list box is live and the index is within the item count.
        let state = unsafe {
            SendMessageW(
                context.drive_list,
                LB_GETSEL,
                WPARAM(index),
                LPARAM(0),
            )
        }
        .0;
        if state > 0 {
            letters.push(context.drive_entries[index].letter);
        }
    }
    letters
}

fn add_section(context: &mut DialogContext, page: i32, text: &str, y: &mut i32) {
    // Sections are headers on the canvas, not card titles: leave room above every section but the
    // first one on a page.
    if *y > K_PAGE_PADDING_DIP + K_PAGE_TITLE_BLOCK_DIP {
        *y += K_SECTION_TOP_GAP_DIP;
    }
    create_page_control(
        context,
        page,
        FieldKind::Section,
        FontKind::Section,
        "STATIC",
        text,
        SS_LEFT.0 | SS_CENTERIMAGE.0,
        *y,
        K_SECTION_HEIGHT_DIP,
        0,
        0,
    );
    *y += K_SECTION_HEIGHT_DIP + K_SECTION_GAP_DIP;
}

fn add_label(context: &mut DialogContext, page: i32, text: &str, y: i32) {
    create_page_control(
        context,
        page,
        FieldKind::Label,
        FontKind::Body,
        "STATIC",
        text,
        // Ellipsized: on a narrow page the label column shrinks, and a translated label must
        // never be cut mid-glyph or run under its control.
        SS_LEFT.0 | SS_CENTERIMAGE.0 | SS_ENDELLIPSIS.0,
        y + 12,
        24,
        K_LABEL_COLUMN_DIP,
        0,
    );
}

#[allow(clippy::too_many_arguments)]
fn add_field_row(
    context: &mut DialogContext,
    page: i32,
    y: &mut i32,
    label: &str,
    class_name: &str,
    value: &str,
    style: u32,
    width_dip: i32,
    id: i32,
    height_dip: i32,
) -> HWND {
    add_label(context, page, label, *y);
    let control_y = if class_name == "COMBOBOX" { *y + 10 } else { *y + 11 };
    let control = create_page_control(
        context,
        page,
        FieldKind::Field,
        FontKind::Body,
        class_name,
        value,
        style,
        control_y,
        height_dip,
        width_dip,
        id,
    );
    crate::ui::accessibility::label_control(control, label, "");
    context.row_cards.push((page, *y, K_ROW_CARD_HEIGHT_DIP));
    *y += K_ROW_HEIGHT_DIP;
    control
}

#[allow(clippy::too_many_arguments)]
fn add_field_row_with_desc(
    context: &mut DialogContext,
    page: i32,
    y: &mut i32,
    label: &str,
    desc: &str,
    class_name: &str,
    value: &str,
    style: u32,
    width_dip: i32,
    id: i32,
    height_dip: i32,
) -> HWND {
    create_page_control(
        context,
        page,
        FieldKind::Label,
        FontKind::Body,
        "STATIC",
        label,
        SS_LEFT.0 | SS_NOPREFIX_STYLE,
        *y + 8,
        22,
        K_LABEL_COLUMN_DIP,
        0,
    );
    create_page_control(
        context,
        page,
        FieldKind::RowSubtitle,
        FontKind::Caption,
        "STATIC",
        desc,
        SS_LEFT.0 | SS_NOPREFIX_STYLE,
        *y + 32,
        34,
        width_dip,
        0,
    );
    let control_y = if class_name == "COMBOBOX" { *y + 22 } else { *y + 23 };
    let control = create_page_control(
        context,
        page,
        FieldKind::Field,
        FontKind::Body,
        class_name,
        value,
        style,
        control_y,
        height_dip,
        width_dip,
        id,
    );
    crate::ui::accessibility::label_control(control, label, desc);
    context.row_cards.push((page, *y, 76));
    *y += 80;
    control
}

fn add_full_field_row(
    context: &mut DialogContext,
    page: i32,
    y: &mut i32,
    label: &str,
    style: u32,
    id: i32,
) -> HWND {
    add_label(context, page, label, *y);
    let control = create_page_control(
        context,
        page,
        FieldKind::FullField,
        FontKind::Body,
        "EDIT",
        "",
        style,
        *y + 11,
        26,
        0,
        id,
    );
    crate::ui::accessibility::label_control(control, label, "");
    context.row_cards.push((page, *y, K_ROW_CARD_HEIGHT_DIP));
    *y += K_ROW_HEIGHT_DIP;
    add_tooltip(context, control);
    control
}

fn add_path_field_with_browse_row(
    context: &mut DialogContext,
    page: i32,
    y: &mut i32,
    label: &str,
    style: u32,
    edit_id: i32,
    browse_id: i32,
) -> HWND {
    create_page_control(
        context,
        page,
        FieldKind::PathLabel,
        FontKind::Body,
        "STATIC",
        label,
        SS_LEFT.0 | SS_CENTERIMAGE.0 | SS_ENDELLIPSIS.0,
        *y + 12,
        24,
        160,
        0,
    );
    let control = create_page_control(
        context,
        page,
        FieldKind::PathWithBrowseEdit,
        FontKind::Body,
        "EDIT",
        "",
        style,
        *y + 11,
        26,
        0,
        edit_id,
    );
    let _browse_btn = create_page_control(
        context,
        page,
        FieldKind::PathWithBrowseBtn,
        FontKind::Body,
        "BUTTON",
        t("ui.browse"),
        BS_OWNERDRAW as u32 | WS_TABSTOP.0,
        *y + 10,
        28,
        88,
        browse_id,
    );
    context.row_cards.push((page, *y, K_ROW_CARD_HEIGHT_DIP));
    *y += K_ROW_HEIGHT_DIP;
    add_tooltip(context, control);
    crate::ui::accessibility::label_control(control, label, "");
    control
}

fn add_check_row(
    context: &mut DialogContext,
    page: i32,
    y: &mut i32,
    label: &str,
    id: i32,
) -> HWND {
    let control = create_page_control(
        context,
        page,
        FieldKind::Check,
        FontKind::Body,
        "BUTTON",
        "",
        BS_AUTOCHECKBOX as u32 | WS_TABSTOP.0,
        *y + 10,
        28,
        85,
        id,
    );
    let ctx_ptr = context as *const _ as usize;
    if !control.is_invalid() {
        let _ = unsafe {
            windows::Win32::UI::Shell::SetWindowSubclass(
                control,
                Some(toggle_switch_subclass_proc),
                K_TOGGLE_SUBCLASS_ID,
                ctx_ptr,
            )
        };
    }
    crate::ui::accessibility::label_control(control, label, "");
    let _label_ctrl = create_page_control(
        context,
        page,
        FieldKind::CheckLabel,
        FontKind::Body,
        "STATIC",
        label,
        SS_LEFT.0 | SS_CENTERIMAGE.0 | SS_ENDELLIPSIS.0 | SS_NOTIFY_STYLE,
        *y + 12,
        24,
        0,
        id + 2000,
    );
    context.row_cards.push((page, *y, K_ROW_CARD_HEIGHT_DIP));
    *y += K_ROW_HEIGHT_DIP;
    control
}

fn add_check_row_with_desc(
    context: &mut DialogContext,
    page: i32,
    y: &mut i32,
    label: &str,
    desc: &str,
    id: i32,
) -> HWND {
    let control = create_page_control(
        context,
        page,
        FieldKind::Check,
        FontKind::Body,
        "BUTTON",
        "",
        BS_AUTOCHECKBOX as u32 | WS_TABSTOP.0,
        *y + 18,
        28,
        85,
        id,
    );
    let ctx_ptr = context as *const _ as usize;
    if !control.is_invalid() {
        let _ = unsafe {
            windows::Win32::UI::Shell::SetWindowSubclass(
                control,
                Some(toggle_switch_subclass_proc),
                K_TOGGLE_SUBCLASS_ID,
                ctx_ptr,
            )
        };
    }
    crate::ui::accessibility::label_control(control, label, desc);
    let _label_ctrl = create_page_control(
        context,
        page,
        FieldKind::CheckLabel,
        FontKind::Body,
        "STATIC",
        label,
        SS_LEFT.0 | SS_NOTIFY_STYLE,
        *y + 8,
        22,
        0,
        id + 2000,
    );
    create_page_control(
        context,
        page,
        FieldKind::RowSubtitle,
        FontKind::Caption,
        "STATIC",
        desc,
        SS_LEFT.0 | SS_NOPREFIX_STYLE,
        *y + 32,
        34,
        0,
        0,
    );
    context.row_cards.push((page, *y, 76));
    *y += 80;
    control
}

fn ensure_page_built(context: &mut DialogContext, target_page: i32) {
    let idx = target_page as usize;
    if idx >= PAGE_COUNT || context.page_built[idx] {
        return;
    }
    if !context.page.is_invalid() {
        unsafe {
            let _ = SendMessageW(context.page, WM_SETREDRAW, WPARAM(0), LPARAM(0));
        }
    }
    build_single_page(context, target_page);
    context.page_built[idx] = true;
    let working = context.working.clone();
    apply_to_controls(context, &working);
    mark_inert_controls(context);
    if !context.page.is_invalid() {
        unsafe {
            let _ = SendMessageW(context.page, WM_SETREDRAW, WPARAM(1), LPARAM(0));
        }
    }
}

fn build_single_page(context: &mut DialogContext, target_page: i32) {
    // Owner-drawn so the closed field and the drop-down list use the palette instead of the
    // system white face (`CBS_HASSTRINGS` keeps `CB_GETLBTEXT` working for us).
    // Owner-drawn only when no screen reader is running: an owner-drawn combo exposes no accessible
    // name/value, so accessibility wins over dark-theme fidelity (see dark_controls::screen_reader_active).
    let combo_style = CBS_DROPDOWNLIST as u32
        | WS_VSCROLL.0
        | WS_TABSTOP.0
        | crate::ui::dark_controls::combo_owner_draw_bits();
    // Editable combos keep their native edit child (owner-drawing a `CBS_DROPDOWN` also paints
    // over that child); dropping the theme is enough for `WM_CTLCOLOREDIT` to colour it.
    let num_combo_style = CBS_DROPDOWN as u32 | WS_VSCROLL.0 | WS_TABSTOP.0;

    // ---- Page 0: General: language, policy ----
    if target_page == PAGE_GENERAL {
    let page = PAGE_GENERAL;
    let mut y = K_PAGE_PADDING_DIP + K_PAGE_TITLE_BLOCK_DIP;
    context.language = add_field_row(
        context,
        page,
        &mut y,
        t("settings.general.language"),
        "COMBOBOX",
        "",
        combo_style,
        180,
        ID_LANGUAGE,
        200,
    );
    context.policy = add_field_row(
        context,
        page,
        &mut y,
        t("settings.general.policy"),
        "COMBOBOX",
        "",
        combo_style,
        180,
        ID_POLICY,
        200,
    );
    context.default_mode = add_field_row(
        context,
        page,
        &mut y,
        t("settings.mode.default"),
        "COMBOBOX",
        "",
        combo_style,
        220,
        ID_DEFAULT_MODE,
        200,
    );
    context.decimal_units = add_check_row(
        context,
        page,
        &mut y,
        t("settings.misc.decimal_units"),
        ID_DECIMAL_UNITS,
    );
    context.confirm_execute = add_check_row(
        context,
        page,
        &mut y,
        t("settings.misc.confirm_execute"),
        ID_CONFIRM_EXECUTE,
    );
    context.ctrl_confirm = add_check_row(
        context,
        page,
        &mut y,
        t("settings.misc.ctrl_confirm"),
        ID_CTRL_CONFIRM,
    );
    context.speed_display_mode = add_field_row(
        context,
        page,
        &mut y,
        t("settings.misc.speed_display"),
        "COMBOBOX",
        "",
        combo_style,
        200,
        ID_SPEED_DISPLAY_MODE,
        200,
    );
    context.info_update_span = add_field_row(
        context,
        page,
        &mut y,
        t("settings.misc.update_span"),
        "COMBOBOX",
        "",
        combo_style,
        140,
        ID_INFO_UPDATE_SPAN,
        200,
    );
    context.balloon_notify = add_check_row(
        context,
        page,
        &mut y,
        t("settings.misc.balloon_notify"),
        ID_BALLOON_NOTIFY,
    );
    add_section(context, page, t("settings.misc.speed_checkboxes_title"), &mut y);
    context.speed_src = add_check_row(
        context,
        page,
        &mut y,
        t("settings.misc.speed_src_checkbox"),
        ID_SPEED_SRC,
    );
    context.speed_dest = add_check_row(
        context,
        page,
        &mut y,
        t("settings.misc.speed_dest_checkbox"),
        ID_SPEED_DEST,
    );
    context.speed_both = add_check_row(
        context,
        page,
        &mut y,
        t("settings.misc.speed_both_checkbox"),
        ID_SPEED_BOTH,
    );
    context.welcome_btn = create_page_control(
        context,
        page,
        FieldKind::ButtonA,
        FontKind::Body,
        "BUTTON",
        t("settings.general.welcome"),
        BS_OWNERDRAW as u32 | WS_TABSTOP.0,
        y,
        K_CONTROL_HEIGHT_DIP,
        260,
        ID_WELCOME_WIZARD,
    );
    crate::ui::accessibility::label_control(
        context.welcome_btn,
        t("settings.general.welcome"),
        "",
    );
    y += K_ROW_HEIGHT_DIP;
    context.default_dest_dir = add_path_field_with_browse_row(
        context,
        page,
        &mut y,
        crate::ui::i18n::tf("settings.default_dest_dir"),
        WS_BORDER.0 | WS_TABSTOP.0 | ES_AUTOHSCROLL as u32,
        ID_DEFAULT_DEST_DIR,
        ID_DEFAULT_DEST_BROWSE,
    );
    context.queue_when_busy = add_check_row(
        context,
        page,
        &mut y,
        crate::ui::i18n::tf("settings.queue_when_busy"),
        ID_QUEUE_WHEN_BUSY,
    );
    context.use_windows_file_icons = add_check_row(
        context,
        page,
        &mut y,
        crate::ui::i18n::tf("settings.use_windows_file_icons"),
        ID_USE_WINDOWS_FILE_ICONS,
    );
    context.show_transfer_arrival_effect = add_check_row(
        context,
        page,
        &mut y,
        crate::ui::i18n::tf("settings.show_transfer_arrival_effect"),
        ID_SHOW_ARRIVAL_EFFECT,
    );
    context.auto_expand_speed_graph = add_check_row(
        context,
        page,
        &mut y,
        crate::ui::i18n::tf("settings.auto_expand_speed_graph"),
        ID_AUTO_EXPAND_SPEED_GRAPH,
    );
    context.render_mode_combo = add_field_row(
        context,
        page,
        &mut y,
        t("settings.render_mode"),
        "COMBOBOX",
        "",
        WS_TABSTOP.0 | CBS_DROPDOWNLIST as u32 | WS_VSCROLL.0,
        240,
        ID_RENDER_MODE,
        160,
    );
    fill_render_mode_combo(context.render_mode_combo, "gpu");
    context.developer_mode = add_check_row(
        context,
        page,
        &mut y,
        t("settings.developer_mode"),
        ID_DEVELOPER_MODE,
    );
    y += 12;
    add_label(context, page, t("settings.shortcuts.heading"), y);
    y += 28;
    context.shortcut_new_transfer = add_field_row(
        context,
        page,
        &mut y,
        t("shortcuts.new_transfer"),
        "EDIT",
        "Ctrl+N",
        WS_TABSTOP.0 | WS_BORDER.0 | ES_AUTOHSCROLL as u32,
        160,
        ID_SHORTCUT_NEW_TRANSFER,
        28,
    );
    context.shortcut_open_settings = add_field_row(
        context,
        page,
        &mut y,
        t("shortcuts.open_settings"),
        "EDIT",
        "Ctrl+,",
        WS_TABSTOP.0 | WS_BORDER.0 | ES_AUTOHSCROLL as u32,
        160,
        ID_SHORTCUT_OPEN_SETTINGS,
        28,
    );
    context.shortcut_toggle_console = add_field_row(
        context,
        page,
        &mut y,
        t("shortcuts.toggle_console"),
        "EDIT",
        "Ctrl+`",
        WS_TABSTOP.0 | WS_BORDER.0 | ES_AUTOHSCROLL as u32,
        160,
        ID_SHORTCUT_TOGGLE_CONSOLE,
        28,
    );
    context.shortcut_toggle_graph = add_field_row(
        context,
        page,
        &mut y,
        t("shortcuts.toggle_graph"),
        "EDIT",
        "Ctrl+G",
        WS_TABSTOP.0 | WS_BORDER.0 | ES_AUTOHSCROLL as u32,
        160,
        ID_SHORTCUT_TOGGLE_GRAPH,
        28,
    );
    context.shortcut_edit_path = add_field_row(
        context,
        page,
        &mut y,
        t("shortcuts.edit_path"),
        "EDIT",
        "Ctrl+L",
        WS_TABSTOP.0 | WS_BORDER.0 | ES_AUTOHSCROLL as u32,
        160,
        ID_SHORTCUT_EDIT_PATH,
        28,
    );
    let _reset_btn = add_field_row(
        context,
        page,
        &mut y,
        "",
        "BUTTON",
        t("settings.shortcuts.reset"),
        WS_TABSTOP.0 | BS_OWNERDRAW as u32,
        160,
        ID_SHORTCUT_RESET,
        30,
    );
    add_section(context, page, t("settings.shortcuts.global_heading"), &mut y);
    context.global_hotkey_enabled = add_check_row(
        context,
        page,
        &mut y,
        t("settings.shortcuts.global_enable"),
        ID_GLOBAL_HOTKEY_ENABLED,
    );
    context.global_hotkey = add_field_row(
        context,
        page,
        &mut y,
        t("settings.shortcuts.global_chord"),
        "EDIT",
        crate::platform::hotkey::DEFAULT_GLOBAL_HOTKEY,
        WS_TABSTOP.0 | WS_BORDER.0 | ES_AUTOHSCROLL as u32,
        160,
        ID_GLOBAL_HOTKEY,
        28,
    );
    add_section(context, page, t("settings.backup.heading"), &mut y);
    let _export_btn = add_field_row(
        context,
        page,
        &mut y,
        "",
        "BUTTON",
        t("settings.backup.export"),
        WS_TABSTOP.0 | BS_OWNERDRAW as u32,
        200,
        ID_BTN_SETTINGS_EXPORT,
        30,
    );
    let _import_btn = add_field_row(
        context,
        page,
        &mut y,
        "",
        "BUTTON",
        t("settings.backup.import"),
        WS_TABSTOP.0 | BS_OWNERDRAW as u32,
        200,
        ID_BTN_SETTINGS_IMPORT,
        30,
    );
    let _reset_all_btn = add_field_row(
        context,
        page,
        &mut y,
        "",
        "BUTTON",
        t("settings.backup.reset"),
        WS_TABSTOP.0 | BS_OWNERDRAW as u32,
        200,
        ID_BTN_SETTINGS_RESET,
        30,
    );
    context.page_content_bottom[PAGE_GENERAL as usize] = y + K_PAGE_PADDING_DIP;
    }

    // ---- Page 1: Performance & Low-Level I/O (Transfer) ----
    if target_page == PAGE_TRANSFER {
    let page = PAGE_TRANSFER;
    let mut y = K_PAGE_PADDING_DIP + K_PAGE_TITLE_BLOCK_DIP;
    {
        let _ = create_page_control(
            context,
            page,
            FieldKind::Caption,
            FontKind::Caption,
            "STATIC",
            t("settings.preset.label"),
            SS_LEFT.0 | SS_CENTERIMAGE.0,
            y,
            K_CAPTION_HEIGHT_DIP,
            0,
            0,
        );
        y += K_CAPTION_HEIGHT_DIP + 4;
        let card_top = y;
        context.preset_card_top_dip = card_top;
        let inner_pad = 10;
        let btn_h = K_CONTROL_HEIGHT_DIP;
        let card_h = inner_pad * 2 + btn_h;
        let btn_y = card_top + inner_pad;
        let btn_style = BS_OWNERDRAW as u32 | WS_TABSTOP.0;
        context.preset_balanced = create_page_control(
            context,
            page,
            FieldKind::PresetSegment(0),
            FontKind::Body,
            "BUTTON",
            t("settings.preset.balanced"),
            btn_style,
            btn_y,
            btn_h,
            0,
            ID_PRESET_BALANCED,
        );
        context.preset_nvme = create_page_control(
            context,
            page,
            FieldKind::PresetSegment(1),
            FontKind::Body,
            "BUTTON",
            t("settings.preset.nvme"),
            btn_style,
            btn_y,
            btn_h,
            0,
            ID_PRESET_NVME,
        );
        context.preset_hdd = create_page_control(
            context,
            page,
            FieldKind::PresetSegment(2),
            FontKind::Body,
            "BUTTON",
            t("settings.preset.hdd"),
            btn_style,
            btn_y,
            btn_h,
            0,
            ID_PRESET_HDD,
        );
        context.preset_nas = create_page_control(
            context,
            page,
            FieldKind::PresetSegment(3),
            FontKind::Body,
            "BUTTON",
            t("settings.preset.nas"),
            btn_style,
            btn_y,
            btn_h,
            0,
            ID_PRESET_NAS,
        );
        context.preset_custom_badge = create_page_control(
            context,
            page,
            FieldKind::PresetSegment(4),
            FontKind::Body,
            "BUTTON",
            t("settings.preset.custom"),
            BS_OWNERDRAW as u32,
            btn_y,
            btn_h,
            0,
            ID_PRESET_CUSTOM_BADGE,
        );
        context.row_cards.push((page, card_top, card_h));
        y = card_top + card_h + 8;
    }
    context.disk_aware_queue = add_check_row_with_desc(
        context,
        page,
        &mut y,
        t("settings.transfer.disk_aware_queue"),
        t("settings.desc.disk_aware_queue"),
        ID_DISK_AWARE_QUEUE,
    );
    context.workers = add_field_row_with_desc(
        context,
        page,
        &mut y,
        t("settings.general.workers"),
        t("settings.desc.workers"),
        "COMBOBOX",
        "0 (Auto)",
        num_combo_style,
        140,
        ID_WORKERS,
        200,
    );
    populate_presets(context.workers, &["0 (Auto)", "1", "2", "4", "8", "16", "24", "32"]);

    context.buffer = add_field_row_with_desc(
        context,
        page,
        &mut y,
        t("settings.general.buffer"),
        t("settings.desc.buffer"),
        "COMBOBOX",
        "32",
        num_combo_style,
        140,
        ID_BUFFER,
        200,
    );
    populate_presets(
        context.buffer,
        &[
            "1", "2", "4", "8", "16", "32", "64", "128", "256", "512", "1024", "2048", "4096",
        ],
    );

    context.small_file = add_field_row_with_desc(
        context,
        page,
        &mut y,
        t("settings.general.small_file"),
        t("settings.desc.small_file"),
        "COMBOBOX",
        "256",
        num_combo_style,
        140,
        ID_SMALL_FILE,
        200,
    );
    populate_presets(
        context.small_file,
        &["0 (Disabled)", "64", "128", "256", "512", "1024", "2048", "4096", "8192"],
    );

    context.io_unit_mb = add_field_row_with_desc(
        context,
        page,
        &mut y,
        t("settings.io.unit_mb"),
        t("settings.desc.io_unit"),
        "COMBOBOX",
        "2",
        num_combo_style,
        140,
        ID_IO_UNIT_MB,
        200,
    );
    populate_presets(context.io_unit_mb, &["1", "2", "4", "8", "16", "32"]);

    context.overlap_io_num = add_field_row_with_desc(
        context,
        page,
        &mut y,
        t("settings.io.overlap_num"),
        t("settings.desc.overlap_num"),
        "COMBOBOX",
        "8",
        num_combo_style,
        140,
        ID_OVERLAP_IO_NUM,
        200,
    );
    populate_presets(context.overlap_io_num, &["1", "2", "4", "8", "16", "32"]);

    attach_numeric_subclass(context.workers, 0, 32);
    attach_numeric_subclass(context.buffer, 1, 4096);
    attach_numeric_subclass(context.small_file, 0, 16384);
    attach_numeric_subclass(context.io_unit_mb, 1, 64);
    attach_numeric_subclass(context.overlap_io_num, 1, 32);

    context.no_overlap_removable = add_check_row_with_desc(
        context,
        page,
        &mut y,
        t("settings.io.no_overlap_removable"),
        t("settings.desc.no_overlap_removable"),
        ID_NO_OVERLAP_REMOVABLE,
    );

    context.retry = add_field_row_with_desc(
        context,
        page,
        &mut y,
        t("settings.transfer.retry"),
        t("settings.desc.retry"),
        "COMBOBOX",
        "3",
        num_combo_style,
        140,
        ID_RETRY,
        200,
    );
    populate_presets(context.retry, &["0", "1", "3", "5", "10"]);

    context.timeout = add_field_row(
        context,
        page,
        &mut y,
        t("settings.transfer.timeout"),
        "COMBOBOX",
        "30",
        num_combo_style,
        140,
        ID_TIMEOUT,
        200,
    );
    populate_presets(context.timeout, &["5", "10", "15", "30", "60", "120", "300"]);

    attach_numeric_subclass(context.retry, 0, 100);
    attach_numeric_subclass(context.timeout, 1, 3600);

    context.direct_io = add_check_row_with_desc(
        context,
        page,
        &mut y,
        t("settings.perf.direct_io"),
        t("settings.desc.direct_io"),
        ID_DIRECT_IO,
    );

    context.direct_io_thresh = add_field_row_with_desc(
        context,
        page,
        &mut y,
        t("settings.perf.direct_io_thresh"),
        t("settings.desc.direct_io_thresh"),
        "COMBOBOX",
        "16",
        num_combo_style,
        140,
        ID_DIRECT_IO_THRESH,
        200,
    );
    populate_presets(context.direct_io_thresh, &["4", "8", "16", "32", "64", "128"]);
    attach_numeric_subclass(context.direct_io_thresh, 1, 1024);

    context.write_through = add_check_row_with_desc(
        context,
        page,
        &mut y,
        t("settings.perf.write_through"),
        t("settings.desc.write_through"),
        ID_WRITE_THROUGH,
    );

    context.speed_limit = add_field_row_with_desc(
        context,
        page,
        &mut y,
        t("settings.perf.speed_limit"),
        t("settings.desc.speed_limit"),
        "COMBOBOX",
        "0 (Unlimited)",
        num_combo_style,
        140,
        ID_SPEED_LIMIT,
        200,
    );
    populate_presets(context.speed_limit, &["0 (Unlimited)", "10", "25", "50", "100", "250", "500"]);
    attach_numeric_subclass(context.speed_limit, 0, 10000);

    context.low_io = add_check_row_with_desc(
        context,
        page,
        &mut y,
        t("settings.perf.low_io"),
        t("settings.desc.low_io"),
        ID_LOW_IO,
    );

    context.cpu_affinity = add_field_row_with_desc(
        context,
        page,
        &mut y,
        t("settings.cpu.affinity"),
        t("settings.desc.cpu_affinity"),
        "COMBOBOX",
        "",
        combo_style,
        240,
        ID_CPU_AFFINITY,
        200,
    );
    // The selected option is the combo's tooltip text, so the full explanation lives in the MSAA
    // description: one worker thread performs both the read and the write.
    crate::ui::accessibility::set_description(
        context.cpu_affinity,
        t("settings.cpu.affinity_hint"),
    );

    add_section(context, page, t("settings.transfer.verify"), &mut y);

    context.verify = add_check_row_with_desc(
        context,
        page,
        &mut y,
        t("settings.transfer.verify"),
        t("settings.desc.verify"),
        ID_VERIFY,
    );

    context.hash_algo = add_field_row_with_desc(
        context,
        page,
        &mut y,
        t("settings.verify.hash_algo"),
        t("settings.desc.hash_algo"),
        "COMBOBOX",
        "",
        combo_style,
        180,
        ID_HASH_ALGO,
        200,
    );

    context.verify_perfect = add_field_row(
        context,
        page,
        &mut y,
        t("settings.verify.mode"),
        "COMBOBOX",
        "",
        combo_style,
        220,
        ID_VERIFY_PERFECT,
        200,
    );

    context.at_verify_error = add_field_row(
        context,
        page,
        &mut y,
        t("settings.verify.action_label"),
        "COMBOBOX",
        "",
        combo_style,
        220,
        ID_AT_VERIFY_ERROR,
        200,
    );

    context.timestamp_1980 = add_check_row(
        context,
        page,
        &mut y,
        t("settings.verify.timestamp_1980"),
        ID_TIMESTAMP_1980,
    );

    context.resume_1980 = add_check_row(
        context,
        page,
        &mut y,
        t("settings.verify.resume_1980"),
        ID_RESUME_1980,
    );

    context.add_verify_info = add_check_row(
        context,
        page,
        &mut y,
        t("settings.verify.add_verify_info"),
        ID_ADD_VERIFY_INFO,
    );

    context.log_src_hash = add_check_row(
        context,
        page,
        &mut y,
        t("settings.verify.log_src_hash"),
        ID_LOG_SRC_HASH,
    );

    context.rate_includes_verify = add_check_row(
        context,
        page,
        &mut y,
        t("settings.verify.rate_includes_verify"),
        ID_RATE_INCLUDES_VERIFY,
    );

    context.timestamp_tolerance = add_field_row(
        context,
        page,
        &mut y,
        t("settings.copy.tolerance"),
        "COMBOBOX",
        "0",
        num_combo_style,
        140,
        ID_TIMESTAMP_TOLERANCE,
        200,
    );
    populate_presets(context.timestamp_tolerance, &["0", "1", "10", "100", "1000", "2000"]);
    attach_numeric_subclass(context.timestamp_tolerance, 0, 3_600_000);

    context.dst_mode = add_field_row(
        context,
        page,
        &mut y,
        t("settings.copy.dst_mode"),
        "COMBOBOX",
        "",
        combo_style,
        240,
        ID_DST_MODE,
        200,
    );

    context.dst_grace = add_check_row(
        context,
        page,
        &mut y,
        t("settings.copy.dst_grace"),
        ID_DST_GRACE,
    );

    context.page_content_bottom[PAGE_TRANSFER as usize] = y + K_PAGE_PADDING_DIP;
    }

    // ---- Page 2: Filters & Rules ----
    if target_page == PAGE_FILTERS {
    let page = PAGE_FILTERS;
    let mut y = K_PAGE_PADDING_DIP + K_PAGE_TITLE_BLOCK_DIP;

    context.filter_include = add_full_field_row(
        context,
        page,
        &mut y,
        t("settings.filter.include_files"),
        WS_BORDER.0 | WS_TABSTOP.0 | ES_AUTOHSCROLL as u32,
        ID_FILTER_INCLUDE,
    );

    // Quick File Format Preset chips
    {
        let card_top = y;
        let btn_y = card_top + 10;
        let presets: &[(i32, &str)] = &[
            (ID_FILTER_FMT_ALL, crate::ui::i18n::tf("settings.filter.chip.all")),
            (ID_FILTER_FMT_IMAGES, crate::ui::i18n::tf("settings.filter.chip.images")),
            (ID_FILTER_FMT_VIDEO, crate::ui::i18n::tf("settings.filter.chip.video")),
            (ID_FILTER_FMT_AUDIO, crate::ui::i18n::tf("settings.filter.chip.audio")),
            (ID_FILTER_FMT_DOCS, crate::ui::i18n::tf("settings.filter.chip.docs")),
            (ID_FILTER_FMT_ARCHIVE, crate::ui::i18n::tf("settings.filter.chip.archive")),
        ];
        let total = presets.len() as u8;
        for (idx, (id, label)) in presets.iter().enumerate() {
            let _ = create_page_control(
                context,
                page,
                FieldKind::QuickChip(idx as u8, total),
                FontKind::Body,
                "BUTTON",
                label,
                BS_OWNERDRAW as u32 | WS_TABSTOP.0,
                btn_y,
                K_CONTROL_HEIGHT_DIP,
                0,
                *id,
            );
        }
        context.row_cards.push((page, card_top, K_ROW_CARD_HEIGHT_DIP));
        y += K_ROW_HEIGHT_DIP;
    }

    context.filter_exclude = add_path_field_with_browse_row(
        context,
        page,
        &mut y,
        t("settings.filter.exclude_files"),
        WS_BORDER.0 | WS_TABSTOP.0 | ES_AUTOHSCROLL as u32,
        ID_FILTER_EXCLUDE,
        ID_FILTER_EXCLUDE_BROWSE,
    );

    context.filter_exclude_folders = add_path_field_with_browse_row(
        context,
        page,
        &mut y,
        t("settings.filter.exclude_folders"),
        WS_BORDER.0 | WS_TABSTOP.0 | ES_AUTOHSCROLL as u32,
        ID_FILTER_EXCLUDE_FOLDERS,
        ID_FILTER_EXCLUDE_FOLDERS_BROWSE,
    );

    context.filter_min_size = add_field_row(
        context,
        page,
        &mut y,
        t("settings.filter.min_size"),
        "COMBOBOX",
        "0",
        num_combo_style,
        140,
        ID_FILTER_MIN_SIZE,
        200,
    );
    populate_presets(context.filter_min_size, &["0", "1", "10", "100", "1024", "10240"]);
    attach_numeric_subclass(context.filter_min_size, 0, 100_000_000);

    context.filter_max_size = add_field_row(
        context,
        page,
        &mut y,
        t("settings.filter.max_size"),
        "COMBOBOX",
        "0",
        num_combo_style,
        140,
        ID_FILTER_MAX_SIZE,
        200,
    );
    populate_presets(context.filter_max_size, &["0", "10", "100", "500", "1024", "4096", "10240"]);
    attach_numeric_subclass(context.filter_max_size, 0, 100_000_000);

    // Fluent Dark/Light Calendar Date Picker buttons (replaces bright-white SysDateTimePick32)
    let date_btn_style = WS_TABSTOP.0 | (BS_OWNERDRAW as u32);
    let date_unset = crate::ui::i18n::tf("settings.filter.date_unset");
    context.filter_from_date = add_field_row(
        context,
        page,
        &mut y,
        t("settings.filter.from_date"),
        "BUTTON",
        date_unset,
        date_btn_style,
        210,
        ID_FILTER_FROM_DATE,
        K_CONTROL_HEIGHT_DIP,
    );
    context.filter_to_date = add_field_row(
        context,
        page,
        &mut y,
        t("settings.filter.to_date"),
        "BUTTON",
        date_unset,
        date_btn_style,
        210,
        ID_FILTER_TO_DATE,
        K_CONTROL_HEIGHT_DIP,
    );

    // Quick Date Range Preset chips
    {
        let card_top = y;
        let btn_y = card_top + 10;
        let date_presets: &[(i32, &str)] = &[
            (ID_FILTER_DATE_TODAY, crate::ui::i18n::tf("picker.today")),
            (ID_FILTER_DATE_7D, crate::ui::i18n::tf("settings.filter.chip.last_7d")),
            (ID_FILTER_DATE_30D, crate::ui::i18n::tf("settings.filter.chip.last_30d")),
            (ID_FILTER_DATE_YEAR, crate::ui::i18n::tf("settings.filter.chip.this_year")),
            (ID_FILTER_DATE_CLEAR, crate::ui::i18n::tf("picker.clear_date")),
        ];
        let total = date_presets.len() as u8;
        for (idx, (id, label)) in date_presets.iter().enumerate() {
            let _ = create_page_control(
                context,
                page,
                FieldKind::QuickChip(idx as u8, total),
                FontKind::Body,
                "BUTTON",
                label,
                BS_OWNERDRAW as u32 | WS_TABSTOP.0,
                btn_y,
                K_CONTROL_HEIGHT_DIP,
                0,
                *id,
            );
        }
        context.row_cards.push((page, card_top, K_ROW_CARD_HEIGHT_DIP));
        y += K_ROW_HEIGHT_DIP;
    }

    context.skip_empty_dirs = add_check_row(
        context,
        page,
        &mut y,
        t("settings.filter.skip_empty_dirs"),
        ID_SKIP_EMPTY_DIRS,
    );

    context.delete_dirs_with_filter = add_check_row(
        context,
        page,
        &mut y,
        t("settings.del.dirs_with_filter"),
        ID_DELETE_DIRS_WITH_FILTER,
    );

    context.page_content_bottom[PAGE_FILTERS as usize] = y + K_PAGE_PADDING_DIP;
    }

    // ---- Page 3: Filesystem & NTFS ----
    if target_page == PAGE_FILESYSTEM {
    let page = PAGE_FILESYSTEM;
    let mut y = K_PAGE_PADDING_DIP + K_PAGE_TITLE_BLOCK_DIP;

    context.timestamps = add_check_row(
        context,
        page,
        &mut y,
        t("settings.transfer.timestamps"),
        ID_TIMESTAMPS,
    );

    context.attributes = add_check_row(
        context,
        page,
        &mut y,
        t("settings.transfer.attributes"),
        ID_ATTRIBUTES,
    );

    context.force_readonly = add_check_row(
        context,
        page,
        &mut y,
        t("settings.fs.force_readonly"),
        ID_FORCE_READONLY,
    );

    context.preserve_ads = add_check_row(
        context,
        page,
        &mut y,
        t("settings.fs.preserve_ads"),
        ID_PRESERVE_ADS,
    );

    context.acl = add_check_row(
        context,
        page,
        &mut y,
        t("settings.advanced.acl"),
        ID_ACL,
    );

    context.owner_check = add_check_row(
        context,
        page,
        &mut y,
        t("settings.advanced.owner"),
        ID_OWNER,
    );

    context.preallocate_space = add_check_row(
        context,
        page,
        &mut y,
        t("settings.perf.preallocate"),
        ID_PREALLOCATE_SPACE,
    );

    context.symlink_policy = add_field_row(
        context,
        page,
        &mut y,
        t("settings.fs.symlinks"),
        "COMBOBOX",
        "",
        combo_style,
        180,
        ID_SYMLINK_POLICY,
        200,
    );

    context.reproduce_hardlink = add_check_row(
        context,
        page,
        &mut y,
        t("settings.copy.reproduce_hardlink"),
        ID_REPRODUCE_HARDLINK,
    );

    context.shared_open_dest = add_check_row(
        context,
        page,
        &mut y,
        t("settings.copy.shared_open"),
        ID_SHARED_OPEN_DEST,
    );

    context.wipe_and_delete = add_check_row(
        context,
        page,
        &mut y,
        t("settings.fs.wipe_and_delete"),
        ID_WIPE_AND_DELETE,
    );

    context.nsa_wipe = add_check_row(
        context,
        page,
        &mut y,
        t("settings.del.nsa_wipe"),
        ID_NSA_WIPE,
    );

    context.page_content_bottom[PAGE_FILESYSTEM as usize] = y + K_PAGE_PADDING_DIP;
    }

    // ---- Page 4: Behavior & Automation ----
    if target_page == PAGE_BEHAVIOR {
    let page = PAGE_BEHAVIOR;
    let mut y = K_PAGE_PADDING_DIP + K_PAGE_TITLE_BLOCK_DIP;

    add_section(context, page, t("settings.behavior.startup_heading"), &mut y);
    context.start_with_windows = add_check_row(
        context,
        page,
        &mut y,
        t("settings.behavior.start_with_windows"),
        ID_START_WITH_WINDOWS,
    );
    context.start_minimized_to_tray = add_check_row(
        context,
        page,
        &mut y,
        t("settings.behavior.start_minimized_to_tray"),
        ID_START_MINIMIZED_TO_TRAY,
    );
    context.single_click_tray_toggle = add_check_row(
        context,
        page,
        &mut y,
        t("settings.behavior.single_click_tray"),
        ID_SINGLE_CLICK_TRAY,
    );
    context.confirm_exit_during_transfer = add_check_row(
        context,
        page,
        &mut y,
        t("settings.behavior.confirm_exit_transfer"),
        ID_CONFIRM_EXIT_TRANSFER,
    );
    context.open_dest_on_complete = add_check_row(
        context,
        page,
        &mut y,
        t("settings.behavior.open_dest_on_complete"),
        ID_OPEN_DEST_ON_COMPLETE,
    );
    context.auto_clear_completed = add_check_row(
        context,
        page,
        &mut y,
        t("settings.behavior.auto_clear_completed"),
        ID_AUTO_CLEAR_COMPLETED,
    );
    context.remember_last_tab = add_check_row(
        context,
        page,
        &mut y,
        t("settings.behavior.remember_last_tab"),
        ID_REMEMBER_LAST_TAB,
    );
    context.clipboard_quick_paste_prompt = add_check_row(
        context,
        page,
        &mut y,
        t("settings.behavior.clipboard_quick_paste"),
        ID_CLIPBOARD_QUICK_PASTE,
    );

    context.minimize = add_check_row(context, page, &mut y, t("settings.behavior.minimize"), ID_MINIMIZE);
    context.close_to_tray = add_check_row(context, page, &mut y, t("settings.behavior.close_to_tray"), ID_CLOSE_TO_TRAY);
    context.notifications = add_check_row(
        context,
        page,
        &mut y,
        t("settings.behavior.notifications"),
        ID_NOTIFICATIONS,
    );

    context.completion_sound = add_check_row(
        context,
        page,
        &mut y,
        t("settings.behavior.completion_sound"),
        ID_COMPLETION_SOUND,
    );

    context.on_completion = add_field_row(
        context,
        page,
        &mut y,
        t("settings.auto.on_complete"),
        "COMBOBOX",
        "",
        combo_style,
        180,
        ID_ON_COMPLETION,
        200,
    );

    context.confirm_move = add_check_row(
        context,
        page,
        &mut y,
        t("settings.auto.confirm_move"),
        ID_CONFIRM_MOVE,
    );

    context.confirm_sync_delete = add_check_row(
        context,
        page,
        &mut y,
        t("settings.auto.confirm_delete"),
        ID_CONFIRM_SYNC_DELETE,
    );

    context.serial_move = add_check_row(
        context,
        page,
        &mut y,
        t("settings.behavior.serial_move"),
        ID_SERIAL_MOVE,
    );

    context.move_size_date = add_check_row(
        context,
        page,
        &mut y,
        t("settings.move.size_date"),
        ID_MOVE_SIZE_DATE,
    );

    context.move_verify = add_check_row(
        context,
        page,
        &mut y,
        t("settings.move.move_verify"),
        ID_MOVE_VERIFY,
    );

    context.sync_delete_first = add_check_row(
        context,
        page,
        &mut y,
        t("settings.behavior.sync_delete_first"),
        ID_SYNC_DELETE_FIRST,
    );

    context.modified_name_same_dir = add_check_row(
        context,
        page,
        &mut y,
        t("settings.copy.modified_name"),
        ID_MODIFIED_NAME_SAME_DIR,
    );

    context.prevent_sleep = add_check_row(
        context,
        page,
        &mut y,
        t("settings.behavior.prevent_sleep"),
        ID_PREVENT_SLEEP,
    );

    context.post_command = add_full_field_row(
        context,
        page,
        &mut y,
        t("settings.auto.post_command"),
        WS_BORDER.0 | WS_TABSTOP.0 | ES_AUTOHSCROLL as u32,
        ID_POST_COMMAND,
    );

    context.webhook_url = add_full_field_row(
        context,
        page,
        &mut y,
        t("settings.auto.webhook_url"),
        WS_BORDER.0 | WS_TABSTOP.0 | ES_AUTOHSCROLL as u32,
        ID_WEBHOOK_URL,
    );
    context.webhook_test_btn = create_page_control(
        context,
        page,
        FieldKind::ButtonA,
        FontKind::Body,
        "BUTTON",
        t("settings.auto.webhook_test"),
        BS_OWNERDRAW as u32 | WS_TABSTOP.0,
        y,
        K_CONTROL_HEIGHT_DIP,
        220,
        ID_WEBHOOK_TEST,
    );
    crate::ui::accessibility::label_control(
        context.webhook_test_btn,
        t("settings.auto.webhook_test"),
        "",
    );
    y += K_ROW_HEIGHT_DIP;

    context.page_content_bottom[PAGE_BEHAVIOR as usize] = y + K_PAGE_PADDING_DIP;
    }

    // ---- Page 5: Integration ----
    if target_page == PAGE_INTEGRATION {
    let page = PAGE_INTEGRATION;
    let mut y = K_PAGE_PADDING_DIP + K_PAGE_TITLE_BLOCK_DIP;

    // Top: Enable checkbox + Elevate button + Caption
    let is_elevated = crate::platform::security::is_process_elevated();
    context.shell_enable = add_check_row(
        context,
        page,
        &mut y,
        t("settings.shell.enable"),
        ID_SHELL_ENABLE,
    );
    context.shell_elevate_button = create_page_control(
        context,
        page,
        FieldKind::ButtonA,
        FontKind::Body,
        "BUTTON",
        if is_elevated {
            t("settings.shell.elevated_btn")
        } else {
            t("settings.shell.elevate")
        },
        BS_OWNERDRAW as u32 | WS_TABSTOP.0,
        y + 4,
        K_CONTROL_HEIGHT_DIP,
        140,
        ID_SHELL_ELEVATE,
    );
    if is_elevated && !context.shell_elevate_button.is_invalid() {
        unsafe {
            let _ = EnableWindow(context.shell_elevate_button, false);
        }
    }
    y += K_ROW_HEIGHT_DIP;

    let _caption_ctrl = create_page_control(
        context,
        page,
        FieldKind::Caption,
        FontKind::Caption,
        "STATIC",
        if is_elevated {
            t("settings.shell.elevated_status")
        } else {
            t("settings.shell.for_current_user")
        },
        SS_LEFT.0,
        y,
        18,
        0,
        0,
    );
    y += 18 + K_SECTION_GAP_DIP;

    // FastCopy Right click Menu Group
    add_section(context, page, t("settings.shell.right_click_menu"), &mut y);
    context.shell_rc_copy = add_check_row(
        context,
        page,
        &mut y,
        t("settings.shell.rc_copy"),
        ID_SHELL_RC_COPY,
    );
    context.shell_rc_delete = add_check_row(
        context,
        page,
        &mut y,
        t("settings.shell.rc_delete"),
        ID_SHELL_RC_DELETE,
    );
    context.shell_rc_paste = add_check_row(
        context,
        page,
        &mut y,
        t("settings.shell.rc_paste"),
        ID_SHELL_RC_PASTE,
    );
    context.shell_sub_menu = add_check_row(
        context,
        page,
        &mut y,
        t("settings.shell.sub_menu"),
        ID_SHELL_SUB_MENU,
    );

    // FastCopy Drag/Drop Menu Group
    add_section(context, page, t("settings.shell.drag_drop_menu"), &mut y);
    context.shell_dd_copy = add_check_row(
        context,
        page,
        &mut y,
        t("settings.shell.dd_copy"),
        ID_SHELL_DD_COPY,
    );
    context.shell_dd_move = add_check_row(
        context,
        page,
        &mut y,
        t("settings.shell.dd_move"),
        ID_SHELL_DD_MOVE,
    );
    context.shell_dd_sub_menu = add_check_row(
        context,
        page,
        &mut y,
        t("settings.shell.dd_sub_menu"),
        ID_SHELL_DD_SUB_MENU,
    );
    context.shell_hook_default_dd = add_check_row_with_desc(
        context,
        page,
        &mut y,
        t("settings.shell.hook_default_dd"),
        if crate::platform::shell::right_drag_installed() { t("settings.shell.dll_installed") } else { t("settings.shell.dll_unavailable") },
        ID_SHELL_HOOK_DEFAULT_DD,
    );
    context.shell_dd_confirm_every_time = add_check_row(
        context,
        page,
        &mut y,
        t("settings.shell.dd_confirm_every_time"),
        ID_SHELL_DD_CONFIRM_EVERY_TIME,
    );

    // FastCopy Options Group
    add_section(context, page, t("settings.shell.options_group"), &mut y);
    context.shell_copy_mode = add_field_row(
        context,
        page,
        &mut y,
        t("settings.shell.copy_mode"),
        "COMBOBOX",
        "",
        combo_style,
        240,
        ID_SHELL_COPY_MODE,
        200,
    );
    context.shell_auto_close = add_check_row(
        context,
        page,
        &mut y,
        t("settings.shell.auto_close"),
        ID_SHELL_AUTO_CLOSE,
    );
    context.shell_no_confirm_del = add_check_row(
        context,
        page,
        &mut y,
        t("settings.shell.no_confirm_del"),
        ID_SHELL_NO_CONFIRM_DEL,
    );
    context.shell_no_confirm_ops = add_check_row(
        context,
        page,
        &mut y,
        t("settings.shell.no_confirm_ops"),
        ID_SHELL_NO_CONFIRM_OPS,
    );
    context.shell_no_top_win11 = add_check_row(
        context,
        page,
        &mut y,
        t("settings.shell.no_top_win11"),
        ID_SHELL_NO_TOP_WIN11,
    );
    context.shell_move_no_overwrite = add_check_row(
        context,
        page,
        &mut y,
        t("settings.shell.move_no_overwrite"),
        ID_SHELL_MOVE_NO_OVERWRITE,
    );
    context.shell_run_in_tasktray = add_check_row(
        context,
        page,
        &mut y,
        t("settings.shell.run_in_tasktray"),
        ID_SHELL_RUN_IN_TASKTRAY,
    );

    // Manual Install / Uninstall buttons and status
    context.install_button = create_page_control(
        context,
        page,
        FieldKind::ButtonA,
        FontKind::Body,
        "BUTTON",
        t("settings.integration.install"),
        BS_OWNERDRAW as u32 | WS_TABSTOP.0,
        y + 4,
        K_CONTROL_HEIGHT_DIP,
        180,
        ID_INSTALL_SHELL,
    );
    context.remove_button = create_page_control(
        context,
        page,
        FieldKind::ButtonB,
        FontKind::Body,
        "BUTTON",
        t("settings.integration.uninstall"),
        BS_OWNERDRAW as u32 | WS_TABSTOP.0,
        y + 4,
        K_CONTROL_HEIGHT_DIP,
        180,
        ID_REMOVE_SHELL,
    );
    y += K_CONTROL_HEIGHT_DIP + 8;
    context.shell_status = create_page_control(
        context,
        page,
        FieldKind::Caption,
        FontKind::Caption,
        "STATIC",
        "",
        SS_LEFT.0,
        y,
        18,
        0,
        0,
    );
    y += 18 + K_SECTION_GAP_DIP;

    context.page_content_bottom[PAGE_INTEGRATION as usize] = y + K_PAGE_PADDING_DIP;
    }

    // ---- Page 6: Advanced & Updates ----
    if target_page == PAGE_ADVANCED {
    let page = PAGE_ADVANCED;
    let mut y = K_PAGE_PADDING_DIP + K_PAGE_TITLE_BLOCK_DIP;

    context.max_procs = add_field_row(
        context,
        page,
        &mut y,
        t("settings.parallel.max_procs"),
        "COMBOBOX",
        "5",
        num_combo_style,
        160,
        ID_MAX_PROCS,
        200,
    );
    populate_presets(context.max_procs, &["1", "2", "3", "5", "8", "16"]);
    attach_numeric_subclass(context.max_procs, 1, 32);

    context.no_wait_procs = add_check_row(
        context,
        page,
        &mut y,
        t("settings.parallel.no_wait_procs"),
        ID_NO_WAIT_PROCS,
    );

    context.log_path = add_path_field_with_browse_row(
        context,
        page,
        &mut y,
        t("settings.advanced.log_path"),
        WS_BORDER.0 | WS_TABSTOP.0 | ES_AUTOHSCROLL as u32,
        ID_LOG_PATH,
        ID_BROWSE_LOG_PATH,
    );

    context.open_log_dir = create_page_control(
        context,
        page,
        FieldKind::ButtonA,
        FontKind::Body,
        "BUTTON",
        t("settings.log.open_dir"),
        BS_OWNERDRAW as u32 | WS_TABSTOP.0,
        y + 4,
        K_CONTROL_HEIGHT_DIP,
        180,
        ID_OPEN_LOG_DIR,
    );
    y += K_ROW_HEIGHT_DIP;

    context.log_verbosity = add_field_row(
        context,
        page,
        &mut y,
        t("settings.advanced.verbosity"),
        "COMBOBOX",
        "",
        combo_style,
        160,
        ID_LOG_VERBOSITY,
        200,
    );

    context.file_log = add_check_row(
        context,
        page,
        &mut y,
        t("settings.log.file_log"),
        ID_FILE_LOG,
    );

    context.error_log = add_check_row(
        context,
        page,
        &mut y,
        t("settings.log.error_log"),
        ID_ERROR_LOG,
    );

    context.log_acl_errors = add_check_row(
        context,
        page,
        &mut y,
        t("settings.log.acl_errors"),
        ID_LOG_ACL_ERRORS,
    );

    context.log_ads_errors = add_check_row(
        context,
        page,
        &mut y,
        t("settings.log.ads_errors"),
        ID_LOG_ADS_ERRORS,
    );

    context.history_count = add_field_row(
        context,
        page,
        &mut y,
        t("settings.log.history_count"),
        "COMBOBOX",
        "10",
        num_combo_style,
        160,
        ID_HISTORY_COUNT,
        200,
    );
    populate_presets(context.history_count, &["0", "5", "10", "20", "30", "50"]);
    attach_numeric_subclass(context.history_count, 0, 100);

    context.always_on_top = add_check_row(
        context,
        page,
        &mut y,
        t("settings.adv.always_on_top"),
        ID_ALWAYS_ON_TOP,
    );

    context.non_stop = add_check_row(
        context,
        page,
        &mut y,
        t("settings.adv.non_stop"),
        ID_NON_STOP,
    );

    context.estimate_mode = add_check_row(
        context,
        page,
        &mut y,
        t("settings.adv.estimate"),
        ID_ESTIMATE_MODE,
    );

    context.defender_bypass = add_check_row(
        context,
        page,
        &mut y,
        t("settings.adv.defender"),
        ID_DEFENDER_BYPASS,
    );

    context.large_fetch = add_check_row(
        context,
        page,
        &mut y,
        t("settings.adv.large_fetch"),
        ID_LARGE_FETCH,
    );

    context.check_updates = add_check_row(
        context,
        page,
        &mut y,
        t("settings.updates.auto"),
        ID_CHECK_UPDATES,
    );

    context.feed_url = add_full_field_row(
        context,
        page,
        &mut y,
        "Update feed URL",
        WS_BORDER.0 | WS_TABSTOP.0 | ES_AUTOHSCROLL as u32,
        ID_FEED_URL,
    );

    // ---- Drive topology & detected disks (placed at bottom of Advanced page) ----
    y += K_SECTION_GAP_DIP;

    context.hdd_mode = add_field_row_with_desc(
        context,
        page,
        &mut y,
        t("settings.adv.hdd_mode"),
        t("settings.desc.hdd_mode"),
        "COMBOBOX",
        "",
        combo_style,
        240,
        ID_HDD_MODE,
        200,
    );

    context.parallel_drives = add_full_field_row(
        context,
        page,
        &mut y,
        t("settings.drive.parallel_drives"),
        WS_BORDER.0 | WS_TABSTOP.0 | ES_AUTOHSCROLL as u32,
        ID_PARALLEL_DRIVES,
    );

    context.drive_groups = add_full_field_row(
        context,
        page,
        &mut y,
        t("settings.drive.drive_groups"),
        WS_BORDER.0 | WS_TABSTOP.0 | ES_AUTOHSCROLL as u32,
        ID_DRIVE_GROUPS,
    );

    context.unc_policy = add_field_row_with_desc(
        context,
        page,
        &mut y,
        t("settings.drive.unc_policy"),
        t("settings.desc.unc_policy"),
        "COMBOBOX",
        "",
        combo_style,
        240,
        ID_UNC_POLICY,
        200,
    );

    // Live drive-letter picker: full-width list + 3 evenly spaced buttons inside a cohesive card.
    // Drive enumeration is deferred until the user opens PAGE_ADVANCED (see switch_page) so
    // initial settings load does not block on synchronous physical disk IOCTLs.
    context.drive_list = add_drive_picker(context, page, &mut y);

    context.page_content_bottom[PAGE_ADVANCED as usize] = y + K_PAGE_PADDING_DIP;
    }

    // ---- Page 7: Appearance & Font Typography (PAGE_FONT_TYPOGRAPHY) ----
    if target_page == PAGE_FONT_TYPOGRAPHY {
    let page = PAGE_FONT_TYPOGRAPHY;
    let mut y = K_PAGE_PADDING_DIP + K_PAGE_TITLE_BLOCK_DIP;

    context.theme_mode_combo = add_field_row(
        context,
        page,
        &mut y,
        t("settings.font.theme"),
        "COMBOBOX",
        "",
        combo_style,
        240,
        ID_THEME_MODE,
        200,
    );

    context.font_family_combo = add_field_row(
        context,
        page,
        &mut y,
        t("settings.font.family"),
        "COMBOBOX",
        "",
        combo_style,
        240,
        ID_FONT_FAMILY,
        280,
    );

    context.font_size_combo = add_field_row(
        context,
        page,
        &mut y,
        t("settings.font.size_pt"),
        "COMBOBOX",
        "",
        combo_style,
        160,
        ID_FONT_SIZE_PT,
        220,
    );

    add_section(context, page, t("settings.font.preview_label"), &mut y);
    {
        let preview_card_h = 88;
        context.row_cards.push((page, y, preview_card_h));
        context.font_preview_card = create_page_control(
            context,
            page,
            FieldKind::FontPreviewCard,
            FontKind::Body,
            "STATIC",
            t("font.sample_text"),
            SS_LEFT.0 | SS_NOPREFIX_STYLE,
            y + 12,
            preview_card_h - 24,
            0,
            ID_FONT_PREVIEW_CARD,
        );
        crate::ui::accessibility::label_control(
            context.font_preview_card,
            t("settings.font.preview_label"),
            t("font.sample_text"),
        );
        y += preview_card_h + 12;
    }

    context.font_reset_btn = create_page_control(
        context,
        page,
        FieldKind::ButtonA,
        FontKind::Body,
        "BUTTON",
        t("settings.font.reset_btn"),
        BS_OWNERDRAW as u32 | WS_TABSTOP.0,
        y,
        K_CONTROL_HEIGHT_DIP,
        220,
        ID_FONT_RESET_BTN,
    );
    crate::ui::accessibility::label_control(
        context.font_reset_btn,
        t("settings.font.reset_btn"),
        "",
    );
    y += K_ROW_HEIGHT_DIP;

    context.page_content_bottom[PAGE_FONT_TYPOGRAPHY as usize] = y + K_PAGE_PADDING_DIP;
    }

    if target_page == PAGE_REMOTE_SITES {
        let page = PAGE_REMOTE_SITES;
        let mut y = K_PAGE_PADDING_DIP + K_PAGE_TITLE_BLOCK_DIP;
    context.ftp_resume_uploads = add_check_row(
        context,
        page,
        &mut y,
        t("settings.copy.ftp_resume"),
        ID_FTP_RESUME_UPLOADS,
    );
        context.page_content_bottom[PAGE_REMOTE_SITES as usize] = y + K_PAGE_PADDING_DIP;
    }

    // ---- Page 8: Native Win32 P2P LAN & RUDP 20 Detailed Settings (PAGE_LAN_P2P) ----
    if target_page == PAGE_LAN_P2P {
    let page = PAGE_LAN_P2P;
    let mut y = K_PAGE_PADDING_DIP + K_PAGE_TITLE_BLOCK_DIP;

    add_section(context, page, t("settings.lan.sec_protocol"), &mut y);
    context.lan_transport_mode = add_field_row(
        context,
        page,
        &mut y,
        t("settings.lan.transport_mode"),
        "COMBOBOX",
        "",
        combo_style,
        240,
        ID_LAN_TRANSPORT_MODE,
        200,
    );
    context.lan_udp_fallback_tcp = add_check_row(
        context,
        page,
        &mut y,
        t("settings.lan.udp_fallback_tcp"),
        ID_LAN_UDP_FALLBACK_TCP,
    );
    context.lan_tcp_port = add_field_row(
        context,
        page,
        &mut y,
        t("settings.lan.tcp_port"),
        "COMBOBOX",
        "53318",
        num_combo_style,
        160,
        ID_LAN_TCP_PORT,
        200,
    );
    populate_presets(context.lan_tcp_port, &["53318", "53319", "53320", "53330", "53350"]);
    attach_numeric_subclass(context.lan_tcp_port, 1024, 65000);

    context.lan_share_code_port = add_field_row_with_desc(
        context,
        page,
        &mut y,
        t("settings.lan.share_code_port"),
        t("settings.lan.share_code_port_hint"),
        "COMBOBOX",
        "53319",
        num_combo_style,
        160,
        ID_LAN_SHARE_CODE_PORT,
        200,
    );
    populate_presets(
        context.lan_share_code_port,
        &["53319", "53318", "53320", "53330", "53350"],
    );
    attach_numeric_subclass(context.lan_share_code_port, 1024, 65000);

    context.lan_parallel_streams = add_field_row(
        context,
        page,
        &mut y,
        t("settings.lan.parallel_streams"),
        "COMBOBOX",
        "4",
        num_combo_style,
        160,
        ID_LAN_PARALLEL_STREAMS,
        200,
    );
    populate_presets(
        context.lan_parallel_streams,
        &["1", "2", "4", "8", "16", "32", "64", "128"],
    );
    attach_numeric_subclass(context.lan_parallel_streams, 1, 128);

    add_section(context, page, t("settings.lan.sec_rudp_tuning"), &mut y);
    context.lan_udp_mtu_payload = add_field_row(
        context,
        page,
        &mut y,
        t("settings.lan.udp_mtu_payload"),
        "COMBOBOX",
        "1400",
        num_combo_style,
        160,
        ID_LAN_UDP_MTU_PAYLOAD,
        200,
    );
    populate_presets(context.lan_udp_mtu_payload, &["1200", "1400", "4096", "8192"]);
    attach_numeric_subclass(context.lan_udp_mtu_payload, 512, 8192);

    context.lan_udp_window_size = add_field_row(
        context,
        page,
        &mut y,
        t("settings.lan.udp_window_size"),
        "COMBOBOX",
        "64",
        num_combo_style,
        160,
        ID_LAN_UDP_WINDOW_SIZE,
        200,
    );
    populate_presets(context.lan_udp_window_size, &["16", "32", "64", "128"]);
    attach_numeric_subclass(context.lan_udp_window_size, 8, 128);

    context.lan_udp_socket_buf_mb = add_field_row(
        context,
        page,
        &mut y,
        t("settings.lan.udp_socket_buf_mb"),
        "COMBOBOX",
        "8",
        num_combo_style,
        160,
        ID_LAN_UDP_SOCKET_BUF_MB,
        200,
    );
    populate_presets(context.lan_udp_socket_buf_mb, &["2", "4", "8", "16", "32"]);
    attach_numeric_subclass(context.lan_udp_socket_buf_mb, 1, 64);

    context.lan_udp_sack_timeout_ms = add_field_row(
        context,
        page,
        &mut y,
        t("settings.lan.udp_sack_timeout_ms"),
        "COMBOBOX",
        "25",
        num_combo_style,
        160,
        ID_LAN_UDP_SACK_TIMEOUT_MS,
        200,
    );
    populate_presets(context.lan_udp_sack_timeout_ms, &["10", "15", "25", "50", "100"]);
    attach_numeric_subclass(context.lan_udp_sack_timeout_ms, 5, 500);

    context.lan_udp_max_retries = add_field_row(
        context,
        page,
        &mut y,
        t("settings.lan.udp_max_retries"),
        "COMBOBOX",
        "10",
        num_combo_style,
        160,
        ID_LAN_UDP_MAX_RETRIES,
        200,
    );
    populate_presets(context.lan_udp_max_retries, &["5", "10", "20", "50"]);
    attach_numeric_subclass(context.lan_udp_max_retries, 1, 100);

    context.lan_udp_rate_limit_mbps = add_field_row(
        context,
        page,
        &mut y,
        t("settings.lan.udp_rate_limit_mbps"),
        "COMBOBOX",
        "0 (Unlimited)",
        num_combo_style,
        160,
        ID_LAN_UDP_RATE_LIMIT_MBPS,
        200,
    );
    populate_presets(
        context.lan_udp_rate_limit_mbps,
        &["0 (Unlimited)", "100", "250", "500", "1000", "2500"],
    );
    attach_numeric_subclass(context.lan_udp_rate_limit_mbps, 0, 100000);

    add_section(context, page, t("settings.lan.sec_discovery_security"), &mut y);
    context.lan_multicast_enable = add_check_row(
        context,
        page,
        &mut y,
        t("settings.lan.multicast_enable"),
        ID_LAN_MULTICAST_ENABLE,
    );
    context.lan_beacon_interval_sec = add_field_row(
        context,
        page,
        &mut y,
        t("settings.lan.beacon_interval_sec"),
        "COMBOBOX",
        "2",
        num_combo_style,
        160,
        ID_LAN_BEACON_INTERVAL_SEC,
        200,
    );
    populate_presets(context.lan_beacon_interval_sec, &["1", "2", "3", "5", "10"]);
    attach_numeric_subclass(context.lan_beacon_interval_sec, 1, 60);

    context.lan_filter_virtual_nic = add_check_row(
        context,
        page,
        &mut y,
        t("settings.lan.filter_virtual_nic"),
        ID_LAN_FILTER_VIRTUAL_NIC,
    );
    context.lan_require_pin = add_check_row(
        context,
        page,
        &mut y,
        t("settings.lan.require_pin"),
        ID_LAN_REQUIRE_PIN,
    );
    context.lan_receive_confirm = add_field_row(
        context,
        page,
        &mut y,
        t("settings.lan.receive_confirm"),
        "COMBOBOX",
        "",
        combo_style,
        240,
        ID_LAN_RECEIVE_CONFIRM,
        0,
    );
    context.lan_auto_accept_trusted = add_check_row(
        context,
        page,
        &mut y,
        t("settings.lan.auto_accept_trusted"),
        ID_LAN_AUTO_ACCEPT_TRUSTED,
    );
    context.lan_sha256_verify = add_check_row(
        context,
        page,
        &mut y,
        t("settings.lan.sha256_verify"),
        ID_LAN_SHA256_VERIFY,
    );
    context.lan_resume_scpart = add_check_row(
        context,
        page,
        &mut y,
        t("settings.lan.resume_scpart"),
        ID_LAN_RESUME_SCPART,
    );
    context.lan_preallocate_file = add_check_row(
        context,
        page,
        &mut y,
        t("settings.lan.preallocate_file"),
        ID_LAN_PREALLOCATE_FILE,
    );
    context.lan_prevent_sleep = add_check_row(
        context,
        page,
        &mut y,
        t("settings.lan.prevent_sleep"),
        ID_LAN_PREVENT_SLEEP,
    );
    context.lan_auto_firewall = add_check_row(
        context,
        page,
        &mut y,
        t("settings.lan.auto_firewall"),
        ID_LAN_AUTO_FIREWALL,
    );

    context.lan_relay_mode = add_field_row(
        context,
        page,
        &mut y,
        crate::ui::i18n::tf("settings.lan.relay_mode"),
        "COMBOBOX",
        "",
        WS_TABSTOP.0 | CBS_DROPDOWNLIST as u32 | WS_VSCROLL.0,
        240,
        ID_LAN_RELAY_MODE,
        140,
    );
    populate_presets(
        context.lan_relay_mode,
        &[
            crate::ui::i18n::tf("settings.lan.relay_bore"),
            crate::ui::i18n::tf("settings.lan.relay_cloudflare"),
        ],
    );
    context.lan_relay_server = add_full_field_row(
        context,
        page,
        &mut y,
        crate::ui::i18n::tf("settings.lan.relay_server"),
        WS_BORDER.0 | WS_TABSTOP.0 | ES_AUTOHSCROLL as u32,
        ID_LAN_RELAY_SERVER,
    );
    let cf_label = if crate::net_transfer::tunnel::find_cloudflared_binary().is_some() {
        crate::ui::i18n::tf("settings.lan.cf_installed")
    } else {
        crate::ui::i18n::tf("settings.lan.cf_download")
    };
    context.lan_cf_download_btn = create_page_control(
        context,
        page,
        FieldKind::ButtonA,
        FontKind::Body,
        "BUTTON",
        cf_label,
        BS_OWNERDRAW as u32 | WS_TABSTOP.0,
        y,
        K_CONTROL_HEIGHT_DIP,
        280,
        ID_LAN_CF_DOWNLOAD,
    );
    crate::ui::accessibility::label_control(context.lan_cf_download_btn, cf_label, "");
    y += K_ROW_HEIGHT_DIP;

    context.lan_hotspot_password = add_full_field_row(
        context,
        page,
        &mut y,
        t("settings.lan.hotspot_password"),
        WS_BORDER.0 | WS_TABSTOP.0 | ES_AUTOHSCROLL as u32,
        ID_LAN_HOTSPOT_PASSWORD,
    );
    context.lan_mobile_share_auto = add_check_row(
        context,
        page,
        &mut y,
        t("settings.lan.mobile_share_auto"),
        ID_LAN_MOBILE_SHARE_AUTO,
    );
    context.lan_mobile_share_quick_save = add_check_row(
        context,
        page,
        &mut y,
        t("settings.lan.mobile_share_quick_save"),
        ID_LAN_MOBILE_SHARE_QUICK_SAVE,
    );
    context.lan_localsend_port = add_field_row_with_desc(
        context,
        page,
        &mut y,
        t("settings.lan.localsend_port"),
        t("settings.lan.localsend_port_hint"),
        "COMBOBOX",
        "",
        WS_TABSTOP.0 | CBS_DROPDOWN as u32 | WS_VSCROLL.0 | CBS_AUTOHSCROLL as u32,
        160,
        ID_LAN_LOCALSEND_PORT,
        200,
    );
    populate_presets(context.lan_localsend_port, &["53317", "53316", "53327"]);
    attach_numeric_subclass(context.lan_localsend_port, 1024, 65535);
    context.lan_google_folder = add_field_row_with_desc(
        context,
        page,
        &mut y,
        t("settings.lan.google_folder"),
        "",
        "EDIT",
        "",
        WS_TABSTOP.0 | ES_AUTOHSCROLL as u32,
        180,
        ID_LAN_GOOGLE_FOLDER,
        200,
    );
    context.lan_google_sync_name = add_check_row(
        context,
        page,
        &mut y,
        t("settings.lan.google_sync_name"),
        ID_LAN_GOOGLE_SYNC_NAME,
    );

    context.page_content_bottom[PAGE_LAN_P2P as usize] = y + K_PAGE_PADDING_DIP;
    }
}

fn apply_fonts(context: &DialogContext) {
    for record in &context.page_controls {
        if record.kind == FieldKind::FontPreviewCard && !context.font_preview_hfont.is_invalid() {
            unsafe {
                SendMessageW(
                    record.hwnd,
                    WM_SETFONT,
                    WPARAM(context.font_preview_hfont.0 as usize),
                    LPARAM(1),
                );
            }
            continue;
        }
        let font = match record.font {
            FontKind::Section => context.section_font,
            FontKind::Caption => context.caption_font,
            _ => context.body_font,
        };
        if !font.is_invalid() {
            // SAFETY: the control and font are live.
            unsafe {
                SendMessageW(record.hwnd, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
            }
        }
    }
    if !context.restore_button.is_invalid() && !context.body_font.is_invalid() {
        // SAFETY: the button and font are live.
        unsafe {
            SendMessageW(
                context.restore_button,
                WM_SETFONT,
                WPARAM(context.body_font.0 as usize),
                LPARAM(1),
            );
        }
    }
    if !context.error_label.is_invalid() && !context.caption_font.is_invalid() {
        // SAFETY: the static control and font are live.
        unsafe {
            SendMessageW(
                context.error_label,
                WM_SETFONT,
                WPARAM(context.caption_font.0 as usize),
                LPARAM(1),
            );
        }
    }
    if !context.nav.is_invalid() {
        // SAFETY: the listbox is live.
        unsafe {
            SendMessageW(
                context.nav,
                LB_SETITEMHEIGHT,
                WPARAM(0),
                LPARAM(px(context, K_NAV_ITEM_HEIGHT_DIP) as isize),
            );
        }
    }
    if !context.drive_list.is_invalid() {
        unsafe {
            SendMessageW(
                context.drive_list,
                LB_SETITEMHEIGHT,
                WPARAM(0),
                LPARAM(px(context, 48) as isize),
            );
        }
    }
}

/// Horizontal geometry of one settings row: label column on the left, control on the right edge.
///
/// Pure so the narrow-page invariants can be unit-tested without a live dialog: the label always
/// ends before the control starts, and a control never leaves its card.
#[derive(Debug, Clone, Copy, PartialEq)]
struct RowGeometry {
    label_x: i32,
    label_width: i32,
    control_left: i32,
    control_width: i32,
    field_x: i32,
    field_width: i32,
}

fn row_geometry(page_w: i32, scrollbar_dip: i32, label_column_hint: i32) -> RowGeometry {
    let content_left = K_PAGE_PADDING_DIP;
    let row_width = (page_w - K_PAGE_PADDING_DIP * 2 - scrollbar_dip).max(80);
    let card_pad = K_ROW_CARD_PAD_DIP + 6;
    let control_right = content_left + row_width - card_pad;
    let usable = (row_width - card_pad * 2).max(60);
    let control_width = (usable / 2).clamp(96, 240);
    let label_x = content_left + card_pad;
    let label_width = (usable - control_width - K_LABEL_GAP_DIP)
        .max(60)
        .min(label_column_hint.max(60));
    let field_x = label_x + label_width + K_LABEL_GAP_DIP;
    let field_width = (control_right - field_x).max(60);
    RowGeometry {
        label_x,
        label_width,
        control_left: control_right - control_width,
        control_width,
        field_x,
        field_width,
    }
}

fn transfer_preset_wrap_metrics(
    page_w: i32,
    scrollbar_dip: i32,
) -> (bool, i32) {
    let row_width = (page_w - K_PAGE_PADDING_DIP * 2 - scrollbar_dip).max(80);
    let card_pad = K_ROW_CARD_PAD_DIP + 6;
    let usable = (row_width - card_pad * 2).max(60);
    let wrap = usable < 560;
    let extra = if wrap { K_CONTROL_HEIGHT_DIP + 6 } else { 0 };
    (wrap, extra)
}

fn layout_page_controls(
    context: &DialogContext,
    metrics: &Metrics,
    scrollbar_visible: bool,
    scroll_only: bool,
) {
    let scrollbar_dip = if scrollbar_visible {
        scrollbar_width_dip(context)
    } else {
        0
    };
    let (wrap_presets, preset_extra) =
        transfer_preset_wrap_metrics(metrics.page_w, scrollbar_dip);
    let content_left = K_PAGE_PADDING_DIP;
    let row_width = (metrics.page_w - (K_PAGE_PADDING_DIP * 2) - scrollbar_dip).max(80);
    // Control first, label second: on a narrow page (the settings page embedded next to the
    // shell's sidebar at 200% DPI is ~350 DIP wide) the old `field_x = metrics.label_w + gap`
    // disagreed with `label_width`, so a long translated label slid underneath its combo box or
    // switch. The label now gets exactly the space left of the control and ellipsizes instead.
    let row = row_geometry(metrics.page_w, scrollbar_dip, metrics.label_w);
    let card_right = content_left + row_width;
    let card_pad = K_ROW_CARD_PAD_DIP + 6;
    let control_right = card_right - card_pad;
    let usable = (row_width - card_pad * 2).max(60);
    let label_x = row.label_x;
    let label_width = row.label_width;
    let control_width = row.control_width;
    let field_x = row.field_x;
    let field_width = row.field_width;
    let path_label_w = label_width.min(160);
    let check_box_w = usable.min(85).max(48);
    let triple_gap = 8;
    let triple_w = ((usable - triple_gap * 2) / 3).max(48);

    // Pause painting on the page while repositioning children so no intermediate half-moved frame
    // or combobox 200px clip-box can ever flash onto the screen.
    // SAFETY: context.page is live; WM_SETREDRAW(0) is balanced with WM_SETREDRAW(1) below.
    unsafe {
        let _ = SendMessageW(context.page, WM_SETREDRAW, WPARAM(0), LPARAM(0));
    }

    let visible_count = context
        .page_controls
        .iter()
        .filter(|r| r.page == context.page_index)
        .count() as i32;

    // SAFETY: BeginDeferWindowPos returns a handle finalized by EndDeferWindowPos below.
    let mut hdwp = unsafe { BeginDeferWindowPos(visible_count.max(1)).ok() };

    for record in &context.page_controls {
        if record.page != context.page_index {
            if !scroll_only {
                // SAFETY: the control is live.
                unsafe {
                    let _ = ShowWindow(record.hwnd, SW_HIDE);
                }
            }
            continue;
        }
        let (x, width) = match record.kind {
            FieldKind::Section | FieldKind::Caption => (content_left, row_width),
            // The check box itself moves to the row's right edge; its label gets all remaining space.
            FieldKind::Check => (control_right - check_box_w, check_box_w),
            FieldKind::CheckLabel => (
                label_x,
                (control_right - check_box_w - K_LABEL_GAP_DIP - label_x).max(60),
            ),
            FieldKind::RowSubtitle => {
                let right_reserved = if record.width_dip > 0 {
                    record.width_dip.min(control_width)
                } else {
                    check_box_w
                };
                (
                    label_x,
                    (control_right - right_reserved - K_LABEL_GAP_DIP - label_x).max(60),
                )
            }
            FieldKind::Label => (label_x, label_width),
            FieldKind::PathLabel => (label_x, path_label_w),
            FieldKind::Field => {
                let width = if record.width_dip > 0 {
                    record.width_dip.min(control_width)
                } else {
                    control_width
                };
                (control_right - width, width)
            }
            FieldKind::FullField => (field_x, field_width),
            FieldKind::PathWithBrowseEdit => {
                let btn_w = 88;
                let edit_x = label_x + path_label_w + K_LABEL_GAP_DIP;
                let edit_w = (control_right - btn_w - 8 - edit_x).max(80);
                (edit_x, edit_w)
            }
            FieldKind::PathWithBrowseBtn => {
                let btn_w = 88;
                (control_right - btn_w, btn_w)
            }
            FieldKind::ButtonA => {
                let button = 180.min((row_width - K_LABEL_GAP_DIP) / 2).max(80);
                (content_left, button)
            }
            FieldKind::ButtonB => {
                let button = 180.min((row_width - K_LABEL_GAP_DIP) / 2).max(80);
                (content_left + button + K_LABEL_GAP_DIP, button)
            }
            FieldKind::TripleButtonA => (label_x, triple_w),
            FieldKind::TripleButtonB => (label_x + triple_w + triple_gap, triple_w),
            FieldKind::TripleButtonC => {
                let bx = label_x + (triple_w + triple_gap) * 2;
                (bx, (control_right - bx).max(48))
            }
            FieldKind::PresetSegment(slot) => {
                let gap = 6;
                let idx = (slot as i32).clamp(0, 4);
                if wrap_presets {
                    if idx < 3 {
                        let seg_w = ((usable - gap * 2) / 3).max(44);
                        let bx = label_x + (seg_w + gap) * idx;
                        let bw = if idx == 2 {
                            (control_right - bx).max(40)
                        } else {
                            seg_w
                        };
                        (bx, bw)
                    } else if idx == 3 {
                        let bw = ((usable - gap) * 65 / 100).max(80);
                        (label_x, bw)
                    } else {
                        let left_w = ((usable - gap) * 65 / 100).max(80);
                        let bx = label_x + left_w + gap;
                        (bx, (control_right - bx).max(48))
                    }
                } else {
                    let count = 5;
                    let seg_w = ((usable - gap * (count - 1)) / count).max(44);
                    let bx = label_x + (seg_w + gap) * idx;
                    let bw = if idx == count - 1 {
                        (control_right - bx).max(40)
                    } else {
                        seg_w
                    };
                    (bx, bw)
                }
            }
            FieldKind::QuickChip(slot, total) => {
                let gap = 6;
                let count = (total as i32).max(1);
                let idx = (slot as i32).clamp(0, count - 1);
                let chip_w = ((usable - gap * (count - 1)) / count).max(40);
                let bx = label_x + (chip_w + gap) * idx;
                let bw = if idx == count - 1 {
                    (control_right - bx).max(40)
                } else {
                    chip_w
                };
                (bx, bw)
            }
            FieldKind::DriveList | FieldKind::FontPreviewCard => (label_x, usable),
        };
        let mut effective_top_dip = record.top_dip;
        if context.page_index == PAGE_TRANSFER && preset_extra > 0 {
            if let FieldKind::PresetSegment(slot) = record.kind {
                if slot >= 3 {
                    effective_top_dip += K_CONTROL_HEIGHT_DIP + 6;
                }
            } else if record.top_dip > context.preset_card_top_dip + 50 {
                effective_top_dip += preset_extra;
            }
        }
        let pixel_x = px(context, x);
        let pixel_y = px(context, effective_top_dip) - context.scroll_px;
        let pixel_w = px(context, width).max(1);
        let pixel_h = px(context, record.height_dip).max(1);

        let mut flags = SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOREDRAW | SWP_NOCOPYBITS;
        let view_h_px = px(context, metrics.page_h).max(200);
        let in_view = pixel_y + pixel_h >= -64 && pixel_y <= view_h_px + 64;
        if scroll_only {
            // Controls keep their exact size during scroll; crucially this stops Win32 from
            // transiently expanding COMBOBOX windows to their 200-DIP drop-down height mid-scroll.
            flags |= SWP_NOSIZE;
            flags |= if in_view { SWP_SHOWWINDOW } else { SWP_HIDEWINDOW };
        } else {
            flags |= if in_view { SWP_SHOWWINDOW } else { SWP_HIDEWINDOW };
        }

        // SAFETY: the control is live; coordinates are in parent-client pixels.
        unsafe {
            if let Some(current_hdwp) = hdwp {
                match DeferWindowPos(
                    current_hdwp,
                    record.hwnd,
                    None,
                    pixel_x,
                    pixel_y,
                    pixel_w,
                    pixel_h,
                    flags,
                ) {
                    Ok(next) => hdwp = Some(next),
                    Err(_) => {
                        hdwp = None;
                        let _ = SetWindowPos(
                            record.hwnd,
                            None,
                            pixel_x,
                            pixel_y,
                            pixel_w,
                            pixel_h,
                            flags,
                        );
                    }
                }
            } else {
                let _ = SetWindowPos(
                    record.hwnd,
                    None,
                    pixel_x,
                    pixel_y,
                    pixel_w,
                    pixel_h,
                    flags,
                );
            }
        }
    }

    // SAFETY: commits the deferred moves atomically, then re-enables page redrawing.
    unsafe {
        if let Some(final_hdwp) = hdwp {
            let _ = EndDeferWindowPos(final_hdwp);
        }
        let _ = SendMessageW(context.page, WM_SETREDRAW, WPARAM(1), LPARAM(0));
    }
}

fn layout_footer(context: &DialogContext, metrics: &Metrics) {
    if !context.restore_button.is_invalid() {
        // SAFETY: the button is live; the position is in dialog-client pixels.
        unsafe {
            let _ = SetWindowPos(
                context.restore_button,
                None,
                px(context, metrics.restore_x),
                px(context, metrics.footer_y),
                px(context, metrics.restore_w),
                px(context, metrics.footer_h),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
    if !context.error_label.is_invalid() {
        let has_error = !get_window_text(context.error_label).trim().is_empty();
        // SAFETY: the static control is live.
        unsafe {
            let _ = ShowWindow(
                context.error_label,
                if metrics.error_w > 0 && has_error { SW_SHOW } else { SW_HIDE },
            );
            let _ = SetWindowPos(
                context.error_label,
                None,
                px(context, metrics.error_x),
                px(context, metrics.footer_y),
                px(context, metrics.error_w.max(1)),
                px(context, metrics.footer_h),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
}

fn relayout(context: &mut DialogContext) {
    if context.hwnd.is_invalid() || context.page.is_invalid() {
        return;
    }
    close_open_combos(context);
    let mut client = RECT::default();
    // SAFETY: the dialog is live; RECT is an out-parameter.
    unsafe {
        let _ = GetClientRect(context.hwnd, &mut client);
    }
    let metrics = compute_metrics(
        context,
        client.right - client.left,
        client.bottom - client.top,
    );
    context.layout = metrics;
    // The Fluent nav column carries a title block above its list, so the listbox starts below it.
    let nav_header_extra = if context.is_embedded {
        24 + K_PAGE_PADDING_DIP
    } else {
        0
    };
    let nav_header_h = (K_NAV_HEADER_HEIGHT_DIP + nav_header_extra).min((metrics.nav_h / 3).max(0));
    // SAFETY: the child windows are live; the position is in dialog-client pixels.
    unsafe {
        let _ = SetWindowPos(
            context.nav,
            None,
            px(context, metrics.nav_x),
            px(context, metrics.nav_y + nav_header_h),
            px(context, metrics.nav_w),
            px(context, (metrics.nav_h - nav_header_h).max(0)),
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
        let _ = SetWindowPos(
            context.page,
            None,
            px(context, metrics.page_x),
            px(context, metrics.page_y),
            px(context, metrics.page_w),
            px(context, metrics.page_h),
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
    layout_footer(context, &metrics);

    let page_client_px = px(context, metrics.page_h);
    let (_, mut extra_dip) = transfer_preset_wrap_metrics(metrics.page_w, 0);
    if context.page_index != PAGE_TRANSFER {
        extra_dip = 0;
    }
    let content_px = px(
        context,
        context.page_content_bottom[context.page_index as usize] + extra_dip,
    );
    let max_scroll = (content_px - page_client_px).max(0);
    let need_scroll = max_scroll > 0;
    context.scroll_px = context.scroll_px.clamp(0, max_scroll);
    let mut info = SCROLLINFO::default();
    info.cbSize = size_of::<SCROLLINFO>() as u32;
    info.fMask = SIF_RANGE | SIF_PAGE | SIF_POS;
    info.nMin = 0;
    // Native scrollbar semantics: the thumb can reach nMax - nPage + 1, i.e. maxScroll.
    info.nMax = (content_px - 1).max(0);
    info.nPage = page_client_px.max(0) as u32;
    info.nPos = context.scroll_px;
    // SAFETY: the page window is live; the SCROLLINFO is initialized.
    unsafe {
        let _ = SetScrollInfo(context.page, SB_VERT, &info, true);
        let _ = ShowScrollBar(context.page, SB_VERT, need_scroll);
    }
    layout_page_controls(context, &metrics, need_scroll, false);
    repaint_page(context);
    update_settings_hud_overlay(context);
}

fn compute_max_scroll_px(context: &DialogContext) -> (Metrics, i32) {
    let mut client = RECT::default();
    unsafe {
        let _ = GetClientRect(context.hwnd, &mut client);
    }
    let metrics = compute_metrics(
        context,
        client.right - client.left,
        client.bottom - client.top,
    );
    let page_client_px = px(context, metrics.page_h);
    let (_, mut extra_dip) = transfer_preset_wrap_metrics(metrics.page_w, 0);
    if context.page_index != PAGE_TRANSFER {
        extra_dip = 0;
    }
    let content_px = px(
        context,
        context.page_content_bottom[context.page_index as usize] + extra_dip,
    );
    (metrics, (content_px - page_client_px).max(0))
}

fn stop_scroll_anim(context: &mut DialogContext) {
    if context.scroll_anim_active && !context.page.is_invalid() {
        unsafe {
            let _ = KillTimer(context.page, K_SCROLL_ANIM_TIMER_ID);
        }
    }
    context.scroll_anim_active = false;
    context.scroll_last_tick = None;
}

fn apply_scroll_px_now(context: &mut DialogContext, new_position: i32) {
    let (metrics, max_scroll) = compute_max_scroll_px(context);
    let clamped = new_position.clamp(0, max_scroll);
    if clamped == context.scroll_px {
        return;
    }
    context.scroll_px = clamped;
    let mut info = SCROLLINFO::default();
    info.cbSize = size_of::<SCROLLINFO>() as u32;
    info.fMask = SIF_POS;
    info.nPos = clamped;
    unsafe {
        SetScrollInfo(context.page, SB_VERT, &info, true);
    }
    layout_page_controls(context, &metrics, max_scroll > 0, true);
    if !context.page.is_invalid() {
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::RedrawWindow(
                context.page,
                None,
                None,
                windows::Win32::Graphics::Gdi::RDW_INVALIDATE
                    | windows::Win32::Graphics::Gdi::RDW_ALLCHILDREN,
            );
        }
    }
}

fn scroll_page(context: &mut DialogContext, new_position: i32) {
    close_open_combos(context);
    stop_scroll_anim(context);
    let (_, max_scroll) = compute_max_scroll_px(context);
    let clamped = new_position.clamp(0, max_scroll);
    context.scroll_current_px = clamped as f32;
    context.scroll_target_px = clamped as f32;
    apply_scroll_px_now(context, clamped);
}

fn scroll_page_smooth_delta(context: &mut DialogContext, delta_px: f32) {
    close_open_combos(context);
    let (_, max_scroll) = compute_max_scroll_px(context);
    if max_scroll <= 0 {
        stop_scroll_anim(context);
        return;
    }
    let mut anim_enabled: i32 = 1;
    let _ = unsafe {
        SystemParametersInfoW(
            windows::Win32::UI::WindowsAndMessaging::SPI_GETCLIENTAREAANIMATION,
            0,
            Some(&mut anim_enabled as *mut _ as *mut core::ffi::c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    if anim_enabled == 0 {
        let next = (context.scroll_px as f32 + delta_px).round() as i32;
        scroll_page(context, next);
        return;
    }
    if !context.scroll_anim_active {
        context.scroll_current_px = context.scroll_px as f32;
        context.scroll_target_px = context.scroll_px as f32;
    }
    context.scroll_target_px = (context.scroll_target_px + delta_px).clamp(0.0, max_scroll as f32);
    if !context.scroll_anim_active && !context.page.is_invalid() {
        context.scroll_anim_active = true;
        context.scroll_last_tick = Some(std::time::Instant::now());
        unsafe {
            let _ = SetTimer(context.page, K_SCROLL_ANIM_TIMER_ID, 16, None);
        }
    }
}

/// Repaints the page and every child after a page switch or resize.
fn repaint_page(context: &DialogContext) {
    if context.page.is_invalid() {
        return;
    }
    // SAFETY: the page window is live; WM_PAINT double-buffers so RDW_ERASE is unnecessary.
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::RedrawWindow(
            context.page,
            None,
            None,
            windows::Win32::Graphics::Gdi::RDW_INVALIDATE
                | windows::Win32::Graphics::Gdi::RDW_ALLCHILDREN,
        );
    }
}

fn switch_page(context: &mut DialogContext, page: i32) {
    if !(0..PAGE_COUNT as i32).contains(&page) || page == context.page_index {
        return;
    }
    stop_scroll_anim(context);
    close_open_combos(context);
    if !context.page.is_invalid() {
        unsafe {
            let _ = SendMessageW(context.page, WM_SETREDRAW, WPARAM(0), LPARAM(0));
        }
    }
    context.page_index = page;
    context.scroll_px = 0;
    context.scroll_current_px = 0.0;
    context.scroll_target_px = 0.0;
    context.page_fb.invalidate();
    ensure_page_built(context, page);
    // The Advanced page shows the live drive list: re-enumerate on entry so a stick plugged in
    // while the dialog was open appears without pressing Refresh.
    if page == PAGE_ADVANCED {
        refresh_drive_picker(context);
    }
    if page == PAGE_INTEGRATION {
        update_shell_status(context);
    }
    if !context.error_label.is_invalid() {
        set_window_text(context.error_label, crate::ui::i18n::tf("settings.auto_save"));
        // SAFETY: the static control is live.
        unsafe {
            let _ = ShowWindow(context.error_label, SW_SHOW);
        }
    }
    relayout(context);
    if !context.page.is_invalid() {
        unsafe {
            let _ = SendMessageW(context.page, WM_SETREDRAW, WPARAM(1), LPARAM(0));
        }
    }
    repaint_page(context);
    // SAFETY: the nav listbox is live.
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(context.nav, None, BOOL(1));
    }
}

fn invalidate_footer_pill(context: &DialogContext) {
    if context.hwnd.is_invalid() || context.layout.footer_h <= 0 || context.layout.pill_w <= 0 {
        return;
    }
    let rc = RECT {
        left: px(context, context.layout.pill_x - 4),
        top: px(context, context.layout.footer_y - 2),
        right: px(context, context.layout.pill_x + context.layout.pill_w + 4),
        bottom: px(context, context.layout.footer_y + context.layout.footer_h + 2),
    };
    // SAFETY: context.hwnd is live.
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(context.hwnd, Some(&rc), BOOL(1));
    }
}

fn schedule_autosave(context: &mut DialogContext) {
    if context.suppress_autosave || context.hwnd.is_invalid() {
        return;
    }
    context.autosave_pending = true;
    // SAFETY: context.hwnd is live; SetTimer replaces any prior debounced K_AUTOSAVE_TIMER_ID.
    unsafe {
        let _ = SetTimer(context.hwnd, K_AUTOSAVE_TIMER_ID, 350, None);
    }
}

fn commit_autosave_now(context: &mut DialogContext) -> bool {
    if !context.hwnd.is_invalid() {
        // SAFETY: context.hwnd is live.
        unsafe {
            let _ = KillTimer(context.hwnd, K_AUTOSAVE_TIMER_ID);
        }
    }
    context.autosave_pending = false;
    match read_controls(context) {
        Ok(result) => {
            let detected = crate::platform::settings::TransferPreset::detect(&result);
            if detected != context.active_preset {
                refresh_preset_buttons(context, detected);
            }
            context.result = result.clone();
            context.working = result.clone();
            let _ = result.save();
            context.accepted = true;
            clear_error(context);
            context.saved_pill_visible = true;
            if !context.hwnd.is_invalid() {
                // SAFETY: context.hwnd is live.
                unsafe {
                    let _ = SetTimer(context.hwnd, K_SAVED_PILL_TIMER_ID, 2500, None);
                }
                invalidate_footer_pill(context);
            }
            if !context.owner.is_invalid() {
                // SAFETY: owner is live; notify MainWindow that settings updated atomically.
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                        context.owner,
                        windows::Win32::UI::WindowsAndMessaging::WM_APP + 27,
                        WPARAM(1),
                        LPARAM(0),
                    );
                }
            }
            true
        }
        Err(error) => {
            set_error(context, &error);
            false
        }
    }
}

fn set_error(context: &mut DialogContext, text: &str) {
    if context.error_label.is_invalid() {
        return;
    }
    set_window_text(context.error_label, text);
    // SAFETY: the static control is live.
    unsafe {
        let _ = ShowWindow(context.error_label, SW_SHOW);
    }
    // SAFETY: the static control is live.
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(context.error_label, None, BOOL(1));
    }
}

fn clear_error(context: &mut DialogContext) {
    if context.error_label.is_invalid() {
        return;
    }
    set_window_text(context.error_label, "");
    // Hide the static label when empty so it never paints a grey box in the footer.
    unsafe {
        let _ = ShowWindow(context.error_label, SW_HIDE);
        if !context.hwnd.is_invalid() {
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(context.hwnd, None, BOOL(1));
        }
    }
}

fn handle_shell_action(context: &mut DialogContext, install: bool) {
    // The Install button is an explicit request: turn the master switch on so the Settings-driven
    // verb set is applied instead of silently doing nothing. Uninstall leaves it untouched.
    if install {
        set_checked(context.shell_enable, true);
    }
    let mut notes: Vec<String> = Vec::new();
    let result: Result<(), String> = if install {
        if let Ok(settings) = read_controls(context) {
            ShellIntegration::install_with_settings(&settings).map(|menu_notes| {
                notes = menu_notes;
            })
        } else {
            ShellIntegration::install()
        }
    } else {
        ShellIntegration::uninstall()
    };
    if let Err(error) = result {
        let message = if error.is_empty() {
            "Shell integration failed.".to_owned()
        } else {
            error
        };
        let _ = crate::ui::fluent_dialog::show_message_themed(
            context.hwnd,
            crate::ui::i18n::t("settings.title"),
            &message,
            context.dark,
        );
        return;
    }
    update_shell_status(context);
    let base = if install {
        "Explorer integration installed.\n\nIf Explorer was already open, the context menu \
         appears on the next right-click."
    } else {
        "Explorer integration removed."
    };
    let message = if notes.is_empty() {
        base.to_owned()
    } else {
        format!("{base}\n\n{}", notes.join("\n"))
    };
    let _ = crate::ui::fluent_dialog::show_message_themed(
        context.hwnd,
        crate::ui::i18n::t("settings.title"),
        &message,
        context.dark,
    );
}

/// `IDOK`/`IDCANCEL` as plain integers: they come from the `windows` crate as newtypes, so they
/// cannot be used directly as `i32` match patterns.
const FOOTER_SAVE_ID: i32 = IDOK.0;
const FOOTER_CANCEL_ID: i32 = IDCANCEL.0;

/// The one handler a `WM_COMMAND` control id dispatches to.
///
/// Spelling the routing out as a pure mapping (instead of a chain of `if id == …`) keeps it
/// verifiable without creating a window: a duplicated control id silently steals another control's
/// handler (the defect fixed by the unique-id guard in
/// `tests/test_settings_dialog_control_ids.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandTarget {
    /// A check-row label (`3000..3200`); clicking it toggles the checkbox at `checkbox_id`.
    CheckboxLabel { checkbox_id: i32 },
    BrowseLogPath,
    OpenLogDir,
    ShellElevate,
    ShellEnable,
    InstallShell,
    RemoveShell,
    DriveRefresh,
    DriveAddParallel,
    DriveAddGroup,
    TransferPreset(crate::platform::settings::TransferPreset),
    FilterFormatPreset(u8),
    FilterDatePreset(u8),
    FilterPickDate(bool),
    FontResetDefault,
    OpenWelcomeWizard,
    TestWebhook,
    BrowseDefaultDest,
    BrowseExcludeFiles,
    BrowseExcludeFolders,
    DownloadCloudflared,
    ResetShortcuts,
    ExportSettings,
    ImportSettings,
    RestoreDefaults,
    Save,
    Cancel,
    /// No immediate handler: edits/combos/checkboxes auto-save via debounced timer in `dialog_proc`.
    None,
}

/// Maps a `WM_COMMAND` id to the only handler that may run for it.
///
/// The order matters only for overlapping ranges: the reserved `3000..3200` label band comes first.
pub fn command_target(id: i32) -> CommandTarget {
    match id {
        3000..=3399 => CommandTarget::CheckboxLabel {
            checkbox_id: id - 2000,
        },
        ID_BROWSE_LOG_PATH => CommandTarget::BrowseLogPath,
        ID_OPEN_LOG_DIR => CommandTarget::OpenLogDir,
        ID_SHELL_ELEVATE => CommandTarget::ShellElevate,
        ID_SHELL_ENABLE => CommandTarget::ShellEnable,
        ID_INSTALL_SHELL => CommandTarget::InstallShell,
        ID_REMOVE_SHELL => CommandTarget::RemoveShell,
        ID_BTN_DRIVE_REFRESH => CommandTarget::DriveRefresh,
        ID_BTN_DRIVE_ADD_PARALLEL => CommandTarget::DriveAddParallel,
        ID_BTN_DRIVE_ADD_GROUP => CommandTarget::DriveAddGroup,
        ID_PRESET_BALANCED => {
            CommandTarget::TransferPreset(crate::platform::settings::TransferPreset::Balanced)
        }
        ID_PRESET_NVME => {
            CommandTarget::TransferPreset(crate::platform::settings::TransferPreset::NvmeTurbo)
        }
        ID_PRESET_HDD => {
            CommandTarget::TransferPreset(crate::platform::settings::TransferPreset::HddQuiet)
        }
        ID_PRESET_NAS => {
            CommandTarget::TransferPreset(crate::platform::settings::TransferPreset::NasNetwork)
        }
        ID_FONT_RESET_BTN => CommandTarget::FontResetDefault,
        ID_WELCOME_WIZARD => CommandTarget::OpenWelcomeWizard,
        ID_WEBHOOK_TEST => CommandTarget::TestWebhook,
        ID_DEFAULT_DEST_BROWSE => CommandTarget::BrowseDefaultDest,
        ID_FILTER_EXCLUDE_BROWSE => CommandTarget::BrowseExcludeFiles,
        ID_FILTER_EXCLUDE_FOLDERS_BROWSE => CommandTarget::BrowseExcludeFolders,
        ID_LAN_CF_DOWNLOAD => CommandTarget::DownloadCloudflared,
        ID_SHORTCUT_RESET => CommandTarget::ResetShortcuts,
        ID_BTN_SETTINGS_EXPORT => CommandTarget::ExportSettings,
        ID_BTN_SETTINGS_IMPORT => CommandTarget::ImportSettings,
        ID_BTN_SETTINGS_RESET => CommandTarget::RestoreDefaults,
        ID_FILTER_FMT_ALL => CommandTarget::FilterFormatPreset(0),
        ID_FILTER_FMT_IMAGES => CommandTarget::FilterFormatPreset(1),
        ID_FILTER_FMT_VIDEO => CommandTarget::FilterFormatPreset(2),
        ID_FILTER_FMT_AUDIO => CommandTarget::FilterFormatPreset(3),
        ID_FILTER_FMT_DOCS => CommandTarget::FilterFormatPreset(4),
        ID_FILTER_FMT_ARCHIVE => CommandTarget::FilterFormatPreset(5),
        ID_FILTER_DATE_TODAY => CommandTarget::FilterDatePreset(0),
        ID_FILTER_DATE_7D => CommandTarget::FilterDatePreset(1),
        ID_FILTER_DATE_30D => CommandTarget::FilterDatePreset(2),
        ID_FILTER_DATE_YEAR => CommandTarget::FilterDatePreset(3),
        ID_FILTER_DATE_CLEAR => CommandTarget::FilterDatePreset(4),
        ID_FILTER_FROM_DATE => CommandTarget::FilterPickDate(true),
        ID_FILTER_TO_DATE => CommandTarget::FilterPickDate(false),
        ID_RESTORE => CommandTarget::RestoreDefaults,
        FOOTER_SAVE_ID => CommandTarget::Save,
        FOOTER_CANCEL_ID => CommandTarget::Cancel,
        _ => CommandTarget::None,
    }
}

/// Applies the drive-picker selection to the parallel-drives field or to the group list.
fn add_selected_drives(context: &mut DialogContext, as_group: bool) {
    let letters = selected_drive_letters(context);
    if letters.is_empty() {
        set_error(context, t("settings.drive.select_first"));
        return;
    }
    clear_error(context);
    if !as_group {
        // Union of the letters already configured and the new selection, order preserved.
        let mut existing =
            crate::platform::drives::letters_from_string(&get_window_text(context.parallel_drives));
        for letter in letters {
            if !existing.contains(&letter) {
                existing.push(letter);
            }
        }
        set_window_text(
            context.parallel_drives,
            &crate::platform::drives::string_from_letters(&existing),
        );
    } else {
        let non_physical = letters.iter().any(|ch| {
            context
                .drive_entries
                .iter()
                .find(|entry| entry.letter.eq_ignore_ascii_case(ch))
                .map(|entry| matches!(entry.kind, "Cloud" | "Virtual" | "Network"))
                .unwrap_or(false)
        });
        if non_physical {
            set_error(context, t("settings.drive.cloud_group_blocked"));
            return;
        }
        let updated = crate::platform::drives::append_group(
            &get_window_text(context.drive_groups),
            &letters,
        );
        set_window_text(context.drive_groups, &updated);
    }
}

fn handle_command(context: &mut DialogContext, id: i32) {
    match command_target(id) {
        CommandTarget::CheckboxLabel { checkbox_id } => {
            // SAFETY: the page window is live; `GetDlgItem` only reads the child table.
            unsafe {
                if let Ok(chk) = GetDlgItem(context.page, checkbox_id) {
                    // A control disabled by `mark_not_applied` must stay inert even when its
                    // (still enabled) label is clicked; otherwise the row would accept input that
                    // the engine ignores.
                    if !chk.is_invalid()
                        && windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled(chk).as_bool()
                    {
                        set_checked(chk, !is_checked(chk));
                        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(chk, None, BOOL(1));
                        schedule_autosave(context);
                    }
                }
            }
        }
        CommandTarget::BrowseLogPath => {
            if let Some(folder) = crate::ui::dialogs::browse_for_folder(context.hwnd) {
                let full_log = crate::core::path_utils::combine_path(&folder, "supercopy.log");
                set_window_text(context.log_path, &full_log);
                schedule_autosave(context);
            }
        }
        CommandTarget::OpenLogDir => {
            let path = get_window_text(context.log_path);
            let log_file = if path.trim().is_empty() {
                Settings::default_log_path()
            } else {
                path
            };
            let p = std::path::Path::new(&log_file);
            let dir = if p.is_dir() {
                p.to_path_buf()
            } else if let Some(parent) = p.parent() {
                parent.to_path_buf()
            } else {
                std::path::PathBuf::from(Settings::default_log_path())
            };
            let _ = std::fs::create_dir_all(&dir);
            let _ = std::process::Command::new("explorer.exe").arg(&dir).spawn();
        }
        CommandTarget::ShellElevate => {
            if !crate::platform::security::is_process_elevated()
                && crate::platform::security::relaunch_elevated(&["--settings-dialog"])
            {
                let _ = unsafe { DestroyWindow(context.hwnd) };
            }
        }
        CommandTarget::ShellEnable => {
            let enabled = is_checked(context.shell_enable);
            handle_shell_action(context, enabled);
            schedule_autosave(context);
        }
        CommandTarget::InstallShell => {
            handle_shell_action(context, true);
            schedule_autosave(context);
        }
        CommandTarget::RemoveShell => {
            handle_shell_action(context, false);
            schedule_autosave(context);
        }
        CommandTarget::DriveRefresh => refresh_drive_picker(context),
        CommandTarget::DriveAddParallel => {
            add_selected_drives(context, false);
            schedule_autosave(context);
        }
        CommandTarget::DriveAddGroup => {
            add_selected_drives(context, true);
            schedule_autosave(context);
        }
        CommandTarget::TransferPreset(preset) => {
            // Paint the active preset segment FIRST (<1ms visual feedback) before updating fields.
            refresh_preset_buttons(context, preset);
            for btn in [
                context.preset_balanced,
                context.preset_nvme,
                context.preset_hdd,
                context.preset_nas,
                context.preset_custom_badge,
            ] {
                if !btn.is_invalid() {
                    unsafe {
                        let _ = windows::Win32::Graphics::Gdi::UpdateWindow(btn);
                    }
                }
            }
            let mut next = read_controls(context).unwrap_or_else(|_| context.working.clone());
            preset.apply_to_settings(&mut next);
            context.working = next.clone();
            // Update ONLY the Transfer-page controls touched by presets (avoiding a 9-page rebuild).
            let prev_suppress = context.suppress_autosave;
            context.suppress_autosave = true;
            set_window_text(context.workers, &next.workers.to_string());
            set_window_text(context.buffer, &(next.buffer_bytes / (1024 * 1024)).to_string());
            set_window_text(context.small_file, &(next.small_file_bytes / 1024).to_string());
            set_checked(context.direct_io, next.direct_io_enabled);
            set_window_text(
                context.direct_io_thresh,
                &(next.direct_io_threshold_bytes / (1024 * 1024)).to_string(),
            );
            set_checked(context.write_through, next.write_through);
            set_checked(context.disk_aware_queue, next.disk_aware_queue);
            context.suppress_autosave = prev_suppress;
            schedule_autosave(context);
        }
        CommandTarget::FilterFormatPreset(idx) => {
            let pat = match idx {
                1 => "*.jpg;*.jpeg;*.png;*.webp;*.gif;*.bmp;*.heic;*.raw",
                2 => "*.mp4;*.mkv;*.mov;*.avi;*.wmv;*.webm",
                3 => "*.mp3;*.flac;*.wav;*.aac;*.m4a;*.ogg",
                4 => "*.pdf;*.doc;*.docx;*.xls;*.xlsx;*.ppt;*.pptx;*.txt;*.md",
                5 => "*.zip;*.7z;*.rar;*.tar;*.gz;*.iso",
                _ => "*",
            };
            set_window_text(context.filter_include, pat);
            unsafe {
                let _ = SendMessageW(context.filter_include, EM_SETSEL_MSG, WPARAM(0), LPARAM(0));
            }
            schedule_autosave(context);
        }
        CommandTarget::FilterDatePreset(idx) => {
            let today = local_date_days_ago(0);
            match idx {
                0 => {
                    set_date_picker_str(context.filter_from_date, &today);
                    set_date_picker_str(context.filter_to_date, "");
                }
                1 => {
                    set_date_picker_str(context.filter_from_date, &local_date_days_ago(7));
                    set_date_picker_str(context.filter_to_date, "");
                }
                2 => {
                    set_date_picker_str(context.filter_from_date, &local_date_days_ago(30));
                    set_date_picker_str(context.filter_to_date, "");
                }
                3 => {
                    let year_start = format!("{}-01-01", &today[..4.min(today.len())]);
                    set_date_picker_str(context.filter_from_date, &year_start);
                    set_date_picker_str(context.filter_to_date, "");
                }
                _ => {
                    set_date_picker_str(context.filter_from_date, "");
                    set_date_picker_str(context.filter_to_date, "");
                }
            }
            schedule_autosave(context);
        }
        CommandTarget::FilterPickDate(is_from) => {
            let btn = if is_from {
                context.filter_from_date
            } else {
                context.filter_to_date
            };
            let mut anchor = RECT::default();
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::GetWindowRect(btn, &mut anchor);
            }
            let cur = get_date_picker_str(btn);
            if let Some(picked) = crate::ui::fluent_pickers::show_fluent_calendar_popup(
                context.hwnd,
                anchor,
                &cur,
                context.dpi,
                context.dark,
            ) {
                set_date_picker_str(btn, &picked);
                schedule_autosave(context);
            }
        }
        CommandTarget::FontResetDefault => {
            let mut next = read_controls(context).unwrap_or_else(|_| context.working.clone());
            next.custom_font_name.clear();
            next.custom_font_size = 14;
            context.working = next.clone();
            fill_font_family_combo(context, "");
            fill_font_size_combo(context.font_size_combo, 14);
            refresh_font_preview_card(context, "", 14);
            let _ = commit_autosave_now(context);
        }
        CommandTarget::OpenWelcomeWizard => {
            if !context.owner.is_invalid() {
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                        context.owner,
                        windows::Win32::UI::WindowsAndMessaging::WM_APP + 27,
                        WPARAM(2),
                        LPARAM(0),
                    );
                }
            }
        }
        CommandTarget::TestWebhook => {
            let url = get_window_text(context.webhook_url);
            let hwnd_raw = context.hwnd.0 as isize;
            std::thread::spawn(move || {
                let message = match crate::platform::webhook::test(&url) {
                    Ok(()) => crate::ui::i18n::t("settings.auto.webhook_test_ok").to_string(),
                    Err(err) => {
                        crate::ui::i18n::fill_template(
                            crate::ui::i18n::t("settings.auto.webhook_test_fail"),
                            &[&err],
                        )
                    }
                };
                let ptr = Box::into_raw(Box::new(message));
                let hwnd = windows::Win32::Foundation::HWND(hwnd_raw as *mut core::ffi::c_void);
                unsafe {
                    let posted = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                        hwnd,
                        WM_WEBHOOK_TEST_RESULT,
                        WPARAM(0),
                        LPARAM(ptr as isize),
                    );
                    if posted.is_err() {
                        drop(Box::from_raw(ptr));
                    }
                }
            });
        }
        CommandTarget::BrowseDefaultDest => {
            if let Some(folder) = crate::ui::dialogs::browse_for_folder(context.hwnd) {
                if !folder.trim().is_empty() {
                    set_window_text(context.default_dest_dir, folder.trim());
                    let _ = commit_autosave_now(context);
                }
            }
        }
        CommandTarget::BrowseExcludeFiles => {
            let cur = get_window_text(context.filter_exclude);
            if let Some(updated) = crate::ui::list_editor_dialog::show_pattern_list_editor(
                context.hwnd,
                t("settings.filter.exclude_files"),
                &cur,
                false,
                context.dark,
            ) {
                set_window_text(context.filter_exclude, &updated);
                let _ = commit_autosave_now(context);
            }
        }
        CommandTarget::BrowseExcludeFolders => {
            let cur = get_window_text(context.filter_exclude_folders);
            if let Some(updated) = crate::ui::list_editor_dialog::show_pattern_list_editor(
                context.hwnd,
                t("settings.filter.exclude_folders"),
                &cur,
                true,
                context.dark,
            ) {
                set_window_text(context.filter_exclude_folders, &updated);
                let _ = commit_autosave_now(context);
            }
        }
        CommandTarget::ResetShortcuts => {
            let def = Settings::defaults();
            set_window_text(context.shortcut_new_transfer, &def.shortcut_new_transfer);
            set_window_text(context.shortcut_open_settings, &def.shortcut_open_settings);
            set_window_text(context.shortcut_toggle_console, &def.shortcut_toggle_console);
            set_window_text(context.shortcut_toggle_graph, &def.shortcut_toggle_graph);
            set_window_text(context.shortcut_edit_path, &def.shortcut_edit_path);
            set_window_text(context.global_hotkey, &def.global_hotkey);
        }
        CommandTarget::ExportSettings => {
            let current = read_controls(context).unwrap_or_else(|_| context.working.clone());
            if let Some(path) =
                crate::ui::dialogs::save_json_file(context.hwnd, "supercopy-settings-backup.json")
            {
                match current.export_to_file(&path) {
                    Ok(()) => crate::ui::dialogs::show_info(
                        context.hwnd,
                        t("settings.backup.export_ok"),
                    ),
                    Err(err) => crate::ui::dialogs::show_error(context.hwnd, &err),
                }
            }
        }
        CommandTarget::ImportSettings => {
            if let Some(path) = crate::ui::dialogs::open_json_file(context.hwnd) {
                match Settings::import_from_file(&path, &context.working.license_key) {
                    Ok(imported) => {
                        context.working = imported.clone();
                        apply_to_controls(context, &imported);
                        let _ = commit_autosave_now(context);
                        crate::ui::dialogs::show_info(
                            context.hwnd,
                            t("settings.backup.import_ok"),
                        );
                    }
                    Err(err) => crate::ui::dialogs::show_error(context.hwnd, &err),
                }
            }
        }
        CommandTarget::DownloadCloudflared => {
            let hwnd_raw = context.hwnd.0 as isize;
            std::thread::spawn(move || {
                let post_msg = move |message: String| {
                    let ptr = Box::into_raw(Box::new(message));
                    let hwnd =
                        windows::Win32::Foundation::HWND(hwnd_raw as *mut core::ffi::c_void);
                    unsafe {
                        let posted = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                            hwnd,
                            WM_WEBHOOK_TEST_RESULT,
                            WPARAM(0),
                            LPARAM(ptr as isize),
                        );
                        if posted.is_err() {
                            drop(Box::from_raw(ptr));
                        }
                    }
                };
                crate::ui::ffi_safety::run_worker_guarded(
                    "DownloadCloudflared",
                    |err| post_msg(format!("Download failed: {err}")),
                    || {
                        let message =
                            match crate::net_transfer::tunnel::download_cloudflared_via_winhttp(
                                |_, _| {},
                            ) {
                                Ok(path) => format!(
                                    "{}\n{}",
                                    crate::ui::i18n::tf("settings.lan.cf_installed"),
                                    path.display()
                                ),
                                Err(err) => err,
                            };
                        post_msg(message);
                    },
                );
            });
        }
        CommandTarget::RestoreDefaults => {
            // Restore resets every control from the documented defaults and commits immediately.
            let defaults = Settings::defaults();
            apply_to_controls(context, &defaults);
            clear_error(context);
            let _ = commit_autosave_now(context);
        }
        CommandTarget::Save => {
            let _ = commit_autosave_now(context);
        }
        CommandTarget::Cancel => {
            if context.autosave_pending {
                let _ = commit_autosave_now(context);
            }
            if context.is_embedded {
                if !context.owner.is_invalid() {
                    unsafe {
                        let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                            context.owner,
                            windows::Win32::UI::WindowsAndMessaging::WM_APP + 27,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                }
            } else {
                // SAFETY: the dialog is live; destroying it ends the modal loop.
                unsafe {
                    let _ = DestroyWindow(context.hwnd);
                }
            }
        }
        CommandTarget::None => {}
    }
}

/// Enter activates a focused push button instead of the default Save action; checkboxes are not
/// push buttons and keep the Save default (PH2B-9).
fn activate_focused_push_button(dialog: HWND) -> bool {
    // SAFETY: the window handles are live; the class/style queries only read.
    unsafe {
        let focus = GetFocus();
        if focus.is_invalid() || !matches!(GetParent(focus), Ok(parent) if parent == dialog) {
            return false;
        }
        let mut class_name = [0u16; 64];
        let length = GetClassNameW(focus, &mut class_name);
        if length <= 0 {
            return false;
        }
        let class = String::from_utf16_lossy(&class_name[..length as usize]);
        if !class.eq_ignore_ascii_case("Button") {
            return false;
        }
        let style = GetWindowLongPtrW(focus, GWL_STYLE) as u32;
        let kind = style & BS_TYPEMASK as u32;
        if kind != BS_PUSHBUTTON as u32
            && kind != BS_DEFPUSHBUTTON as u32
            && kind != BS_OWNERDRAW as u32
        {
            return false;
        }
        SendMessageW(focus, BM_CLICK, WPARAM(0), LPARAM(0));
        true
    }
}

// ---------------------------------------------------------------------------------------------
// Navigation list (owner-drawn native listbox: token colors, native selection/focus)
// ---------------------------------------------------------------------------------------------

fn invalidate_nav_item(context: &DialogContext, index: i32) {
    if context.nav.is_invalid() || !(0..PAGE_COUNT as i32).contains(&index) {
        return;
    }
    let mut rect = RECT::default();
    // SAFETY: the listbox is live; the RECT is an out-parameter.
    unsafe {
        if SendMessageW(
            context.nav,
            LB_GETITEMRECT,
            WPARAM(index as usize),
            LPARAM(&mut rect as *mut RECT as isize),
        )
        .0 != LB_ERR as isize
        {
            let _ =
                windows::Win32::Graphics::Gdi::InvalidateRect(context.nav, Some(&rect), BOOL(0));
        }
    }
}

fn draw_nav_icon(
    dc: HDC,
    context: &DialogContext,
    page_idx: i32,
    row_rc: &RECT,
    color: COLORREF,
) {
    let cx = row_rc.left + px(context, 22);
    let cy = (row_rc.top + row_rc.bottom) / 2;
    let x = |d: i32| cx + px(context, d);
    let y = |d: i32| cy + px(context, d);
    // SAFETY: dc is valid for this DRAWITEMSTRUCT; pen & brush are restored before return.
    unsafe {
        let pen = CreatePen(PS_SOLID, px(context, 1).max(1), color);
        let old_pen = SelectObject(
            dc,
            if pen.is_invalid() {
                GetStockObject(BLACK_PEN)
            } else {
                HGDIOBJ(pen.0)
            },
        );
        let old_brush = SelectObject(dc, GetStockObject(NULL_BRUSH));
        match page_idx {
            PAGE_GENERAL => {
                // Horizontal sliders
                let _ = MoveToEx(dc, x(-5), y(-3), None);
                let _ = LineTo(dc, x(5), y(-3));
                let _ = MoveToEx(dc, x(-1), y(-5), None);
                let _ = LineTo(dc, x(-1), y(-1));
                let _ = MoveToEx(dc, x(-5), y(3), None);
                let _ = LineTo(dc, x(5), y(3));
                let _ = MoveToEx(dc, x(2), y(1), None);
                let _ = LineTo(dc, x(2), y(5));
            }
            PAGE_TRANSFER => {
                // Bidirectional transfer arrows
                let _ = MoveToEx(dc, x(-5), y(-3), None);
                let _ = LineTo(dc, x(5), y(-3));
                let _ = MoveToEx(dc, x(2), y(-5), None);
                let _ = LineTo(dc, x(5), y(-3));
                let _ = LineTo(dc, x(2), y(-1));
                let _ = MoveToEx(dc, x(5), y(3), None);
                let _ = LineTo(dc, x(-5), y(3));
                let _ = MoveToEx(dc, x(-2), y(1), None);
                let _ = LineTo(dc, x(-5), y(3));
                let _ = LineTo(dc, x(-2), y(5));
            }
            PAGE_FILTERS => {
                // Funnel
                let _ = MoveToEx(dc, x(-5), y(-4), None);
                let _ = LineTo(dc, x(5), y(-4));
                let _ = LineTo(dc, x(1), y(0));
                let _ = LineTo(dc, x(1), y(5));
                let _ = MoveToEx(dc, x(-5), y(-4), None);
                let _ = LineTo(dc, x(-1), y(0));
                let _ = LineTo(dc, x(-1), y(4));
            }
            PAGE_FILESYSTEM => {
                // Folder
                let _ = MoveToEx(dc, x(-5), y(-4), None);
                let _ = LineTo(dc, x(-1), y(-4));
                let _ = LineTo(dc, x(1), y(-2));
                let _ = LineTo(dc, x(5), y(-2));
                let _ = LineTo(dc, x(5), y(4));
                let _ = LineTo(dc, x(-5), y(4));
                let _ = LineTo(dc, x(-5), y(-4));
            }
            PAGE_BEHAVIOR => {
                // Notification bell / automation
                let _ = MoveToEx(dc, x(-5), y(3), None);
                let _ = LineTo(dc, x(5), y(3));
                let _ = MoveToEx(dc, x(-3), y(3), None);
                let _ = LineTo(dc, x(-3), y(-1));
                let _ = LineTo(dc, x(-1), y(-4));
                let _ = LineTo(dc, x(1), y(-4));
                let _ = LineTo(dc, x(3), y(-1));
                let _ = LineTo(dc, x(3), y(3));
                let _ = MoveToEx(dc, x(-1), y(5), None);
                let _ = LineTo(dc, x(1), y(5));
            }
            PAGE_INTEGRATION => {
                // Interlocking link blocks
                let r = px(context, 2).max(1);
                let _ = RoundRect(dc, x(-5), y(-2), x(1), y(4), r, r);
                let _ = RoundRect(dc, x(-1), y(-4), x(5), y(2), r, r);
            }
            PAGE_FONT_TYPOGRAPHY => {
                // Typography "Aa" serif/sans glyph
                let _ = MoveToEx(dc, x(-5), y(4), None);
                let _ = LineTo(dc, x(-2), y(-4));
                let _ = LineTo(dc, x(1), y(4));
                let _ = MoveToEx(dc, x(-4), y(1), None);
                let _ = LineTo(dc, x(0), y(1));
                let _ = Ellipse(dc, x(2), y(-1), x(6), y(4));
                let _ = MoveToEx(dc, x(6), y(-1), None);
                let _ = LineTo(dc, x(6), y(4));
            }
            PAGE_LAN_P2P => {
                // P2P LAN nodes & lightning link
                let _ = Ellipse(dc, x(-6), y(-4), x(-2), y(0));
                let _ = Ellipse(dc, x(2), y(0), x(6), y(4));
                let _ = MoveToEx(dc, x(-2), y(-2), None);
                let _ = LineTo(dc, x(2), y(2));
                let _ = MoveToEx(dc, x(2), y(-4), None);
                let _ = LineTo(dc, x(5), y(-4));
                let _ = LineTo(dc, x(5), y(-1));
            }
            _ => {
                // Advanced gear
                let _ = Ellipse(dc, x(-4), y(-4), x(4), y(4));
                let _ = Ellipse(dc, x(-1), y(-1), x(2), y(2));
                let _ = MoveToEx(dc, x(0), y(-6), None);
                let _ = LineTo(dc, x(0), y(-4));
                let _ = MoveToEx(dc, x(0), y(4), None);
                let _ = LineTo(dc, x(0), y(6));
                let _ = MoveToEx(dc, x(-6), y(0), None);
                let _ = LineTo(dc, x(-4), y(0));
                let _ = MoveToEx(dc, x(4), y(0), None);
                let _ = LineTo(dc, x(6), y(0));
            }
        }
        SelectObject(dc, old_brush);
        SelectObject(dc, old_pen);
        if !pen.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(pen.0));
        }
    }
}

/// Draws one Windows 11 Settings style Fluent rounded card row inside `ID_DRIVE_LIST`.
fn draw_drive_card_item(context: &DialogContext, item: &DRAWITEMSTRUCT) {
    if item.hDC.is_invalid() || item.itemID == u32::MAX {
        return;
    }
    let idx = item.itemID as usize;
    let selected = (item.itemState.0 & ODS_SELECTED.0) != 0;
    let dc = item.hDC;

    unsafe {
        // Clear row background to match the enclosing surface card
        FillRect(dc, &item.rcItem, context.surface_brush);

        // Inner Fluent rounded card
        let card = RECT {
            left: item.rcItem.left + px(context, 2),
            top: item.rcItem.top + px(context, 2),
            right: item.rcItem.right - px(context, 2),
            bottom: item.rcItem.bottom - px(context, 2),
        };
        let fill_color = if selected {
            if context.dark {
                COLORREF(0x0036_3636)
            } else {
                COLORREF(0x00E8_F2FC)
            }
        } else if context.dark {
            COLORREF(0x0024_2424)
        } else {
            COLORREF(0x00F8_F8F8)
        };
        let border_color = if selected {
            context.colors.accent
        } else {
            context.colors.border
        };
        let card_brush = CreateSolidBrush(fill_color);
        paint_rounded_card(dc, &card, px(context, 6), px(context, 1), card_brush, border_color);
        if !card_brush.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(card_brush.0));
        }

        // Left 3px Accent pill when selected (Windows 11 Settings signature)
        if selected {
            let pill = RECT {
                left: card.left + px(context, 4),
                top: card.top + px(context, 10),
                right: card.left + px(context, 7),
                bottom: card.bottom - px(context, 10),
            };
            FillRect(dc, &pill, context.accent_brush);
        }

        // Drive letter badge (e.g. "C:")
        let (letter_str, title_str, subtitle_str) = if let Some(entry) = context.drive_entries.get(idx) {
            let letter = format!("{}:", entry.letter);
            let name = if entry.label.trim().is_empty() {
                format!("Local Disk ({}:)", entry.letter)
            } else {
                entry.label.clone()
            };
            let desc = entry.describe();
            let sub = desc
                .split_once("  ")
                .map(|(_, rest)| rest.trim().to_string())
                .unwrap_or_else(|| entry.kind.to_string());
            (letter, name, sub)
        } else {
            ("?:".to_string(), format!("Drive #{idx}"), String::new())
        };

        let badge = RECT {
            left: card.left + px(context, 14),
            top: card.top + px(context, 8),
            right: card.left + px(context, 52),
            bottom: card.bottom - px(context, 8),
        };
        let badge_bg = if selected {
            context.colors.accent
        } else if context.dark {
            COLORREF(0x0033_3333)
        } else {
            COLORREF(0x00E6_E6E6)
        };
        let badge_brush = CreateSolidBrush(badge_bg);
        paint_rounded_card(dc, &badge, px(context, 5), 0, badge_brush, badge_bg);
        if !badge_brush.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(badge_brush.0));
        }

        SetBkMode(dc, TRANSPARENT);
        SetTextColor(
            dc,
            if selected {
                to_color_ref(if context.dark {
                    theme::dark::K_TEXT_ON_ACCENT
                } else {
                    theme::K_TEXT_ON_ACCENT
                })
            } else {
                context.colors.text_primary
            },
        );
        let mut badge_w = to_wide(&letter_str);
        let mut badge_rc = badge;
        let prev_font = SelectObject(dc, HGDIOBJ(context.body_font.0));
        draw_text_w(
            dc,
            &mut badge_w,
            &mut badge_rc,
            DRAW_TEXT_FORMAT(DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0),
        );

        // Title (Volume Label) on top line
        let text_x = badge.right + px(context, 12);
        let text_r = card.right - px(context, 12);
        let mid_y = (card.top + card.bottom) / 2;
        SetTextColor(dc, context.colors.text_primary);
        let mut title_w = to_wide(&title_str);
        let mut title_rc = RECT {
            left: text_x,
            top: card.top + px(context, 5),
            right: text_r,
            bottom: mid_y + px(context, 1),
        };
        draw_text_w(
            dc,
            &mut title_w,
            &mut title_rc,
            DRAW_TEXT_FORMAT(DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0 | DT_END_ELLIPSIS.0),
        );

        // Subtitle (FS, capacity, Disk #, SSD/Cloud) on bottom line
        let _ = SelectObject(dc, HGDIOBJ(context.caption_font.0));
        SetTextColor(dc, context.colors.text_secondary);
        let mut sub_w = to_wide(&subtitle_str);
        let mut sub_rc = RECT {
            left: text_x,
            top: mid_y,
            right: text_r,
            bottom: card.bottom - px(context, 4),
        };
        draw_text_w(
            dc,
            &mut sub_w,
            &mut sub_rc,
            DRAW_TEXT_FORMAT(DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0 | DT_END_ELLIPSIS.0),
        );
        SelectObject(dc, prev_font);
    }
}

fn draw_nav_item(context: &DialogContext, item: &DRAWITEMSTRUCT) {
    if item.hDC.is_invalid() || item.itemID == u32::MAX {
        return;
    }
    let selected = (item.itemState.0 & ODS_SELECTED.0) != 0;
    let hover = !selected && item.itemID as i32 == context.nav_hover;
    // SAFETY: the DC and brushes are live for the duration of the paint message.
    unsafe {
        // Base canvas clear
        windows::Win32::Graphics::Gdi::FillRect(item.hDC, &item.rcItem, context.canvas_brush);

        if selected || hover {
            let mut pill = item.rcItem;
            pill.left += px(context, 4);
            pill.right -= px(context, 4);
            pill.top += px(context, 2);
            pill.bottom -= px(context, 2);

            let pill_color = if selected {
                if context.dark {
                    windows::Win32::Foundation::COLORREF(0x003A3A3A)
                } else {
                    windows::Win32::Foundation::COLORREF(0x00EAEAEA)
                }
            } else if context.dark {
                windows::Win32::Foundation::COLORREF(0x002B2B2B)
            } else {
                windows::Win32::Foundation::COLORREF(0x00F2F2F2)
            };
            let pill_brush = windows::Win32::Graphics::Gdi::CreateSolidBrush(pill_color);
            let null_pen = windows::Win32::Graphics::Gdi::GetStockObject(windows::Win32::Graphics::Gdi::NULL_PEN);
            let prev_brush = windows::Win32::Graphics::Gdi::SelectObject(item.hDC, windows::Win32::Graphics::Gdi::HGDIOBJ(pill_brush.0));
            let prev_pen = windows::Win32::Graphics::Gdi::SelectObject(item.hDC, null_pen);
            let _ = windows::Win32::Graphics::Gdi::RoundRect(
                item.hDC,
                pill.left,
                pill.top,
                pill.right,
                pill.bottom,
                px(context, 6),
                px(context, 6),
            );
            windows::Win32::Graphics::Gdi::SelectObject(item.hDC, prev_brush);
            windows::Win32::Graphics::Gdi::SelectObject(item.hDC, prev_pen);
            let _ = windows::Win32::Graphics::Gdi::DeleteObject(windows::Win32::Graphics::Gdi::HGDIOBJ(pill_brush.0));
        }

        if selected {
            // 3px vertical accent pill on the left
            let mut indicator = item.rcItem;
            indicator.left += px(context, 6);
            indicator.right = indicator.left + px(context, 3);
            indicator.top += px(context, 8);
            indicator.bottom -= px(context, 8);
            windows::Win32::Graphics::Gdi::FillRect(item.hDC, &indicator, context.accent_brush);
        }
    }
    let text_color = if context.high_contrast {
        context.colors.selected_text
    } else if context.dark {
        windows::Win32::Foundation::COLORREF(0x00FFFFFF)
    } else {
        context.colors.text_primary
    };
    let icon_color = if selected && !context.high_contrast {
        context.colors.accent
    } else if context.high_contrast {
        text_color
    } else {
        context.colors.text_secondary
    };
    draw_nav_icon(item.hDC, context, item.itemID as i32, &item.rcItem, icon_color);
    let mut text = [0u16; 64];
    // SAFETY: the listbox is live; the buffer is large enough for a page title.
    unsafe {
        SendMessageW(
            context.nav,
            LB_GETTEXT,
            WPARAM(item.itemID as usize),
            LPARAM(text.as_mut_ptr() as isize),
        );
        SetBkMode(item.hDC, TRANSPARENT);
        SetTextColor(item.hDC, text_color);
        let previous = SelectObject(item.hDC, HGDIOBJ(context.strong_font.0));
        let mut text_rect = item.rcItem;
        text_rect.left += px(context, 38);
        text_rect.right -= px(context, 8);
        draw_text_w(
            item.hDC,
            &mut text,
            &mut text_rect,
            windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT(
                windows::Win32::Graphics::Gdi::DT_LEFT.0
                    | windows::Win32::Graphics::Gdi::DT_VCENTER.0
                    | windows::Win32::Graphics::Gdi::DT_SINGLELINE.0
                    | windows::Win32::Graphics::Gdi::DT_END_ELLIPSIS.0
                    | windows::Win32::Graphics::Gdi::DT_NOPREFIX.0,
            ),
        );
        SelectObject(item.hDC, previous);
        // The Fluent nav marks selection with the filled row and the accent bar, not with the
        // classic dotted focus rectangle; keyboard focus stays visible through that pair.
    }
}

/// `DrawTextW` with a NUL-terminated UTF-16 buffer (always enforces `DT_NOPREFIX` so `&` renders literally).
fn draw_text_w(dc: HDC, text: &mut [u16], rect: &mut RECT, format: DRAW_TEXT_FORMAT) {
    // Truncate at the NUL terminator so the character count excludes it.
    let length = text
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(text.len());
    let fmt = DRAW_TEXT_FORMAT(format.0 | DT_NOPREFIX.0);
    // SAFETY: the DC and rect are live; the slice outlives the call.
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::DrawTextW(dc, &mut text[..length], rect, fmt);
    }
}

unsafe extern "system" fn nav_subclass_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _subclass_id: usize,
    ref_data: usize,
) -> LRESULT {
    let context_ptr = ref_data as *mut DialogContext;
    if !context_ptr.is_null() {
        // SAFETY: `ref_data` is the live context pointer passed to SetWindowSubclass.
        let context = unsafe { &mut *context_ptr };
        match message {
            WM_MOUSEMOVE => {
                let point = POINT {
                    x: loword_signed(lparam.0),
                    y: hiword_signed(lparam.0),
                };
                // SAFETY: the listbox is live; LB_ITEMFROMPOINT only reads.
                let result = unsafe {
                    SendMessageW(hwnd, LB_ITEMFROMPOINT, WPARAM(0), LPARAM(pack_point(point)))
                };
                let high = ((result.0 as usize) >> 16) as u16;
                let index = if high == 0 {
                    (result.0 as usize & 0xFFFF) as i32
                } else {
                    -1
                };
                if index != context.nav_hover {
                    let previous = context.nav_hover;
                    context.nav_hover = index;
                    invalidate_nav_item(context, previous);
                    invalidate_nav_item(context, index);
                }
                if !context.nav_tracking {
                    let mut track = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    // SAFETY: the listbox is live; the tracking struct is initialized.
                    context.nav_tracking = unsafe { TrackMouseEvent(&mut track) }.is_ok();
                }
            }
            WM_MOUSELEAVE_MESSAGE => {
                context.nav_tracking = false;
                if context.nav_hover >= 0 {
                    let previous = context.nav_hover;
                    context.nav_hover = -1;
                    invalidate_nav_item(context, previous);
                }
            }
            WM_ERASEBKGND => {
                let mut client = RECT::default();
                // SAFETY: the listbox is live; the DC comes from the message.
                unsafe {
                    let _ = GetClientRect(hwnd, &mut client);
                    windows::Win32::Graphics::Gdi::FillRect(
                        HDC(wparam.0 as *mut core::ffi::c_void),
                        &client,
                        context.canvas_brush,
                    );
                }
                return LRESULT(1);
            }
            _ => {}
        }
    }
    // SAFETY: forwards to the default listbox procedure.
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

const K_TOGGLE_ANIM_TIMER_ID: usize = 0x5A77;
const K_TOGGLE_ANIM_DURATION_MS: f32 = 150.0;

#[derive(Clone, Copy)]
struct ToggleAnimEntry {
    last_checked: bool,
    from_pos: f32,
    to_pos: f32,
    started_at: Option<std::time::Instant>,
}

fn toggle_anim_map() -> &'static std::sync::Mutex<std::collections::HashMap<isize, ToggleAnimEntry>> {
    static MAP: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<isize, ToggleAnimEntry>>> =
        std::sync::OnceLock::new();
    MAP.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

fn lerp_colorref(a: COLORREF, b: COLORREF, t: f32) -> COLORREF {
    let t = t.clamp(0.0, 1.0);
    let ar = (a.0 & 0xFF) as f32;
    let ag = ((a.0 >> 8) & 0xFF) as f32;
    let ab = ((a.0 >> 16) & 0xFF) as f32;
    let br = (b.0 & 0xFF) as f32;
    let bg = ((b.0 >> 8) & 0xFF) as f32;
    let bb = ((b.0 >> 16) & 0xFF) as f32;
    let r = (ar + (br - ar) * t).round().clamp(0.0, 255.0) as u32;
    let g = (ag + (bg - ag) * t).round().clamp(0.0, 255.0) as u32;
    let bl = (ab + (bb - ab) * t).round().clamp(0.0, 255.0) as u32;
    COLORREF(r | (g << 8) | (bl << 16))
}

unsafe extern "system" fn toggle_switch_subclass_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _subclass_id: usize,
    ref_data: usize,
) -> LRESULT {
    let context_ptr = ref_data as *const DialogContext;
    if !context_ptr.is_null() {
        let context = unsafe { &*context_ptr };
        match message {
            WM_TIMER if wparam.0 == K_TOGGLE_ANIM_TIMER_ID => {
                let key = hwnd.0 as isize;
                let mut stop_timer = true;
                if let Ok(mut map) = toggle_anim_map().lock() {
                    if let Some(entry) = map.get_mut(&key) {
                        if let Some(st) = entry.started_at {
                            if (st.elapsed().as_secs_f32() * 1000.0) < K_TOGGLE_ANIM_DURATION_MS {
                                stop_timer = false;
                            } else {
                                entry.started_at = None;
                                entry.from_pos = entry.to_pos;
                            }
                        }
                    }
                }
                if stop_timer {
                    let _ = KillTimer(hwnd, K_TOGGLE_ANIM_TIMER_ID);
                }
                let _ = InvalidateRect(hwnd, None, BOOL(0));
                return LRESULT(0);
            }
            WM_NCDESTROY => {
                let _ = KillTimer(hwnd, K_TOGGLE_ANIM_TIMER_ID);
                if let Ok(mut map) = toggle_anim_map().lock() {
                    map.remove(&(hwnd.0 as isize));
                }
            }
            windows::Win32::UI::WindowsAndMessaging::WM_PAINT => {
                let mut ps = windows::Win32::Graphics::Gdi::PAINTSTRUCT::default();
                let paint_dc = windows::Win32::Graphics::Gdi::BeginPaint(hwnd, &mut ps);
                if !paint_dc.is_invalid() {
                    let mut rc = RECT::default();
                    let _ = GetClientRect(hwnd, &mut rc);
                    let w = (rc.right - rc.left).max(1);
                    let h = (rc.bottom - rc.top).max(1);

                    // Double-buffer DC to eliminate any flicker during 60 FPS switch animation
                    let mem_dc = CreateCompatibleDC(paint_dc);
                    let mem_bmp = CreateCompatibleBitmap(paint_dc, w, h);
                    let use_mem = !mem_dc.is_invalid() && !mem_bmp.is_invalid();
                    let dc = if use_mem { mem_dc } else { paint_dc };
                    let old_bmp = if use_mem {
                        SelectObject(mem_dc, HGDIOBJ(mem_bmp.0))
                    } else {
                        HGDIOBJ::default()
                    };

                    // Pre-fill button background with parent card surface brush
                    windows::Win32::Graphics::Gdi::FillRect(dc, &rc, context.surface_brush);

                    let checked = SendMessageW(
                        hwnd,
                        windows::Win32::UI::WindowsAndMessaging::BM_GETCHECK,
                        WPARAM(0),
                        LPARAM(0),
                    )
                    .0 as u32
                        == BST_CHECKED.0;
                    let target_pos = if checked { 1.0f32 } else { 0.0f32 };

                    // Compute animated position (0.0 = Off/Left, 1.0 = On/Right) + spring stretch
                    let (pos, mid_stretch) = {
                        let key = hwnd.0 as isize;
                        let mut p = target_pos;
                        let mut stretch = 0.0f32;
                        let mut start_timer = false;
                        if let Ok(mut map) = toggle_anim_map().lock() {
                            let entry = map.entry(key).or_insert(ToggleAnimEntry {
                                last_checked: checked,
                                from_pos: target_pos,
                                to_pos: target_pos,
                                started_at: None,
                            });
                            if entry.last_checked != checked {
                                let cur_p = if let Some(st) = entry.started_at {
                                    let t = ((st.elapsed().as_secs_f32() * 1000.0)
                                        / K_TOGGLE_ANIM_DURATION_MS)
                                        .clamp(0.0, 1.0);
                                    let eased = 1.0 - (1.0 - t).powi(3);
                                    entry.from_pos + (entry.to_pos - entry.from_pos) * eased
                                } else {
                                    entry.to_pos
                                };
                                entry.last_checked = checked;
                                entry.from_pos = cur_p;
                                entry.to_pos = target_pos;
                                entry.started_at = Some(std::time::Instant::now());
                                start_timer = true;
                            }
                            if let Some(st) = entry.started_at {
                                let elapsed_ms = st.elapsed().as_secs_f32() * 1000.0;
                                if elapsed_ms < K_TOGGLE_ANIM_DURATION_MS {
                                    let t = (elapsed_ms / K_TOGGLE_ANIM_DURATION_MS).clamp(0.0, 1.0);
                                    let eased = 1.0 - (1.0 - t).powi(3);
                                    p = entry.from_pos + (entry.to_pos - entry.from_pos) * eased;
                                    stretch = 1.0 - (2.0 * t - 1.0).abs();
                                } else {
                                    entry.started_at = None;
                                    entry.from_pos = entry.to_pos;
                                    p = entry.to_pos;
                                }
                            }
                        }
                        if start_timer {
                            let _ = SetTimer(hwnd, K_TOGGLE_ANIM_TIMER_ID, 15, None);
                        }
                        (p.clamp(0.0, 1.0), stretch.clamp(0.0, 1.0))
                    };

                    let is_dark = context.dark;

                    // 1. Text label on the left (e.g. "開啟" / "關閉" or "On" / "Off")
                    let text_label = if checked {
                        crate::ui::i18n::tf("settings.toggle.on")
                    } else {
                        crate::ui::i18n::tf("settings.toggle.off")
                    };
                    let mut wide_label = to_wide(text_label);

                    let off_text_col = if is_dark {
                        COLORREF(0x009E9E9E)
                    } else {
                        COLORREF(0x00666666)
                    };
                    let on_text_col = if is_dark {
                        COLORREF(0x00FFFFFF)
                    } else {
                        context.colors.text_primary
                    };
                    SetBkMode(dc, TRANSPARENT);
                    SetTextColor(dc, lerp_colorref(off_text_col, on_text_col, pos));
                    let prev_font = SelectObject(dc, HGDIOBJ(context.body_font.0));
                    let mut label_rect = RECT {
                        left: rc.left,
                        top: rc.top,
                        right: (rc.right - px(context, 44)).max(rc.left),
                        bottom: rc.bottom,
                    };
                    draw_text_w(
                        dc,
                        &mut wide_label,
                        &mut label_rect,
                        DRAW_TEXT_FORMAT(
                            windows::Win32::Graphics::Gdi::DT_RIGHT.0
                                | windows::Win32::Graphics::Gdi::DT_VCENTER.0
                                | windows::Win32::Graphics::Gdi::DT_SINGLELINE.0
                                | windows::Win32::Graphics::Gdi::DT_NOPREFIX.0,
                        ),
                    );
                    SelectObject(dc, prev_font);

                    // 2. 40x20 switch track on the right with smooth color interpolation
                    let track_w = px(context, 40);
                    let track_h = px(context, 20);
                    let track_left = rc.right - track_w;
                    let track_top = rc.top + (rc.bottom - rc.top - track_h) / 2;
                    let track_right = rc.right;
                    let track_bottom = track_top + track_h;
                    let radius = track_h / 2;

                    let off_track_bg = if is_dark {
                        COLORREF(0x00202020)
                    } else {
                        COLORREF(0x00F8F8F8)
                    };
                    let on_track_bg = if is_dark {
                        COLORREF(0x00FFCD60) // #60CDFF
                    } else {
                        COLORREF(0x00B85F00) // #005FB8
                    };
                    let off_border_col = if is_dark {
                        COLORREF(0x00757575)
                    } else {
                        COLORREF(0x00888888)
                    };
                    let cur_track_col = lerp_colorref(off_track_bg, on_track_bg, pos);
                    let cur_border_col = lerp_colorref(off_border_col, on_track_bg, pos);

                    let track_brush = CreateSolidBrush(cur_track_col);
                    let track_pen = CreatePen(PS_SOLID, 1, cur_border_col);
                    let old_b = SelectObject(dc, HGDIOBJ(track_brush.0));
                    let old_p = SelectObject(dc, HGDIOBJ(track_pen.0));
                    let _ = RoundRect(
                        dc,
                        track_left,
                        track_top,
                        track_right,
                        track_bottom,
                        radius * 2,
                        radius * 2,
                    );
                    SelectObject(dc, old_b);
                    SelectObject(dc, old_p);
                    let _ = DeleteObject(HGDIOBJ(track_brush.0));
                    let _ = DeleteObject(HGDIOBJ(track_pen.0));

                    // 3. Sliding thumb with spring pill stretch
                    let thumb_diam = px(context, 12);
                    let thumb_pad = px(context, 4);
                    let extra_stretch = (px(context, 4) as f32 * mid_stretch).round() as i32;
                    let thumb_w = thumb_diam + extra_stretch;
                    let travel = (track_w - thumb_pad * 2 - thumb_w).max(0);
                    let thumb_left =
                        track_left + thumb_pad + ((travel as f32) * pos).round() as i32;
                    let thumb_top = track_top + (track_h - thumb_diam) / 2;
                    let thumb_right = thumb_left + thumb_w;
                    let thumb_bottom = thumb_top + thumb_diam;

                    let off_thumb_col = if is_dark {
                        COLORREF(0x00CECECE)
                    } else {
                        COLORREF(0x00555555)
                    };
                    let on_thumb_col = if is_dark {
                        COLORREF(0x00000000)
                    } else {
                        COLORREF(0x00FFFFFF)
                    };
                    let cur_thumb_col = lerp_colorref(off_thumb_col, on_thumb_col, pos);
                    let thumb_brush = CreateSolidBrush(cur_thumb_col);
                    let null_pen = GetStockObject(windows::Win32::Graphics::Gdi::NULL_PEN);
                    let old_tb = SelectObject(dc, HGDIOBJ(thumb_brush.0));
                    let old_tp = SelectObject(dc, null_pen);
                    let _ = RoundRect(
                        dc,
                        thumb_left,
                        thumb_top,
                        thumb_right,
                        thumb_bottom,
                        thumb_diam,
                        thumb_diam,
                    );
                    SelectObject(dc, old_tb);
                    SelectObject(dc, old_tp);
                    let _ = DeleteObject(HGDIOBJ(thumb_brush.0));

                    if use_mem {
                        let _ = BitBlt(paint_dc, 0, 0, w, h, mem_dc, 0, 0, SRCCOPY);
                        SelectObject(mem_dc, old_bmp);
                        let _ = DeleteObject(HGDIOBJ(mem_bmp.0));
                        let _ = DeleteDC(mem_dc);
                    }
                    let _ = windows::Win32::Graphics::Gdi::EndPaint(hwnd, &ps);
                    return LRESULT(0);
                }
            }
            windows::Win32::UI::WindowsAndMessaging::WM_ERASEBKGND => {
                return LRESULT(1);
            }
            _ => {}
        }
    }
    // SAFETY: forwards to the default button procedure.
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

// ---------------------------------------------------------------------------------------------
// Page window (native child host with a vertical scrollbar)
// ---------------------------------------------------------------------------------------------

unsafe extern "system" fn page_wnd_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    crate::ui::ffi_safety::ffi_guard("settings::page_wnd_proc", LRESULT(0), || {
        page_wnd_proc_inner(hwnd, message, wparam, lparam)
    })
}

unsafe fn page_wnd_proc_inner(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let mut context_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut DialogContext;
    if message == WM_NCCREATE {
        // SAFETY: WM_NCCREATE lparam is a live CREATESTRUCTW.
        let create = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
        context_ptr = create.lpCreateParams as *mut DialogContext;
        // SAFETY: stores the context pointer on the new window.
        unsafe {
            crate::ui::ffi_safety::set_window_long_ptr(hwnd, GWLP_USERDATA, context_ptr as isize);
        }
    }
    if context_ptr.is_null() {
        // SAFETY: forwards to the default window procedure.
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    }
    // SAFETY: the pointer is the live context owned by `SettingsDialog::show`.
    let context = unsafe { &mut *context_ptr };
    match message {
        WM_ERASEBKGND => {
            // WM_PAINT double-buffers and paints the full client rect atomically; skipping
            // WM_ERASEBKGND avoids dark-canvas flashing between scroll ticks.
            LRESULT(1)
        }
        WM_PAINT => {
            // SAFETY: BeginPaint/EndPaint and pre-rendered Direct2D framebuffer handles are balanced.
            unsafe {
                let mut paint = windows::Win32::Graphics::Gdi::PAINTSTRUCT::default();
                let screen_dc = windows::Win32::Graphics::Gdi::BeginPaint(hwnd, &mut paint);
                let mut client = RECT::default();
                let _ = GetClientRect(hwnd, &mut client);
                let w = (client.right - client.left).max(1);
                let h = (client.bottom - client.top).max(1);

                let page = context.page_index;
                let scrollbar_dip = if px(context, context.page_content_bottom[page as usize])
                    > px(context, context.layout.page_h)
                {
                    scrollbar_width_dip(context)
                } else {
                    0
                };
                let (_, preset_extra) = if page == PAGE_TRANSFER {
                    transfer_preset_wrap_metrics(context.layout.page_w, scrollbar_dip)
                } else {
                    (false, 0)
                };
                let content_h = px(
                    context,
                    context.page_content_bottom[page as usize] + preset_extra,
                )
                .max(h)
                .min(16384);
                let key = (
                    page,
                    w,
                    content_h,
                    context.dpi,
                    context.dark,
                    context.high_contrast,
                    preset_extra,
                    context.row_cards.len(),
                );
                let need_rebuild = !context.page_fb.valid || context.page_fb.cache_key != key;
                if need_rebuild && context.page_fb.ensure_surface(screen_dc, w, content_h) {
                    let full_rc = RECT {
                        left: 0,
                        top: 0,
                        right: w,
                        bottom: content_h,
                    };
                    let canvas_col = if context.high_contrast {
                        COLORREF(GetSysColor(COLOR_WINDOW))
                    } else if context.dark {
                        to_color_ref(theme::dark::K_CANVAS)
                    } else {
                        to_color_ref(theme::K_CANVAS)
                    };
                    let surface_col = if context.high_contrast {
                        COLORREF(GetSysColor(COLOR_WINDOW))
                    } else if context.dark {
                        to_color_ref(theme::dark::K_SURFACE)
                    } else {
                        to_color_ref(theme::K_SURFACE)
                    };
                    let card_right = (w - px(context, K_PAGE_PADDING_DIP))
                        .max(px(context, K_PAGE_PADDING_DIP + 80));
                    let pad_left = px(context, K_PAGE_PADDING_DIP);
                    let radius = px(context, 6) as f32;
                    let stroke_w = px(context, 1).max(1) as f32;

                    // Pre-render canvas + all anti-aliased Direct2D rounded cards once into the
                    // persistent offscreen 32bpp BGRA framebuffer.
                    let mut d2d_ok = false;
                    let mem_dc = context.page_fb.mem_dc;
                    let dpi_i = context.dpi.max(96) as i32;
                    let to_px = |dip_v: i32| -> f32 { ((dip_v * dpi_i + 48) / 96) as f32 };
                    let preset_top_dip = context.preset_card_top_dip;
                    let border_col = context.colors.border;
                    if let Some(d2d_rt) = context.page_fb.ensure_d2d().cloned() {
                        if d2d_rt.BindDC(mem_dc, &full_rc).is_ok() {
                            d2d_rt.BeginDraw();
                            let c_canvas = colorref_to_d2d(canvas_col);
                            d2d_rt.Clear(Some(&c_canvas));
                            let c_surface = colorref_to_d2d(surface_col);
                            let c_border = colorref_to_d2d(border_col);
                            if let (Ok(fill_br), Ok(border_br)) = (
                                d2d_rt.CreateSolidColorBrush(&c_surface, None),
                                d2d_rt.CreateSolidColorBrush(&c_border, None),
                            ) {
                                for (card_page, top_dip, height_dip) in &context.row_cards {
                                    if *card_page != page {
                                        continue;
                                    }
                                    let (mut adj_top, mut adj_h) = (*top_dip, *height_dip);
                                    if page == PAGE_TRANSFER && preset_extra > 0 {
                                        if *top_dip == preset_top_dip {
                                            adj_h += preset_extra;
                                        } else if *top_dip > preset_top_dip {
                                            adj_top += preset_extra;
                                        }
                                    }
                                    let top_px = to_px(adj_top);
                                    let bot_px = to_px(adj_top + adj_h);
                                    if bot_px <= top_px {
                                        continue;
                                    }
                                    let rr = windows::Win32::Graphics::Direct2D::D2D1_ROUNDED_RECT {
                                        rect: windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F {
                                            left: pad_left as f32 + 0.5,
                                            top: top_px + 0.5,
                                            right: card_right as f32 - 0.5,
                                            bottom: bot_px - 0.5,
                                        },
                                        radiusX: radius,
                                        radiusY: radius,
                                    };
                                    d2d_rt.FillRoundedRectangle(&rr, &fill_br);
                                    d2d_rt.DrawRoundedRectangle(&rr, &border_br, stroke_w, None);
                                }
                            }
                            d2d_ok = d2d_rt.EndDraw(None, None).is_ok();
                        }
                    }
                    if !d2d_ok {
                        windows::Win32::Graphics::Gdi::FillRect(mem_dc, &full_rc, context.canvas_brush);
                        for (card_page, top_dip, height_dip) in &context.row_cards {
                            if *card_page != page {
                                continue;
                            }
                            let (mut adj_top, mut adj_h) = (*top_dip, *height_dip);
                            if page == PAGE_TRANSFER && preset_extra > 0 {
                                if *top_dip == context.preset_card_top_dip {
                                    adj_h += preset_extra;
                                } else if *top_dip > context.preset_card_top_dip {
                                    adj_top += preset_extra;
                                }
                            }
                            let card = RECT {
                                left: pad_left,
                                top: px(context, adj_top),
                                right: card_right,
                                bottom: px(context, adj_top + adj_h),
                            };
                            if card.bottom > card.top {
                                paint_rounded_card(
                                    mem_dc,
                                    &card,
                                    px(context, 6),
                                    px(context, 1),
                                    context.surface_brush,
                                    context.colors.border,
                                );
                            }
                        }
                    }
                    // Paint page heading at scroll = 0 once into the pre-rendered full-page framebuffer.
                    let saved_scroll = context.scroll_px;
                    context.scroll_px = 0;
                    paint_page_heading(context, mem_dc);
                    context.scroll_px = saved_scroll;

                    context.page_fb.cache_key = key;
                    context.page_fb.valid = true;
                }

                if context.page_fb.valid && !context.page_fb.mem_dc.is_invalid() {
                    let src_y = context.scroll_px.clamp(0, (context.page_fb.height - h).max(0));
                    let _ = BitBlt(screen_dc, 0, 0, w, h, context.page_fb.mem_dc, 0, src_y, SRCCOPY);
                } else {
                    windows::Win32::Graphics::Gdi::FillRect(screen_dc, &client, context.canvas_brush);
                }
                let _ = windows::Win32::Graphics::Gdi::EndPaint(hwnd, &paint);
            }
            LRESULT(0)
        }
        WM_CTLCOLORSTATIC => {
            let dc = HDC(wparam.0 as *mut core::ffi::c_void);
            let child = HWND(lparam.0 as *mut core::ffi::c_void);
            // Section headers sit on the canvas; row labels sit inside their row card.
            let on_canvas = is_section_control(context, child);
            // SAFETY: the DC is live for the message; colors and brushes are context-owned.
            unsafe {
                SetBkColor(
                    dc,
                    if context.high_contrast {
                        COLORREF(GetSysColor(COLOR_WINDOW))
                    } else if on_canvas {
                        if context.dark {
                            to_color_ref(theme::dark::K_CANVAS)
                        } else {
                            to_color_ref(theme::K_CANVAS)
                        }
                    } else if context.dark {
                        to_color_ref(theme::dark::K_SURFACE)
                    } else {
                        to_color_ref(theme::K_SURFACE)
                    },
                );
                SetTextColor(
                    dc,
                    if child == context.shell_status || is_subtitle_control(context, child) {
                        context.colors.text_secondary
                    } else {
                        context.colors.text_primary
                    },
                );
            }
            LRESULT(if on_canvas {
                context.canvas_brush.0 as isize
            } else {
                context.surface_brush.0 as isize
            })
        }
        WM_CTLCOLOREDIT => {
            let dc = HDC(wparam.0 as *mut core::ffi::c_void);
            // SAFETY: the DC is live for the message.
            unsafe {
                SetBkColor(
                    dc,
                    if context.high_contrast {
                        COLORREF(GetSysColor(COLOR_WINDOW))
                    } else if context.dark {
                        to_color_ref(theme::dark::K_SURFACE)
                    } else {
                        to_color_ref(theme::K_SURFACE)
                    },
                );
                SetTextColor(dc, context.colors.text_primary);
            }
            LRESULT(context.surface_brush.0 as isize)
        }
        WM_CTLCOLORBTN | WM_CTLCOLORLISTBOX => {
            let dc = HDC(wparam.0 as *mut core::ffi::c_void);
            // SAFETY: the DC is live for the message.
            unsafe {
                SetBkColor(
                    dc,
                    if context.high_contrast {
                        COLORREF(GetSysColor(COLOR_WINDOW))
                    } else if context.dark {
                        to_color_ref(theme::dark::K_SURFACE)
                    } else {
                        to_color_ref(theme::K_SURFACE)
                    },
                );
                SetTextColor(dc, context.colors.text_primary);
            }
            LRESULT(context.surface_brush.0 as isize)
        }
        crate::ui::dark_controls::WM_MEASURE_ITEM => {
            // Owner-drawn combos created on the page ask the page for their item height; the
            // dialog owns the DPI-scaled metrics, so forward like WM_DRAWITEM does.
            // SAFETY: the parent dialog is live for the duration of the message.
            unsafe {
                if let Ok(parent) = GetParent(hwnd) {
                    return SendMessageW(
                        parent,
                        crate::ui::dark_controls::WM_MEASURE_ITEM,
                        wparam,
                        lparam,
                    );
                }
            }
            LRESULT(0)
        }
        WM_DRAWITEM => {
            // Forward owner-drawn button messages to the parent dialog
            unsafe {
                if let Ok(parent) = GetParent(hwnd) {
                    return SendMessageW(parent, WM_DRAWITEM, wparam, lparam);
                }
            }
            LRESULT(0)
        }
        WM_NOTIFY => {
            // Forward DateTimePicker / common control notifications from page children to the dialog.
            unsafe {
                if let Ok(parent) = GetParent(hwnd) {
                    return SendMessageW(parent, WM_NOTIFY, wparam, lparam);
                }
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            // Page children report to the page; forward to the dialog that owns the model.
            // SAFETY: the parent dialog is live.
            unsafe {
                if let Ok(parent) = GetParent(hwnd) {
                    let _ = SendMessageW(parent, WM_COMMAND, wparam, lparam);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            close_open_combos(context);
            unsafe {
                let _ = SetFocus(hwnd);
            }
            LRESULT(0)
        }
        WM_VSCROLL => {
            let mut info = SCROLLINFO::default();
            info.cbSize = size_of::<SCROLLINFO>() as u32;
            info.fMask = SIF_ALL;
            // SAFETY: the page window is live; SCROLLINFO is an out-parameter.
            unsafe {
                let _ = GetScrollInfo(hwnd, SB_VERT, &mut info);
            }
            let mut position = context.scroll_px;
            let command = loword(wparam.0) as i32;
            if command == SB_LINEUP.0 {
                position -= px(context, K_SCROLL_LINE_DIP);
            } else if command == SB_LINEDOWN.0 {
                position += px(context, K_SCROLL_LINE_DIP);
            } else if command == SB_PAGEUP.0 {
                position -= info.nPage as i32;
            } else if command == SB_PAGEDOWN.0 {
                position += info.nPage as i32;
            } else if command == SB_THUMBPOSITION.0 || command == SB_THUMBTRACK.0 {
                position = info.nTrackPos;
            } else if command == SB_TOP.0 {
                position = 0;
            } else if command == SB_BOTTOM.0 {
                position = (info.nMax - info.nPage as i32 + 1).max(0);
            }
            scroll_page(context, position);
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = hiword(wparam.0) as i16 as i32;
            let step_px = -(delta as f32 / 120.0) * px(context, 110) as f32;
            scroll_page_smooth_delta(context, step_px);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == K_SCROLL_ANIM_TIMER_ID => {
            let now = std::time::Instant::now();
            let dt = context
                .scroll_last_tick
                .map(|prev| (now - prev).as_secs_f32().clamp(0.004, 0.05))
                .unwrap_or(0.016);
            context.scroll_last_tick = Some(now);
            let diff = context.scroll_target_px - context.scroll_current_px;
            if diff.abs() <= 0.6 {
                context.scroll_current_px = context.scroll_target_px;
                apply_scroll_px_now(context, context.scroll_target_px.round() as i32);
                stop_scroll_anim(context);
            } else {
                let alpha = 1.0 - (-18.0 * dt).exp();
                context.scroll_current_px += diff * alpha;
                apply_scroll_px_now(context, context.scroll_current_px.round() as i32);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

// ---------------------------------------------------------------------------------------------
// Dialog window
// ---------------------------------------------------------------------------------------------

fn handle_dialog_min_max(context: &DialogContext, info: &mut MINMAXINFO) {
    let work = get_work_area_px(if context.owner.is_invalid() {
        context.hwnd
    } else {
        context.owner
    });
    let work_width_dip = dip(context, work.right - work.left);
    let work_height_dip = dip(context, work.bottom - work.top);
    let min_client_w = px(context, work_width_dip.min(540).max(1));
    let min_client_h = px(context, work_height_dip.min(360).max(1));
    let mut window = RECT {
        left: 0,
        top: 0,
        right: min_client_w,
        bottom: min_client_h,
    };
    // SAFETY: the dialog is live; the style queries only read.
    unsafe {
        let style = windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(GetWindowLongW(
            context.hwnd,
            GWL_STYLE,
        ) as u32);
        let ex_style = windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE(GetWindowLongW(
            context.hwnd,
            GWL_EXSTYLE,
        ) as u32);
        let _ = AdjustWindowRectEx(&mut window, style, false, ex_style);
    }
    info.ptMinTrackSize.x = window.right - window.left;
    info.ptMinTrackSize.y = window.bottom - window.top;
}

fn handle_dpi_changed(context: &mut DialogContext, new_dpi: u32, suggested: &RECT) {
    if new_dpi == 0 {
        return;
    }
    context.dpi = new_dpi;
    context.scroll_px = 0;
    create_fonts(context);
    apply_fonts(context);
    let mut width = suggested.right - suggested.left;
    let mut height = suggested.bottom - suggested.top;
    let work = get_work_area_px(if context.owner.is_invalid() {
        context.hwnd
    } else {
        context.owner
    });
    width = width.min(work.right - work.left);
    height = height.min(work.bottom - work.top);
    let mut minimum = MINMAXINFO::default();
    handle_dialog_min_max(context, &mut minimum);
    width = width.max(minimum.ptMinTrackSize.x);
    height = height.max(minimum.ptMinTrackSize.y);
    let left = suggested
        .left
        .clamp(work.left, (work.right - width).max(work.left));
    let top = suggested
        .top
        .clamp(work.top, (work.bottom - height).max(work.top));
    // SAFETY: the dialog is live; the new geometry is in screen pixels.
    unsafe {
        let _ = SetWindowPos(
            context.hwnd,
            None,
            left,
            top,
            width,
            height,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
    relayout(context);
}

unsafe extern "system" fn settings_wnd_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    crate::ui::ffi_safety::ffi_guard("settings::settings_wnd_proc", LRESULT(0), || {
        settings_wnd_proc_inner(hwnd, message, wparam, lparam)
    })
}

unsafe fn settings_wnd_proc_inner(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let mut context_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut DialogContext;
    if message == WM_NCCREATE {
        // SAFETY: WM_NCCREATE lparam is a live CREATESTRUCTW.
        let create = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
        context_ptr = create.lpCreateParams as *mut DialogContext;
        // SAFETY: stores the context pointer on the new window.
        unsafe {
            crate::ui::ffi_safety::set_window_long_ptr(hwnd, GWLP_USERDATA, context_ptr as isize);
        }
        if !context_ptr.is_null() {
            // SAFETY: the context is live for the whole modal loop.
            unsafe {
                (*context_ptr).hwnd = hwnd;
            }
        }
    }
    if context_ptr.is_null() {
        // SAFETY: forwards to the default window procedure.
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    }
    // SAFETY: the pointer is the live context owned by `SettingsDialog::show`.
    let context = unsafe { &mut *context_ptr };
    match message {
        WM_GETOBJECT => {
            // SAFETY: the caller passes the live WM_GETOBJECT parameters.
            if let Some(result) =
                unsafe { crate::ui::accessibility::dialog_wm_getobject(hwnd, wparam, lparam) }
            {
                return result;
            }
            // SAFETY: forwards any other object id to the default handler.
            unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
        }
        WM_ERASEBKGND => {
            let mut client = RECT::default();
            // SAFETY: the dialog is live; the DC comes from the message.
            unsafe {
                let _ = GetClientRect(hwnd, &mut client);
                windows::Win32::Graphics::Gdi::FillRect(
                    HDC(wparam.0 as *mut core::ffi::c_void),
                    &client,
                    context.canvas_brush,
                );
            }
            LRESULT(1)
        }
        WM_PAINT => {

            // SAFETY: BeginPaint/EndPaint are balanced; the DC is only used inside.
            unsafe {
                let mut paint = windows::Win32::Graphics::Gdi::PAINTSTRUCT::default();
                let dc = windows::Win32::Graphics::Gdi::BeginPaint(hwnd, &mut paint);
                let mut client = RECT::default();
                let _ = GetClientRect(hwnd, &mut client);
                windows::Win32::Graphics::Gdi::FillRect(dc, &client, context.canvas_brush);
                // Nav column title block ("Settings" + subtitle), matching the design's
                // sidebar header above the item list.
                {
                    let layout = context.layout;
                    let nav_header_extra = if context.is_embedded {
                        24 + K_PAGE_PADDING_DIP
                    } else {
                        0
                    };
                    let nav_header_h =
                        (K_NAV_HEADER_HEIGHT_DIP + nav_header_extra + 16).min((layout.nav_h / 2).max(0));
                    let left = px(context, layout.nav_x);
                    let right = px(context, layout.nav_x + layout.nav_w);
                    let top = px(context, layout.nav_y + nav_header_extra);
                    // SAFETY: the DC and fonts are live for the message.
                    {
                        if context.is_embedded {
                            let back_rc = embedded_back_rect_px(context);
                            if context.back_hovered {
                                paint_rounded_card(
                                    dc,
                                    &back_rc,
                                    px(context, 6),
                                    px(context, 1),
                                    context.surface_brush,
                                    context.colors.border,
                                );
                            }
                            SetBkMode(dc, TRANSPARENT);
                            SetTextColor(dc, context.colors.text_primary);
                            let mut back_wide =
                                to_wide(&format!("\u{2190} {}", crate::ui::i18n::tf("settings.back")));
                            let mut text_rc = RECT {
                                left: back_rc.left + px(context, 8),
                                top: back_rc.top,
                                right: back_rc.right - px(context, 4),
                                bottom: back_rc.bottom,
                            };
                            let previous = SelectObject(dc, HGDIOBJ(context.body_font.0));
                            draw_text_w(
                                dc,
                                &mut back_wide,
                                &mut text_rc,
                                DRAW_TEXT_FORMAT(
                                    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0,
                                ),
                            );
                            SelectObject(dc, previous);
                        }
                        SetBkMode(dc, TRANSPARENT);
                        SetTextColor(dc, context.colors.text_primary);
                        let mut wide = to_wide(crate::ui::i18n::tf("fluent.nav.settings"));
                        let mut rect = RECT {
                            left,
                            top,
                            right,
                            bottom: top + px(context, 34),
                        };
                        let previous = SelectObject(dc, HGDIOBJ(context.title_font.0));
                        draw_text_w(
                            dc,
                            &mut wide,
                            &mut rect,
                            DRAW_TEXT_FORMAT(
                                DT_LEFT.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0 | DT_END_ELLIPSIS.0,
                            ),
                        );
                        SelectObject(dc, previous);
                        SetTextColor(dc, context.colors.text_secondary);
                        let mut wide = to_wide(crate::ui::i18n::tf("settings.nav.subtitle"));
                        let mut rect = RECT {
                            left,
                            top: rect.bottom + px(context, 2),
                            right,
                            bottom: px(context, layout.nav_y) + px(context, nav_header_h),
                        };
                        let previous = SelectObject(dc, HGDIOBJ(context.caption_font.0));
                        draw_text_w(
                            dc,
                            &mut wide,
                            &mut rect,
                            DRAW_TEXT_FORMAT(
                                DT_LEFT.0 | DT_WORDBREAK.0 | DT_NOPREFIX.0 | DT_END_ELLIPSIS.0,
                            ),
                        );
                        SelectObject(dc, previous);
                    }
                }
                // Footer chrome: clean 1px border line separating content from the pinned footer row.
                let layout = context.layout;
                if layout.footer_h > 0 {
                    let sep = RECT {
                        left: px(context, layout.pad),
                        top: px(context, layout.footer_y - 6),
                        right: px(context, layout.width_dip - layout.pad),
                        bottom: px(context, layout.footer_y - 5),
                    };
                    FillRect(dc, &sep, context.border_brush);
                    if context.saved_pill_visible && layout.pill_w > 0 {
                        let pill_rc = RECT {
                            left: px(context, layout.pill_x),
                            top: px(context, layout.footer_y + 3),
                            right: px(context, layout.pill_x + layout.pill_w),
                            bottom: px(context, layout.footer_y + layout.footer_h - 3),
                        };
                        paint_rounded_card(
                            dc,
                            &pill_rc,
                            px(context, 12),
                            px(context, 1),
                            context.surface_brush,
                            context.colors.border,
                        );
                        let dot_color = if context.dark {
                            COLORREF(0x006CCB5F)
                        } else {
                            COLORREF(0x00107C10)
                        };
                        let dot_brush = CreateSolidBrush(dot_color);
                        let null_pen = GetStockObject(NULL_PEN);
                        let prev_b = SelectObject(dc, HGDIOBJ(dot_brush.0));
                        let prev_p = SelectObject(dc, null_pen);
                        let cy = (pill_rc.top + pill_rc.bottom) / 2;
                        let r = px(context, 3).max(2);
                        let dx = pill_rc.left + px(context, 12);
                        let _ = Ellipse(dc, dx - r, cy - r, dx + r, cy + r);
                        SelectObject(dc, prev_b);
                        SelectObject(dc, prev_p);
                        if !dot_brush.is_invalid() {
                            let _ = DeleteObject(HGDIOBJ(dot_brush.0));
                        }
                        SetBkMode(dc, TRANSPARENT);
                        SetTextColor(dc, context.colors.text_secondary);
                        let mut text_rc = RECT {
                            left: dx + r + px(context, 6),
                            top: pill_rc.top,
                            right: pill_rc.right - px(context, 8),
                            bottom: pill_rc.bottom,
                        };
                        let mut wide = to_wide(crate::ui::i18n::tf("settings.auto_saved_pill"));
                        let prev_f = SelectObject(dc, HGDIOBJ(context.caption_font.0));
                        draw_text_w(
                            dc,
                            &mut wide,
                            &mut text_rc,
                            DRAW_TEXT_FORMAT(
                                DT_LEFT.0
                                    | DT_VCENTER.0
                                    | DT_SINGLELINE.0
                                    | DT_END_ELLIPSIS.0
                                    | DT_NOPREFIX.0,
                            ),
                        );
                        SelectObject(dc, prev_f);
                    }
                }
                let _ = windows::Win32::Graphics::Gdi::EndPaint(hwnd, &paint);
            }
            LRESULT(0)
        }
        WM_CTLCOLORSTATIC => {
            let dc = HDC(wparam.0 as *mut core::ffi::c_void);
            let child = HWND(lparam.0 as *mut core::ffi::c_void);
            let on_error_label = child == context.error_label;
            let label_text = if on_error_label {
                get_window_text(child)
            } else {
                String::new()
            };
            let is_auto_save = on_error_label && label_text == crate::ui::i18n::tf("settings.auto_save");
            let has_error_text = on_error_label && !label_text.trim().is_empty() && !is_auto_save;
            // SAFETY: the DC is live for the message.
            unsafe {
                SetBkColor(
                    dc,
                    if context.high_contrast {
                        COLORREF(GetSysColor(COLOR_WINDOW))
                    } else if has_error_text {
                        if context.dark {
                            to_color_ref(theme::dark::K_SURFACE)
                        } else {
                            to_color_ref(theme::K_SURFACE)
                        }
                    } else if context.dark {
                        to_color_ref(theme::dark::K_CANVAS)
                    } else {
                        to_color_ref(theme::K_CANVAS)
                    },
                );
                SetTextColor(
                    dc,
                    if on_error_label {
                        if is_auto_save {
                            if context.dark {
                                COLORREF(0x009E9E9E)
                            } else {
                                COLORREF(0x00666666)
                            }
                        } else {
                            context.colors.danger
                        }
                    } else {
                        context.colors.text_primary
                    },
                );
            }
            LRESULT(if has_error_text {
                context.surface_brush.0 as isize
            } else {
                context.canvas_brush.0 as isize
            })
        }
        WM_CTLCOLORLISTBOX => {
            let dc = HDC(wparam.0 as *mut core::ffi::c_void);
            // SAFETY: the DC is live for the message.
            unsafe {
                SetBkColor(
                    dc,
                    if context.high_contrast {
                        COLORREF(GetSysColor(COLOR_WINDOW))
                    } else if context.dark {
                        to_color_ref(theme::dark::K_CANVAS)
                    } else {
                        to_color_ref(theme::K_CANVAS)
                    },
                );
            }
            LRESULT(context.canvas_brush.0 as isize)
        }
        WM_CTLCOLORBTN => {
            let dc = HDC(wparam.0 as *mut core::ffi::c_void);
            // SAFETY: the DC is live for the message.
            unsafe {
                SetBkColor(
                    dc,
                    if context.high_contrast {
                        COLORREF(GetSysColor(COLOR_WINDOW))
                    } else if context.dark {
                        to_color_ref(theme::dark::K_CANVAS)
                    } else {
                        to_color_ref(theme::K_CANVAS)
                    },
                );
            }
            LRESULT(context.canvas_brush.0 as isize)
        }
        crate::ui::dark_controls::WM_MEASURE_ITEM => {
            // SAFETY: WM_MEASUREITEM lparam is a live MEASUREITEMSTRUCT for this message.
            let measure = unsafe {
                &mut *(lparam.0 as *mut windows::Win32::UI::Controls::MEASUREITEMSTRUCT)
            };
            if measure.CtlID == ID_DRIVE_LIST as u32 {
                measure.itemHeight = px(context, 48) as u32;
                return LRESULT(1);
            }
            if measure.CtlType.0 == crate::ui::dark_controls::ODT_COMBOBOX_TYPE {
                measure.itemHeight = px(context, 28) as u32;
                return LRESULT(1);
            }
            LRESULT(0)
        }
        WM_DRAWITEM => {
            // SAFETY: WM_DRAWITEM lparam is a live DRAWITEMSTRUCT for the duration of the message.
            let item = unsafe { &*(lparam.0 as *const DRAWITEMSTRUCT) };
            if item.hwndItem == context.nav {
                draw_nav_item(context, item);
                return LRESULT(1);
            }
            if item.hwndItem == context.drive_list {
                draw_drive_card_item(context, item);
                return LRESULT(1);
            }
            // Owner-drawn ComboBox items (and the closed field) use the palette.
            let combo_colors = crate::ui::dark_controls::DarkControlColors {
                sunken_brush: context.sunken_brush,
                selection_brush: context.accent_brush,
                text: context.colors.text_primary,
                text_disabled: context.colors.text_secondary,
                selection_text: to_color_ref(if context.dark {
                    theme::dark::K_TEXT_ON_ACCENT
                } else {
                    theme::K_TEXT_ON_ACCENT
                }),
            };
            // SAFETY: `item` is the live DRAWITEMSTRUCT for this message.
            if unsafe {
                crate::ui::dark_controls::draw_combo_item(
                    item,
                    &combo_colors,
                    context.body_font,
                )
            } {
                return LRESULT(1);
            }
            // Draw Fluent styled buttons (footer buttons and page action buttons)
            let text = get_window_text(item.hwndItem);
            if item.hwndItem == context.preset_custom_badge {
                let is_custom = context.active_preset
                    == crate::platform::settings::TransferPreset::Custom;
                unsafe {
                    FillRect(item.hDC, &item.rcItem, context.surface_brush);
                }
                let badge_bg = if context.dark {
                    if is_custom { COLORREF(0x0052_3A18) } else { COLORREF(0x0024_2424) }
                } else if is_custom {
                    COLORREF(0x00FA_EEE0)
                } else {
                    COLORREF(0x00ED_EDED)
                };
                let badge_border = if is_custom {
                    context.colors.accent
                } else {
                    context.colors.border
                };
                let badge_brush = unsafe { CreateSolidBrush(badge_bg) };
                paint_rounded_card(
                    item.hDC,
                    &item.rcItem,
                    px(context, 4),
                    px(context, 1),
                    badge_brush,
                    badge_border,
                );
                if !badge_brush.is_invalid() {
                    unsafe {
                        let _ = DeleteObject(HGDIOBJ(badge_brush.0));
                    }
                }
                let badge_text = if is_custom {
                    format!("\u{25CF} {text}")
                } else {
                    text
                };
                let mut wide = to_wide(&badge_text);
                let mut trc = item.rcItem;
                unsafe {
                    SetBkMode(item.hDC, TRANSPARENT);
                    SetTextColor(
                        item.hDC,
                        if is_custom {
                            context.colors.accent
                        } else {
                            context.colors.text_secondary
                        },
                    );
                    let prev = SelectObject(item.hDC, HGDIOBJ(context.caption_font.0));
                    draw_text_w(
                        item.hDC,
                        &mut wide,
                        &mut trc,
                        DRAW_TEXT_FORMAT(
                            DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0,
                        ),
                    );
                    SelectObject(item.hDC, prev);
                }
                return LRESULT(1);
            }
            let is_accent = context.is_active_preset_button(item.hwndItem);
            let is_pressed = (item.itemState.0 & 0x0001) != 0;
            let is_disabled = (item.itemState.0 & 0x0004) != 0;
            let font = context.body_font;

            // Pre-fill button background with matching brush so rounded corners don't have artifacts
            let is_footer = item.hwndItem == context.restore_button;
            let bg = if is_footer {
                context.canvas_brush
            } else {
                context.surface_brush
            };
            unsafe {
                FillRect(item.hDC, &item.rcItem, bg);
            }

            draw_fluent_button(
                item.hDC,
                &item.rcItem,
                &text,
                is_accent,
                is_pressed,
                is_disabled,
                context.dark,
                font,
            );
            LRESULT(1)
        }
        WM_NOTIFY => {
            // SAFETY: WM_NOTIFY lparam is a live NMHDR for the duration of the message.
            let header = unsafe { &*(lparam.0 as *const NMHDR) };
            if header.code == TTN_GETDISPINFOW {
                // SAFETY: the tooltip notification carries an NMTTDISPINFOW at the same address.
                let display = unsafe { &mut *(lparam.0 as *mut NMTTDISPINFOW) };
                let tool = HWND(display.hdr.idFrom as usize as *mut core::ffi::c_void);
                context.tooltip_buffer = get_window_text(tool);
                // Keep the UTF-16 copy alive in the context (replaced per hover, freed on drop).
                context.tooltip_wide = to_wide(&context.tooltip_buffer);
                display.lpszText = PWSTR(context.tooltip_wide.as_ptr() as *mut u16);
                display.hinst = HINSTANCE::default();
                return LRESULT(0);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            if context.is_embedded {
                let pt = POINT {
                    x: loword_signed(lparam.0),
                    y: hiword_signed(lparam.0),
                };
                let back_rc = embedded_back_rect_px(context);
                if pt.x >= back_rc.left
                    && pt.x < back_rc.right
                    && pt.y >= back_rc.top
                    && pt.y < back_rc.bottom
                {
                    handle_command(context, IDCANCEL.0);
                    return LRESULT(0);
                }
                if !context.owner.is_invalid() && pt.y < px(context, context.layout.nav_y + 24) {
                    let mut screen_pt = pt;
                    unsafe {
                        let _ = windows::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut screen_pt);
                        let _ = windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
                        let packed = ((screen_pt.y as u16 as usize) << 16)
                            | (screen_pt.x as u16 as usize);
                        let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                            context.owner,
                            windows::Win32::UI::WindowsAndMessaging::WM_NCLBUTTONDOWN,
                            WPARAM(windows::Win32::UI::WindowsAndMessaging::HTCAPTION as usize),
                            LPARAM(packed as isize),
                        );
                    }
                    return LRESULT(0);
                }
            }
            close_open_combos(context);
            unsafe {
                let _ = SetFocus(hwnd);
                DefWindowProcW(hwnd, message, wparam, lparam)
            }
        }
        WM_MOUSEMOVE => {
            if context.is_embedded {
                let pt = POINT {
                    x: loword_signed(lparam.0),
                    y: hiword_signed(lparam.0),
                };
                let back_rc = embedded_back_rect_px(context);
                let over = pt.x >= back_rc.left
                    && pt.x < back_rc.right
                    && pt.y >= back_rc.top
                    && pt.y < back_rc.bottom;
                if over != context.back_hovered {
                    context.back_hovered = over;
                    unsafe {
                        let _ = InvalidateRect(hwnd, Some(&back_rc), BOOL(1));
                    }
                }
            }
            unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
        }
        WM_WEBHOOK_TEST_RESULT => {
            if lparam.0 != 0 {
                // SAFETY: the worker posted a Box<String> and transfers ownership exactly once.
                let message = *unsafe { Box::from_raw(lparam.0 as *mut String) };
                crate::ui::fluent_dialog::show_message(
                    hwnd,
                    t("settings.auto.webhook_test"),
                    &message,
                );
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = loword(wparam.0) as i32;
            let notification = hiword(wparam.0) as u32;
            if id == ID_NAV && notification == LBN_SELCHANGE {
                // SAFETY: the listbox is live.
                let selection =
                    unsafe { SendMessageW(context.nav, LB_GETCURSEL, WPARAM(0), LPARAM(0)).0 };
                if selection != LB_ERR as isize {
                    switch_page(context, selection as i32);
                }
                return LRESULT(0);
            }
            if id == ID_POLICY && notification == CBN_SELCHANGE {
                context.policy_touched = true;
            }
            if id == ID_LANGUAGE && notification == CBN_SELCHANGE {
                let _ = commit_autosave_now(context);
                return LRESULT(0);
            }
            if id == ID_RENDER_MODE && notification == CBN_SELCHANGE && !context.suppress_autosave {
                let _ = commit_autosave_now(context);
                update_settings_hud_overlay(context);
                return LRESULT(0);
            }
            if notification == EN_CHANGE {
                clear_error(context);
                if !context.suppress_autosave {
                    schedule_autosave(context);
                }
                return LRESULT(0);
            }
            if notification == CBN_SELCHANGE || notification == CBN_EDITCHANGE_CODE {
                if id != ID_NAV && id != ID_DRIVE_LIST && !context.suppress_autosave {
                    clear_error(context);
                    schedule_autosave(context);
                }
                return LRESULT(0);
            }
            if notification == 0 {
                handle_command(context, id);
                if id == ID_DEVELOPER_MODE {
                    update_settings_hud_overlay(context);
                }
                if matches!(
                    id,
                    ID_SHELL_SUB_MENU
                        | ID_SHELL_NO_TOP_WIN11
                        | ID_SHELL_RC_COPY
                        | ID_SHELL_RC_DELETE
                        | ID_SHELL_RC_PASTE
                        | ID_SHELL_DD_COPY
                        | ID_SHELL_DD_MOVE
                        | ID_SHELL_DD_SUB_MENU
                        | ID_SHELL_HOOK_DEFAULT_DD
                        | ID_SHELL_DD_CONFIRM_EVERY_TIME
                        | ID_SHELL_NO_CONFIRM_OPS
                        | ID_SHELL_MOVE_NO_OVERWRITE
                        | ID_SHELL_RUN_IN_TASKTRAY
                        | ID_SHELL_AUTO_CLOSE
                        | ID_SHELL_NO_CONFIRM_DEL
                        | ID_SHELL_ELEVATE
                ) && is_checked(context.shell_enable)
                    && !context.suppress_autosave
                {
                    if let Ok(settings) = read_controls(context) {
                        let _ = ShellIntegration::install_with_settings(&settings);
                        update_shell_status(context);
                    }
                }
                if command_target(id) == CommandTarget::None
                    && (1000..2000).contains(&id)
                    && !context.suppress_autosave
                {
                    schedule_autosave(context);
                }
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == K_AUTOSAVE_TIMER_ID {
                let _ = commit_autosave_now(context);
                return LRESULT(0);
            }
            if wparam.0 == K_SAVED_PILL_TIMER_ID {
                unsafe {
                    let _ = KillTimer(hwnd, K_SAVED_PILL_TIMER_ID);
                }
                context.saved_pill_visible = false;
                invalidate_footer_pill(context);
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
        }
        WM_KEYDOWN => {
            if wparam.0 as u32 == VK_RETURN.0 as u32 {
                if !activate_focused_push_button(hwnd) {
                    handle_command(context, IDOK.0);
                }
                return LRESULT(0);
            }
            if wparam.0 as u32 == VK_ESCAPE.0 as u32 {
                handle_command(context, IDCANCEL.0);
                return LRESULT(0);
            }
            // SAFETY: forwards to the default window procedure.
            unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
        }
        WM_GETMINMAXINFO => {
            // SAFETY: WM_GETMINMAXINFO lparam is a live MINMAXINFO.
            let info = unsafe { &mut *(lparam.0 as *mut MINMAXINFO) };
            handle_dialog_min_max(context, info);
            LRESULT(0)
        }
        WM_SIZE => {
            relayout(context);
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let new_dpi = hiword(wparam.0) as u32;
            // SAFETY: WM_DPICHANGED lparam is a live suggested RECT.
            let suggested = unsafe { &*(lparam.0 as *const RECT) };
            handle_dpi_changed(context, new_dpi, suggested);
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            let was_high_contrast = context.high_contrast;
            rebuild_brushes(context);
            if was_high_contrast != context.high_contrast {
                // SAFETY: the dialog is live; the redraw flags only affect this window tree.
                unsafe {
                    let _ = RedrawWindow(
                        hwnd,
                        None,
                        None,
                        RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN,
                    );
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            if context.autosave_pending {
                let _ = commit_autosave_now(context);
            }
            // SAFETY: the dialog is live; destroying it ends the modal loop.
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            context.done = true;
            LRESULT(0)
        }
        WM_NCDESTROY => {
            let is_embedded = context.is_embedded;
            let _ = context; // end `&mut DialogContext` borrow before `Box::from_raw` / `DefWindowProcW`
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            }
            let result = unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
            if is_embedded {
                let _ = unsafe { Box::from_raw(context_ptr) };
            }
            result
        }
        _ => {
            // SAFETY: forwards to the default window procedure.
            unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
        }
    }
}

fn register_dialog_class(instance: HINSTANCE) {
    // Class registration is process-wide and idempotent: ERROR_CLASS_ALREADY_EXISTS is fine.
    let dialog_class = to_wide(DIALOG_CLASS);
    let mut class = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: windows::Win32::UI::WindowsAndMessaging::WNDCLASS_STYLES(0),
        lpfnWndProc: Some(settings_wnd_proc),
        hInstance: instance,
        // SAFETY: IDC_ARROW is a shared system cursor.
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
        hbrBackground: HBRUSH::default(),
        lpszClassName: PCWSTR::from_raw(dialog_class.as_ptr()),
        ..Default::default()
    };
    // SAFETY: the class name buffer outlives the call.
    unsafe {
        let _ = RegisterClassExW(&class);
    }

    let page_class = to_wide(PAGE_CLASS);
    class.lpfnWndProc = Some(page_wnd_proc);
    class.lpszClassName = PCWSTR::from_raw(page_class.as_ptr());
    // SAFETY: the class name buffer outlives the call.
    unsafe {
        let _ = RegisterClassExW(&class);
    }

    let hud_class = to_wide(HUD_OVERLAY_CLASS);
    class.lpfnWndProc = Some(hud_overlay_wnd_proc);
    class.lpszClassName = PCWSTR::from_raw(hud_class.as_ptr());
    unsafe {
        let _ = RegisterClassExW(&class);
    }
}

const HUD_OVERLAY_CLASS: &str = "SuperCopySettingsHudOverlay";

fn create_settings_hud_overlay(
    parent: HWND,
    instance: HINSTANCE,
    context_ptr: *mut DialogContext,
) -> HWND {
    let cls = to_wide(HUD_OVERLAY_CLASS);
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR::from_raw(cls.as_ptr()),
            PCWSTR::null(),
            WINDOW_STYLE(WS_CHILD.0 | WS_CLIPSIBLINGS.0),
            0,
            0,
            10,
            10,
            Some(&parent),
            None,
            instance,
            Some(context_ptr as *const core::ffi::c_void),
        )
        .unwrap_or_default()
    }
}

fn update_settings_hud_overlay(context: &DialogContext) {
    if context.hud_overlay.is_invalid() || context.hwnd.is_invalid() {
        return;
    }
    if !is_checked(context.developer_mode) {
        unsafe {
            let _ = ShowWindow(context.hud_overlay, SW_HIDE);
        }
        return;
    }
    let metrics = &context.layout;
    let page_x = px(context, metrics.page_x);
    let page_y = px(context, metrics.page_y);
    let page_w = px(context, metrics.page_w);
    let page_h = px(context, metrics.page_h);
    let hud_w = px(context, 438).min((page_w - px(context, 28)).max(px(context, 240)));
    let hud_h = px(context, 112);
    let x = (page_x + page_w - hud_w - px(context, 14)).max(page_x + px(context, 8));
    let y = (page_y + page_h - hud_h - px(context, 14)).max(page_y + px(context, 8));
    unsafe {
        let _ = SetWindowPos(
            context.hud_overlay,
            HWND_TOP,
            x,
            y,
            hud_w,
            hud_h,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        let _ = InvalidateRect(context.hud_overlay, None, false);
    }
}

unsafe extern "system" fn hud_overlay_wnd_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_NCCREATE {
        let cs = &*(lparam.0 as *const CREATESTRUCTW);
        crate::ui::ffi_safety::set_window_long_ptr(
            hwnd,
            GWLP_USERDATA,
            cs.lpCreateParams as isize,
        );
        return LRESULT(1);
    }
    if message == WM_ERASEBKGND {
        return LRESULT(1);
    }
    if message == WM_NCHITTEST {
        // Allow dragging the Settings DEV HUD freely anywhere inside the Settings window.
        return LRESULT(HTCAPTION as isize);
    }
    let ctx_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const DialogContext;
    if message == WM_PAINT && !ctx_ptr.is_null() {
        let context = &*ctx_ptr;
        let mut paint = PAINTSTRUCT::default();
        let dc = BeginPaint(hwnd, &mut paint);
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let (bg_col, bd_col, title_col, body_col) = if context.dark {
            (
                COLORREF(0x001C140F),
                COLORREF(0x00FFC24D),
                COLORREF(0x00FFC24D),
                COLORREF(0x00F3F3F3),
            )
        } else {
            (
                COLORREF(0x00FCF8F5),
                COLORREF(0x00D47800),
                COLORREF(0x00B86700),
                COLORREF(0x001F1F1F),
            )
        };
        let hud_bg = CreateSolidBrush(bg_col);
        FillRect(dc, &rc, hud_bg);
        paint_rounded_card(dc, &rc, px(context, 8), px(context, 1), hud_bg, bd_col);
        let _ = DeleteObject(HGDIOBJ(hud_bg.0));

        let edition = if cfg!(feature = "no-activation") {
            "No-Key"
        } else {
            "Standard"
        };
        let telem = crate::ui::d2d_backend::current_telemetry();
        let active_mode = crate::platform::gpu_compute::compute_mode();
        let sw_tag = if telem.is_software_or_remote { " [SW/RDP]" } else { "" };
        let mica_tag = if telem.uses_mica_backdrop { " · Mica" } else { "" };
        let gfx_api = format!(
            "{} · {}{}{}",
            telem.tier.label(),
            telem.adapter_name,
            sw_tag,
            mica_tag
        );
        let compute_api = match active_mode {
            crate::platform::gpu_compute::ComputeMode::Hybrid => "D3D11 + CPU SIMD (Hybrid)",
            crate::platform::gpu_compute::ComputeMode::Cpu => "100% CPU SIMD (Software)",
            crate::platform::gpu_compute::ComputeMode::Gpu => "D3D11 Compute (Full GPU)",
        };
        let ui_api = match telem.tier {
            crate::ui::d2d_backend::D2dTier::CpuSoftware => "Win32 GDI Blit + DirectWrite",
            crate::ui::d2d_backend::D2dTier::Tier3D2d13
            | crate::ui::d2d_backend::D2dTier::Tier2D2d11 => "DXGI SwapChain1 + DirectWrite + DWM",
            crate::ui::d2d_backend::D2dTier::Tier1D2d10Fallback => "Win32 + DirectWrite + DWM",
        };
        let cpu_summary = crate::platform::cpu_info::cpu_capabilities().hud_summary();
        let gpu_ops = crate::platform::gpu_compute::gpu_dispatch_count();
        let simd_ops = crate::core::simd::simd_dispatch_count();
        let dpi_pct = ((context.dpi as f32 / 96.0) * 100.0).round() as u32;
        let mut dlg_rc = RECT::default();
        let _ = GetClientRect(context.hwnd, &mut dlg_rc);
        let lines = [
            format!(
                "DEV HUD · SuperCopy v{} ({}) · {}  [drag]",
                env!("CARGO_PKG_VERSION"),
                edition,
                std::env::consts::ARCH
            ),
            format!("Graphics: {}", gfx_api),
            format!("Compute:  {} · GPU:{} SIMD:{}", compute_api, gpu_ops, simd_ops),
            format!("CPU/SIMD: {}", cpu_summary),
            format!(
                "UI API:   {} · {}x{} @ {}%",
                ui_api,
                (dlg_rc.right - dlg_rc.left).max(0),
                (dlg_rc.bottom - dlg_rc.top).max(0),
                dpi_pct
            ),
        ];
        let prev_font = SelectObject(dc, HGDIOBJ(context.caption_font.0));
        let prev_bk = SetBkMode(dc, TRANSPARENT);
        let line_h = px(context, 19);
        for (i, line) in lines.iter().enumerate() {
            SetTextColor(dc, if i == 0 { title_col } else { body_col });
            let mut text_rc = RECT {
                left: rc.left + px(context, 10),
                top: rc.top + px(context, 8) + (i as i32) * line_h,
                right: rc.right - px(context, 10),
                bottom: rc.top + px(context, 8) + ((i as i32) + 1) * line_h,
            };
            let mut wide: Vec<u16> = line.encode_utf16().collect();
            DrawTextW(
                dc,
                &mut wide,
                &mut text_rc,
                DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
            );
        }
        SetBkMode(
            dc,
            windows::Win32::Graphics::Gdi::BACKGROUND_MODE(prev_bk as u32),
        );
        SelectObject(dc, prev_font);
        let _ = EndPaint(hwnd, &paint);
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, message, wparam, lparam)
}

// ---------------------------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------------------------

/// Modal settings dialog (port of `SettingsDialog::Show`).
pub struct SettingsDialog;

impl SettingsDialog {
    /// Shows the dialog modally. `parent_dpi == 0` resolves the DPI from the owner window (the
    /// optional parameter keeps the main-window call site unchanged, like the C++ default
    /// argument). Returns true only when the user saved; the caller persists the settings.
    pub fn show(
        owner: HWND,
        instance: HINSTANCE,
        settings: &mut Settings,
        parent_dpi: u32,
        dark: bool,
    ) -> bool {
        register_dialog_class(instance);

        let mut dpi = if parent_dpi != 0 {
            parent_dpi
        } else if owner.is_invalid() {
            // SAFETY: GetDesktopWindow returns the desktop window handle.
            query_dialog_dpi(unsafe { windows::Win32::UI::WindowsAndMessaging::GetDesktopWindow() })
        } else {
            query_dialog_dpi(owner)
        };
        if dpi == 0 {
            dpi = 96;
        }

        // The heap allocation gives the window procedure a stable context address for the whole
        // modal loop (the C++ code keeps a stack context; the address never changes either way).
        let mut context = Box::new(DialogContext::new(instance, owner, settings, dpi, dark));
        rebuild_brushes(&mut context);
        create_fonts(&mut context);

        let work = get_work_area_px(owner);
        let work_width_dip = dip(&context, work.right - work.left);
        let work_height_dip = dip(&context, work.bottom - work.top);
        let (client_width_dip, client_height_dip) =
            compute_initial_client_dip(work_width_dip, work_height_dip);

        let mut window = RECT {
            left: 0,
            top: 0,
            right: px(&context, client_width_dip),
            bottom: px(&context, client_height_dip),
        };
        let style = win_style(&[
            WS_POPUP.0,
            WS_CAPTION.0,
            WS_SYSMENU.0,
            WS_THICKFRAME.0,
            WS_CLIPCHILDREN.0,
        ]);
        let ex_style = win_ex_style(&[WS_EX_DLGMODALFRAME.0, WS_EX_CONTROLPARENT.0]);
        // SAFETY: the styles are valid; AdjustWindowRectEx only computes a rectangle.
        unsafe {
            let _ = AdjustWindowRectEx(&mut window, style, false, ex_style);
        }
        let width = window.right - window.left;
        let height = window.bottom - window.top;
        let mut left = work.left + ((work.right - work.left) - width) / 2;
        let mut top = work.top + ((work.bottom - work.top) - height) / 2;
        left = left.clamp(work.left, (work.right - width).max(work.left));
        top = top.clamp(work.top, (work.bottom - height).max(work.top));

        let class_wide = to_wide(DIALOG_CLASS);
        let title_wide = to_wide(t("settings.title"));
        let context_ptr = &mut *context as *mut DialogContext;
        // SAFETY: the class/title strings outlive the call; the context address is stable.
        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                PCWSTR::from_raw(class_wide.as_ptr()),
                PCWSTR::from_raw(title_wide.as_ptr()),
                style,
                left,
                top,
                width,
                height,
                Some(&owner),
                None,
                instance,
                Some(context_ptr as *const core::ffi::c_void),
            )
        };
        let Ok(hwnd) = hwnd else {
            return false;
        };
        context.hwnd = hwnd;
        crate::ui::main_window::update_window_dark_mode(hwnd, dark);
        if let Ok(icon) = unsafe { LoadIconW(instance, PCWSTR(1 as *const u16)) } {
            // SAFETY: the icon is a live shared resource owned by the module.
            unsafe {
                SendMessageW(
                    hwnd,
                    windows::Win32::UI::WindowsAndMessaging::WM_SETICON,
                    WPARAM(windows::Win32::UI::WindowsAndMessaging::ICON_BIG as usize),
                    LPARAM(icon.0 as isize),
                );
            }
        }

        // Navigation list (native listbox, owner-drawn with token colors).
        let nav_font = context.strong_font;
        let nav = create_child(
            &mut context,
            hwnd,
            "LISTBOX",
            "",
            win_style(&[
                WS_CHILD.0,
                WS_VISIBLE.0,
                WS_TABSTOP.0,
                WS_VSCROLL.0,
                LBS_NOTIFY as u32,
                LBS_OWNERDRAWFIXED as u32,
                LBS_HASSTRINGS as u32,
                LBS_NOINTEGRALHEIGHT as u32,
            ]),
            0,
            0,
            200,
            200,
            ID_NAV,
            nav_font,
        );
        context.nav = nav;
        crate::ui::accessibility::label_control(nav, t("settings.nav"), t("settings.title"));
        if !nav.is_invalid() {
            for (idx, _title) in PAGE_TITLES.iter().enumerate() {
                let nav_text = match idx {
                    0 => t("settings.tab.general"),
                    1 => t("settings.tab.transfer"),
                    2 => t("settings.tab.filters"),
                    3 => t("settings.tab.filesystem"),
                    4 => t("settings.tab.behavior"),
                    5 => t("settings.tab.integration"),
                    6 => t("settings.tab.advanced"),
                    7 => t("settings.page.font"),
                    8 => t("settings.page.lan_p2p"),
                _ => t("settings.nav.remote_sites"),
                };
                let wide = to_wide(nav_text);
                // SAFETY: the listbox is live; the string is copied by the listbox.
                unsafe {
                    SendMessageW(nav, LB_ADDSTRING, WPARAM(0), LPARAM(wide.as_ptr() as isize));
                }
            }
            // SAFETY: the listbox is live.
            unsafe {
                SendMessageW(nav, LB_SETCURSEL, WPARAM(0), LPARAM(0));
                SendMessageW(
                    nav,
                    LB_SETITEMHEIGHT,
                    WPARAM(0),
                    LPARAM(px(&context, K_NAV_ITEM_HEIGHT_DIP) as isize),
                );
                let _ = SetWindowSubclass(
                    nav,
                    Some(nav_subclass_proc),
                    K_NAV_SUBCLASS_ID,
                    context_ptr as usize,
                );
            }
        }

        // Scrollable page host.
        let page_class = to_wide(PAGE_CLASS);
        let empty = to_wide("");
        // SAFETY: the class string outlives the call; the context address is stable.
        let page = unsafe {
            CreateWindowExW(
                WS_EX_CONTROLPARENT,
                PCWSTR::from_raw(page_class.as_ptr()),
                PCWSTR::from_raw(empty.as_ptr()),
                win_style(&[WS_CHILD.0, WS_VISIBLE.0, WS_CLIPCHILDREN.0, WS_VSCROLL.0]),
                0,
                0,
                100,
                100,
                Some(&hwnd),
                None,
                instance,
                Some(context_ptr as *const core::ffi::c_void),
            )
        };
        context.page = page.unwrap_or_default();
        context.hud_overlay = create_settings_hud_overlay(hwnd, instance, context_ptr);
        if context.dark {
            crate::ui::dark_controls::set_window_theme(context.page, Some("DarkMode_Explorer"));
            crate::ui::dark_controls::set_window_theme(context.nav, Some("DarkMode_Explorer"));
        }

        // Tooltip (contract 3.11: tooltip supplies the full text for clipped labels/paths).
        let tooltip_class = w!("tooltips_class32");
        // SAFETY: the tooltip class is a documented system class; the window is owned by `hwnd`.
        let tooltip = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST,
                tooltip_class,
                PCWSTR::null(),
                win_style(&[WS_POPUP.0, TTS_ALWAYSTIP, TTS_NOPREFIX]),
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                Some(&hwnd),
                None,
                instance,
                None,
            )
        };
        context.tooltip = tooltip.unwrap_or_default();
        if !context.tooltip.is_invalid() {
            // SAFETY: the tooltip is live.
            unsafe {
                SendMessageW(
                    context.tooltip,
                    TTM_SETMAXTIPWIDTH,
                    WPARAM(0),
                    LPARAM(px(&context, 480) as isize),
                );
            }
        }

        let initial_page = context.page_index;
        ensure_page_built(&mut context, initial_page);

        // Footer buttons (dialog children, pinned; Save is the only default push button).
        let ctx_ptr = &mut *context as *mut DialogContext;
        let _ = ctx_ptr;
        let body_font = context.body_font;
        let caption_font = context.caption_font;
        let restore = create_child(
            &mut context,
            hwnd,
            "BUTTON",
            t("settings.btn.restore"),
            win_style(&[WS_CHILD.0, WS_VISIBLE.0, WS_TABSTOP.0, BS_OWNERDRAW as u32]),
            0,
            0,
            128,
            32,
            ID_RESTORE,
            body_font,
        );
        context.restore_button = restore;
        let error_label = create_child(
            &mut context,
            hwnd,
            "STATIC",
            "",
            win_style(&[
                WS_CHILD.0,
                WS_VISIBLE.0,
                SS_LEFT.0,
                SS_ENDELLIPSIS.0,
                SS_CENTERIMAGE.0,
            ]),
            0,
            0,
            100,
            32,
            0,
            caption_font,
        );
        context.error_label = error_label;
        if !context.error_label.is_invalid() {
            set_window_text(context.error_label, "");
            // SAFETY: the static control is live.
            unsafe {
                let _ = ShowWindow(context.error_label, SW_SHOW);
            }
        }

        let working = context.working.clone();
        apply_to_controls(&mut context, &working);
        relayout(&mut context);
        // SAFETY: the dialog and its children are live.
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = UpdateWindow(hwnd);
            if !context.nav.is_invalid() {
                let _ = SetFocus(context.nav);
            }
            if !owner.is_invalid() {
                let _ = EnableWindow(owner, false);
            }
        }

        // Modal loop: identical structure to the C++ `SettingsDialog::Show`.
        let mut message = MSG::default();
        while !context.done {
            // SAFETY: the standard message loop; `GetMessageW` fills `message`.
            let result = unsafe { GetMessageW(&mut message, None, 0, 0) };
            if result.0 <= 0 {
                if result.0 == 0 {
                    // SAFETY: re-posts the quit so the outer loop still terminates.
                    unsafe { PostQuitMessage(message.wParam.0 as i32) };
                }
                break;
            }
            // Explicit Enter/Escape ahead of IsDialogMessage so the custom window class behaves
            // like a real dialog (PH2-5).
            if message.message == WM_KEYDOWN && message.wParam.0 as u32 == VK_RETURN.0 as u32 {
                if !activate_focused_push_button(hwnd) {
                    handle_command(&mut context, IDOK.0);
                }
                continue;
            }
            if message.message == WM_KEYDOWN && message.wParam.0 as u32 == VK_ESCAPE.0 as u32 {
                handle_command(&mut context, IDCANCEL.0);
                continue;
            }
            // SAFETY: `message` is a live MSG from GetMessageW.
            let handled = unsafe { IsDialogMessageW(hwnd, &message) }.as_bool();
            if !handled {
                // SAFETY: standard dispatch of the live message.
                unsafe {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
        }

        if !context.nav.is_invalid() {
            // SAFETY: the subclass is removed exactly once before the window is destroyed.
            unsafe {
                let _ =
                    RemoveWindowSubclass(context.nav, Some(nav_subclass_proc), K_NAV_SUBCLASS_ID);
            }
        }
        if !context.tooltip.is_invalid() {
            // SAFETY: the tooltip is owned by the dialog and destroyed exactly once.
            unsafe {
                let _ = DestroyWindow(context.tooltip);
            }
            context.tooltip = HWND(std::ptr::null_mut());
        }
        if !context.done && unsafe { IsWindow(hwnd) }.as_bool() {
            // SAFETY: the dialog is live; destroying it releases the remaining children.
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
        if !owner.is_invalid() {
            // SAFETY: the owner window is live for the duration of the modal dialog.
            unsafe {
                let _ = EnableWindow(owner, true);
                let _ = SetForegroundWindow(owner);
            }
        }
        if !context.accepted {
            return false;
        }
        *settings = context.result.clone();
        true
    }

    /// Creates an embedded settings view inside `parent` with bounds `rect`.
    pub fn create_embedded(
        parent: HWND,
        instance: HINSTANCE,
        settings: &Settings,
        parent_dpi: u32,
        dark: bool,
        rect: RECT,
    ) -> HWND {
        register_dialog_class(instance);

        let dpi = if parent_dpi != 0 {
            parent_dpi
        } else {
            query_dialog_dpi(parent).max(96)
        };

        let mut context = Box::new(DialogContext::new(instance, parent, settings, dpi, dark));
        context.is_embedded = true;
        rebuild_brushes(&mut context);
        create_fonts(&mut context);

        // Embedded WS_CHILD inside the WS_CLIPCHILDREN MainWindow so Windows DWM taskbar
        // thumbnails, Alt+Tab live previews, and window dragging composite Settings natively!
        let style = win_style(&[
            WS_CHILD.0,
            WS_CLIPCHILDREN.0,
            WS_CLIPSIBLINGS.0,
        ]);
        let ex_style = win_ex_style(&[WS_EX_CONTROLPARENT.0]);
        let class_wide = to_wide(DIALOG_CLASS);
        let empty = to_wide("");
        let context_ptr = Box::into_raw(context);

        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                PCWSTR::from_raw(class_wide.as_ptr()),
                PCWSTR::from_raw(empty.as_ptr()),
                style,
                rect.left,
                rect.top,
                (rect.right - rect.left).max(1),
                (rect.bottom - rect.top).max(1),
                Some(&parent),
                None,
                instance,
                Some(context_ptr as *const core::ffi::c_void),
            )
        };
        let Ok(hwnd) = hwnd else {
            let _ = unsafe { Box::from_raw(context_ptr) };
            return HWND(std::ptr::null_mut());
        };

        let context = unsafe { &mut *context_ptr };
        context.hwnd = hwnd;
        crate::ui::main_window::update_window_dark_mode(hwnd, dark);

        // Build navigation list
        let nav_font = context.strong_font;
        let nav = create_child(
            context,
            hwnd,
            "LISTBOX",
            "",
            win_style(&[
                WS_CHILD.0,
                WS_VISIBLE.0,
                WS_TABSTOP.0,
                WS_VSCROLL.0,
                LBS_NOTIFY as u32,
                LBS_OWNERDRAWFIXED as u32,
                LBS_HASSTRINGS as u32,
                LBS_NOINTEGRALHEIGHT as u32,
            ]),
            0,
            0,
            200,
            200,
            ID_NAV,
            nav_font,
        );
        context.nav = nav;
        crate::ui::accessibility::label_control(nav, t("settings.nav"), t("settings.title"));
        if !nav.is_invalid() {
            for (idx, _title) in PAGE_TITLES.iter().enumerate() {
                let nav_text = match idx {
                    0 => t("settings.tab.general"),
                    1 => t("settings.tab.transfer"),
                    2 => t("settings.tab.filters"),
                    3 => t("settings.tab.filesystem"),
                    4 => t("settings.tab.behavior"),
                    5 => t("settings.tab.integration"),
                    6 => t("settings.tab.advanced"),
                    7 => t("settings.page.font"),
                    8 => t("settings.page.lan_p2p"),
                _ => t("settings.nav.remote_sites"),
                };
                let wide = to_wide(nav_text);
                unsafe {
                    SendMessageW(nav, LB_ADDSTRING, WPARAM(0), LPARAM(wide.as_ptr() as isize));
                }
            }
            unsafe {
                SendMessageW(nav, LB_SETCURSEL, WPARAM(0), LPARAM(0));
                SendMessageW(
                    nav,
                    LB_SETITEMHEIGHT,
                    WPARAM(0),
                    LPARAM(px(context, K_NAV_ITEM_HEIGHT_DIP) as isize),
                );
                let _ = SetWindowSubclass(
                    nav,
                    Some(nav_subclass_proc),
                    K_NAV_SUBCLASS_ID,
                    context_ptr as usize,
                );
            }
        }

        // Scrollable page host
        let page_class = to_wide(PAGE_CLASS);
        let page = unsafe {
            CreateWindowExW(
                WS_EX_CONTROLPARENT,
                PCWSTR::from_raw(page_class.as_ptr()),
                PCWSTR::from_raw(empty.as_ptr()),
                win_style(&[WS_CHILD.0, WS_VISIBLE.0, WS_CLIPCHILDREN.0, WS_VSCROLL.0]),
                0,
                0,
                100,
                100,
                Some(&hwnd),
                None,
                instance,
                Some(context_ptr as *const core::ffi::c_void),
            )
        };
        context.page = page.unwrap_or_default();
        context.hud_overlay = create_settings_hud_overlay(hwnd, instance, context_ptr);
        if context.dark {
            crate::ui::dark_controls::set_window_theme(context.page, Some("DarkMode_Explorer"));
            crate::ui::dark_controls::set_window_theme(context.nav, Some("DarkMode_Explorer"));
        }

        // Tooltip
        let tooltip_class = w!("tooltips_class32");
        let tooltip = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST,
                tooltip_class,
                PCWSTR::null(),
                win_style(&[WS_POPUP.0, TTS_ALWAYSTIP, TTS_NOPREFIX]),
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                Some(&hwnd),
                None,
                instance,
                None,
            )
        };
        context.tooltip = tooltip.unwrap_or_default();
        if !context.tooltip.is_invalid() {
            unsafe {
                SendMessageW(
                    context.tooltip,
                    TTM_SETMAXTIPWIDTH,
                    WPARAM(0),
                    LPARAM(px(context, 480) as isize),
                );
            }
        }

        ensure_page_built(context, context.page_index);

        // Footer buttons
        let body_font = context.body_font;
        let caption_font = context.caption_font;
        let restore = create_child(
            context,
            hwnd,
            "BUTTON",
            t("settings.btn.restore"),
            win_style(&[WS_CHILD.0, WS_VISIBLE.0, WS_TABSTOP.0, BS_OWNERDRAW as u32]),
            0,
            0,
            128,
            32,
            ID_RESTORE,
            body_font,
        );
        context.restore_button = restore;
        let error_label = create_child(
            context,
            hwnd,
            "STATIC",
            "",
            win_style(&[
                WS_CHILD.0,
                WS_VISIBLE.0,
                SS_LEFT.0,
                SS_ENDELLIPSIS.0,
                SS_CENTERIMAGE.0,
            ]),
            0,
            0,
            100,
            32,
            0,
            caption_font,
        );
        context.error_label = error_label;
        if !context.error_label.is_invalid() {
            set_window_text(context.error_label, "");
        }

        let working = context.working.clone();
        apply_to_controls(context, &working);
        relayout(context);

        // The settings page is an owned popup now, so it takes focus explicitly: keyboard input
        // must reach its navigation list the moment it opens.
        if !context.nav.is_invalid() {
            // SAFETY: the listbox is live.
            let _ = unsafe { SetFocus(context.nav) };
        }

        hwnd
    }

    /// Reads back current settings from the embedded window if valid.
    pub fn get_embedded_settings(hwnd: HWND) -> Option<Settings> {
        if hwnd.is_invalid() {
            return None;
        }
        let context_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut DialogContext;
        if context_ptr.is_null() {
            return None;
        }
        let context = unsafe { &mut *context_ptr };
        read_controls(context).ok()
    }

    /// Retranslates an open embedded settings view in place after a language switch without
    /// destroying or closing the settings host. Only the active page is rebuilt immediately;
    /// all other pages are rebuilt lazily on next visit.
    pub fn retranslate_embedded(hwnd: HWND) {
        if hwnd.is_invalid() {
            return;
        }
        let context_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut DialogContext;
        if context_ptr.is_null() {
            return;
        }
        let context = unsafe { &mut *context_ptr };
        if let Ok(current) = read_controls(context) {
            context.working = current;
        }
        // Destroy existing page controls and reset built-page tracking.
        for rec in context.page_controls.drain(..) {
            if !rec.hwnd.is_invalid() {
                unsafe {
                    let _ = DestroyWindow(rec.hwnd);
                }
            }
        }
        context.page_built = [false; PAGE_COUNT];
        context.page_content_bottom = [0; PAGE_COUNT];
        // Refresh nav listbox items in the new language.
        if !context.nav.is_invalid() {
            let active = context.page_index;
            unsafe {
                SendMessageW(context.nav, LB_RESETCONTENT, WPARAM(0), LPARAM(0));
            }
            for idx in 0..PAGE_COUNT {
                let nav_text = match idx {
                    0 => t("settings.tab.general"),
                    1 => t("settings.tab.transfer"),
                    2 => t("settings.tab.filters"),
                    3 => t("settings.tab.filesystem"),
                    4 => t("settings.tab.behavior"),
                    5 => t("settings.tab.integration"),
                    6 => t("settings.tab.advanced"),
                    7 => t("settings.page.font"),
                    8 => t("settings.page.lan_p2p"),
                _ => t("settings.nav.remote_sites"),
                };
                let wide = to_wide(nav_text);
                unsafe {
                    SendMessageW(context.nav, LB_ADDSTRING, WPARAM(0), LPARAM(wide.as_ptr() as isize));
                }
            }
            unsafe {
                SendMessageW(context.nav, LB_SETCURSEL, WPARAM(active as usize), LPARAM(0));
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(context.nav, None, BOOL(1));
            }
        }
        if !context.restore_button.is_invalid() {
            set_window_text(context.restore_button, t("settings.btn.restore"));
        }
        ensure_page_built(context, context.page_index);
        relayout(context);
        repaint_page(context);
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::RedrawWindow(
                context.hwnd,
                None,
                None,
                windows::Win32::Graphics::Gdi::RDW_INVALIDATE
                    | windows::Win32::Graphics::Gdi::RDW_ERASE
                    | windows::Win32::Graphics::Gdi::RDW_UPDATENOW,
            );
        }
    }

    /// Returns the active page index of an embedded settings window (defaults to 0).
    pub fn current_page(hwnd: HWND) -> i32 {
        if hwnd.is_invalid() {
            return 0;
        }
        let context_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut DialogContext;
        if context_ptr.is_null() {
            return 0;
        }
        // SAFETY: GWLP_USERDATA holds a live `Box<DialogContext>` while the window is alive.
        let context = unsafe { &*context_ptr };
        context.page_index
    }

    /// Switches to `page` and scrolls to reveal `control_id` (if non-zero).
    pub fn reveal_setting(hwnd: HWND, page: i32, control_id: i32) {
        if hwnd.is_invalid() {
            return;
        }
        let context_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut DialogContext;
        if context_ptr.is_null() {
            return;
        }
        // SAFETY: GWLP_USERDATA holds a live `Box<DialogContext>` while the window is alive.
        let context = unsafe { &mut *context_ptr };
        if (0..PAGE_COUNT as i32).contains(&page) {
            if !context.nav.is_invalid() {
                unsafe {
                    let _ = SendMessageW(context.nav, LB_SETCURSEL, WPARAM(page as usize), LPARAM(0));
                }
            }
            switch_page(context, page);
            if control_id != 0 {
                if let Some(record) = context.page_controls.iter().find(|c| {
                    c.page == page && unsafe { windows::Win32::UI::WindowsAndMessaging::GetDlgCtrlID(c.hwnd) } == control_id
                }) {
                    let target_scroll = px(context, (record.top_dip - 80).max(0));
                    context.scroll_px = target_scroll;
                    let target_hwnd = record.hwnd;
                    relayout(context);
                    repaint_page(context);
                    if !target_hwnd.is_invalid() {
                        unsafe {
                            let _ = SetFocus(target_hwnd);
                        }
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------------------------

fn loword(value: usize) -> u16 {
    (value & 0xFFFF) as u16
}

fn hiword(value: usize) -> u16 {
    ((value >> 16) & 0xFFFF) as u16
}

fn loword_signed(value: isize) -> i32 {
    (value as i32 & 0xFFFF) as i16 as i32
}

fn hiword_signed(value: isize) -> i32 {
    ((value as i32 >> 16) & 0xFFFF) as i16 as i32
}

fn pack_point(point: POINT) -> isize {
    let x = (point.x as u16 as u32) & 0xFFFF;
    let y = ((point.y as u16 as u32) & 0xFFFF) << 16;
    (x | y) as i32 as isize
}

/// Pre-processes keyboard messages for the embedded Settings view so `Ctrl+Tab` / `Ctrl+PageUp` /
/// `Ctrl+PageDown` switch Settings categories and `PageUp`/`PageDown` scroll the active page.
/// Returns `true` if the message was handled and should not be dispatched further.
pub fn preprocess_embedded_message(
    settings_hwnd: HWND,
    msg: &mut windows::Win32::UI::WindowsAndMessaging::MSG,
) -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyState, VK_CONTROL, VK_NEXT, VK_PRIOR, VK_SHIFT, VK_TAB,
    };
    if msg.message != WM_KEYDOWN || settings_hwnd.is_invalid() {
        return false;
    }
    let ptr = unsafe { GetWindowLongPtrW(settings_hwnd, GWLP_USERDATA) } as *mut DialogContext;
    if ptr.is_null() {
        return false;
    }
    let context = unsafe { &mut *ptr };
    let vk = msg.wParam.0 as u16;
    let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } as u16 & 0x8000 != 0;
    let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } as u16 & 0x8000 != 0;

    if ctrl && (vk == VK_TAB.0 || vk == VK_NEXT.0 || vk == VK_PRIOR.0) {
        let delta: i32 = if vk == VK_PRIOR.0 || (vk == VK_TAB.0 && shift) {
            -1
        } else {
            1
        };
        let next = (context.page_index + delta + PAGE_COUNT as i32) % PAGE_COUNT as i32;
        switch_page(context, next);
        return true;
    }
    if !ctrl && (vk == VK_PRIOR.0 || vk == VK_NEXT.0) {
        let delta = if vk == VK_PRIOR.0 { -180 } else { 180 };
        let idx = context.page_index.clamp(0, (PAGE_COUNT - 1) as i32) as usize;
        let content_h = px(context, context.page_content_bottom[idx]);
        let max_scroll = (content_h - px(context, context.layout.page_h)).max(0);
        let next = (context.scroll_px + delta).clamp(0, max_scroll);
        if next != context.scroll_px {
            context.scroll_px = next;
            relayout(context);
            repaint_page(context);
        }
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The 200%-DPI embedded settings page is ~350 DIP wide. Before this guard the label column
    /// and the control column were derived independently and the label ran underneath the combo
    /// box / switch (screenshot `settings-second-click` in the 2026-11-17 QA pass).
    #[test]
    fn a_narrow_row_keeps_the_whole_label_left_of_its_control() {
        let mut page_w = 280;
        while page_w <= 900 {
            for scrollbar in [0, 17] {
                let row = row_geometry(page_w, scrollbar, 300);
                assert!(row.label_width >= 60, "label column collapsed at {page_w}");
                assert!(row.control_width >= 96, "control collapsed at {page_w}");
                assert!(
                    row.label_x + row.label_width + K_LABEL_GAP_DIP <= row.control_left,
                    "label overlaps its control at page width {page_w} (scrollbar {scrollbar})"
                );
                assert_eq!(
                    row.field_x,
                    row.label_x + row.label_width + K_LABEL_GAP_DIP,
                    "full-width fields do not start after the label at page width {page_w}"
                );
                assert!(
                    row.control_left + row.control_width
                        <= page_w - K_PAGE_PADDING_DIP - scrollbar,
                    "control escapes its card at page width {page_w} (scrollbar {scrollbar})"
                );
                assert!(
                    row.field_x + row.field_width <= page_w - K_PAGE_PADDING_DIP - scrollbar,
                    "full-width field escapes its card at page width {page_w}"
                );
            }
            page_w += 20;
        }
    }
}
